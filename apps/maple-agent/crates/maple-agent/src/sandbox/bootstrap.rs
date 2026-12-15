//! Guest Linux bootstrap, systemd service, graceful drain, and two-phase
//! managed-host authorization shell scripts for cloud sandboxes.
//!
//! Every generated script is bounded well below `exe.dev`'s 64 KiB `/exec`
//! request body cap and passes secret handoff grants exclusively through a
//! `0700`/`0600` FIFO (never argv or persisted plaintext files).

use super::exe_dev::MAX_EXEC_BODY_BYTES;

pub const DEFAULT_LINUX_MANIFEST_URL: &str =
    "https://updates.maple.ai/agent/stable/linux/latest.json";
pub const SYSTEMD_UNIT_NAME: &str = "maple-work-host.service";
pub const GUEST_INSTALL_ROOT: &str = "$HOME/.local/share/maple-work";
pub const GUEST_BIN_LINK: &str = "$HOME/.local/share/maple-work/current/AppRun";

/// Guest filesystem persistence layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GuestLayout {
    /// Standard Linux VM (`exe.dev`) where `$HOME` is persistent NVMe.
    #[default]
    StandardHome,
    /// Tinfoil confidential Bunker where `/workspace` is the persistent encrypted
    /// disk and `$HOME`/`/etc` sit on an ephemeral/overlay root.
    WorkspaceRoot,
}

impl GuestLayout {
    pub fn for_provider(provider: super::SandboxProviderKind) -> Self {
        match provider {
            super::SandboxProviderKind::ExeDev => Self::StandardHome,
            super::SandboxProviderKind::TinfoilBunker => Self::WorkspaceRoot,
        }
    }

    fn xdg_data_home_expr(self) -> &'static str {
        match self {
            Self::StandardHome => "$HOME/.local/share",
            Self::WorkspaceRoot => "/workspace/.local/share",
        }
    }

    fn install_root_expr(self) -> &'static str {
        match self {
            Self::StandardHome => "$HOME/.local/share/maple-work",
            Self::WorkspaceRoot => "/workspace/.local/share/maple-work",
        }
    }

    pub fn bin_link_expr(self) -> &'static str {
        match self {
            Self::StandardHome => "$HOME/.local/share/maple-work/current/AppRun",
            Self::WorkspaceRoot => "/workspace/.local/share/maple-work/current/AppRun",
        }
    }

    fn working_dir_expr(self) -> &'static str {
        match self {
            Self::StandardHome => "$HOME_DIR",
            Self::WorkspaceRoot => "/workspace",
        }
    }
}

/// Optional overrides for installing/upgrading the Linux `maple-agent` guest
/// package (for example, pointing a Dev qualification run at a CI Linux artifact
/// and Dev OpenSecret API URL).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BootstrapConfig {
    /// OpenSecret API URL the guest host connects to (e.g. `https://enclave.secretgpt.ai`
    /// for Dev, or `None` to use the compiled binary's default).
    pub api_url: Option<String>,
    /// Optional explicit Linux `x86_64` tarball or ELF URL (overrides `updates.maple.ai`).
    pub tarball_url: Option<String>,
    /// Optional expected 64-char hex SHA-256 for `tarball_url`.
    pub tarball_sha256: Option<String>,
    /// Guest persistence layout (`StandardHome` for `exe.dev`, `WorkspaceRoot` for Tinfoil).
    pub layout: GuestLayout,
}

impl BootstrapConfig {
    /// Load optional dev/test overrides from controller environment variables.
    ///
    /// Packaged `prod` builds pass `allow_env_overrides = false` so env vars
    /// can never redirect guest package downloads. When an explicit tarball URL
    /// override is supplied in non-prod builds, a valid 64-char hex SHA-256 is
    /// required via `MAPLE_SANDBOX_LINUX_TARBALL_SHA256` (fail closed on missing
    /// or malformed digests).
    pub fn from_env_for_profile(
        api_url: Option<String>,
        allow_env_overrides: bool,
    ) -> Result<Self, String> {
        if !allow_env_overrides {
            return Ok(Self {
                api_url,
                tarball_url: None,
                tarball_sha256: None,
                layout: GuestLayout::StandardHome,
            });
        }
        let tarball_url = std::env::var("MAPLE_SANDBOX_LINUX_TARBALL_URL")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let raw_sha = std::env::var("MAPLE_SANDBOX_LINUX_TARBALL_SHA256")
            .ok()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let tarball_sha256 = match raw_sha {
            Some(sha) => {
                if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(
                        "MAPLE_SANDBOX_LINUX_TARBALL_SHA256 must be a 64-character hex SHA-256 digest."
                            .into(),
                    );
                }
                Some(sha)
            }
            None => None,
        };
        if tarball_url.is_some() && tarball_sha256.is_none() {
            return Err(
                "MAPLE_SANDBOX_LINUX_TARBALL_SHA256 is required when MAPLE_SANDBOX_LINUX_TARBALL_URL is set."
                    .into(),
            );
        }
        Ok(Self {
            api_url,
            tarball_url,
            tarball_sha256,
            layout: GuestLayout::StandardHome,
        })
    }

    pub fn with_layout(mut self, layout: GuestLayout) -> Self {
        self.layout = layout;
        self
    }
}

/// POSIX single-quote escaping (`'foo'bar'` -> `'foo'\''bar'`).
pub fn shell_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

fn validate_https_api_url(url: &str) -> Result<&str, String> {
    let trimmed = url.trim();
    if !trimmed.starts_with("https://")
        || trimmed.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(
                    c,
                    '$' | '`'
                        | '"'
                        | '\''
                        | '\\'
                        | ';'
                        | '|'
                        | '&'
                        | '<'
                        | '>'
                        | '('
                        | ')'
                        | '?'
                        | '#'
                )
        })
    {
        return Err("Sandbox API URL must be a valid https:// base URL.".into());
    }
    Ok(trimmed)
}

fn validate_https_download_url(url: &str) -> Result<&str, String> {
    let trimmed = url.trim();
    // Always interpolated via `shell_quote(clean_url)` so `&` in signed
    // query parameters (`?sv=...&sig=...`) is safely single-quoted, while
    // shell/control metacharacters remain rejected.
    if !trimmed.starts_with("https://")
        || trimmed.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(
                    c,
                    '$' | '`' | '"' | '\'' | '\\' | ';' | '|' | '<' | '>' | '(' | ')'
                )
        })
    {
        return Err("Sandbox package URL must be a valid https:// URL.".into());
    }
    Ok(trimmed)
}

fn validate_sha256_hex(sha: &str) -> Result<String, String> {
    let lower = sha.trim().to_ascii_lowercase();
    if lower.len() != 64 || !lower.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Sandbox package SHA-256 digest must be 64 hex characters.".into());
    }
    Ok(lower)
}

/// Build the in-VM install/upgrade script for `exe.dev` (`exeuntu` Linux `x86_64`).
/// Downloads via HTTPS (with `--proto =https --proto-redir =https`) using the
/// controller-verified package URL and SHA-256 digest, atomically swaps
/// `$HOME/.local/share/maple-work/current`, and writes (but does not yet enable)
/// `/etc/systemd/system/maple-work-host.service`.
pub fn build_install_script(config: &BootstrapConfig) -> Result<String, String> {
    let api_env_line = match config.api_url.as_deref() {
        Some(url) => {
            let clean = validate_https_api_url(url)?;
            format!("Environment=\"MAPLE_API_URL={clean}\"\n")
        }
        None => String::new(),
    };

    let clean_url =
        validate_https_download_url(config.tarball_url.as_deref().ok_or_else(|| {
            "Verified Linux package URL is required before installing into a cloud computer."
                .to_owned()
        })?)?;
    let clean_sha = validate_sha256_hex(config.tarball_sha256.as_deref().ok_or_else(|| {
        "Verified Linux package SHA-256 digest is required before installing into a cloud computer."
            .to_owned()
    })?)?;
    let fetch_block = format!(
        "TARBALL_URL={}\nARCHIVE=\"$TMPDIR/maple-agent.tar.gz\"\ncurl -fsSL --proto =https --proto-redir =https --retry 3 --connect-timeout 15 -o \"$ARCHIVE\" \"$TARBALL_URL\"\nprintf '%s  %s\\n' {} \"$ARCHIVE\" | sha256sum -c - >&2\n",
        shell_quote(clean_url),
        shell_quote(&clean_sha),
    );

    let root_expr = config.layout.install_root_expr();
    let data_home_expr = config.layout.xdg_data_home_expr();
    let work_dir_expr = config.layout.working_dir_expr();
    let unit_data_home = match config.layout {
        GuestLayout::StandardHome => "$HOME_DIR/.local/share",
        GuestLayout::WorkspaceRoot => "/workspace/.local/share",
    };
    let unit_bin = match config.layout {
        GuestLayout::StandardHome => "$HOME_DIR/.local/share/maple-work/current/AppRun",
        GuestLayout::WorkspaceRoot => "/workspace/.local/share/maple-work/current/AppRun",
    };

    let script = format!(
        r#"set -euo pipefail
ROOT="{root_expr}"
mkdir -p "$ROOT/releases" "{data_home_expr}"
TMPDIR="$(mktemp -d)"
trap 'rm -rf "$TMPDIR"' EXIT
{fetch_block}
REL_DIR="$ROOT/releases/$(date -u +%Y%m%dT%H%M%SZ)-$$"
mkdir -p "$REL_DIR"
ARCHIVE_KIND="$(python3 -c '
import sys, tarfile, zipfile
p = sys.argv[1]
if zipfile.is_zipfile(p):
    print("zip")
elif tarfile.is_tarfile(p):
    print("tar")
else:
    print("bin")
' "$ARCHIVE")"
if [ "$ARCHIVE_KIND" = "zip" ]; then
  ZIP_DIR="$TMPDIR/zip"
  mkdir -p "$ZIP_DIR"
  python3 -c 'import zipfile,sys; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])' "$ARCHIVE" "$ZIP_DIR"
  INNER_TAR="$(find "$ZIP_DIR" -maxdepth 2 -name '*.tar.gz' -type f | head -n 1 || true)"
  if [ -n "$INNER_TAR" ]; then
    ARCHIVE="$INNER_TAR"
    ARCHIVE_KIND="tar"
  fi
fi
if [ "$ARCHIVE_KIND" = "tar" ]; then
  tar -xzf "$ARCHIVE" -C "$REL_DIR"
  if [ ! -x "$REL_DIR/AppRun" ]; then
    SUB="$(find "$REL_DIR" -maxdepth 3 -name AppRun -type f | head -n 1 || true)"
    if [ -n "$SUB" ]; then
      REL_DIR="$(dirname "$SUB")"
    else
      BIN="$(find "$REL_DIR" -maxdepth 3 -name maple-agent -type f | head -n 1 || true)"
      if [ -n "$BIN" ]; then
        ln -sf "$BIN" "$REL_DIR/AppRun"
        chmod +x "$BIN"
      fi
    fi
  fi
else
  cp "$ARCHIVE" "$REL_DIR/AppRun"
  chmod +x "$REL_DIR/AppRun"
fi
test -x "$REL_DIR/AppRun"
ln -sfn "$REL_DIR" "$ROOT/current"
USER_NAME="$(id -un)"
HOME_DIR="$HOME"
sudo tee "/etc/systemd/system/{SYSTEMD_UNIT_NAME}" >/dev/null <<UNIT
[Unit]
Description=Maple Work Headless Host
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=$USER_NAME
WorkingDirectory={work_dir_expr}
Environment="HOME=$HOME_DIR"
Environment="XDG_DATA_HOME={unit_data_home}"
{api_env_line}ExecStart={unit_bin} host serve
ExecStop={unit_bin} host stop
Restart=on-failure
RestartSec=3
TimeoutStopSec=30

[Install]
WantedBy=multi-user.target
UNIT
sudo systemctl daemon-reload
"$ROOT/current/AppRun" --version
"#
    );

    if script.len() > MAX_EXEC_BODY_BYTES {
        return Err("Generated install script exceeds exe.dev payload cap.".into());
    }
    Ok(script)
}

/// Phase 1 of two-step managed-host authorization: starts `host authorize-managed`
/// in the background holding `PreparedManagedHostHandoff` purely in RAM, waits
/// for `ready.json`, and prints `{"dir":"...","ready":{...}}`.
pub fn build_prepare_managed_auth_script(
    account_id: &str,
    device_name: &str,
    api_url: Option<&str>,
) -> Result<String, String> {
    build_prepare_managed_auth_script_with_layout(
        account_id,
        device_name,
        api_url,
        GuestLayout::StandardHome,
    )
}

pub fn build_prepare_managed_auth_script_with_layout(
    account_id: &str,
    device_name: &str,
    api_url: Option<&str>,
    layout: GuestLayout,
) -> Result<String, String> {
    let api_export = match api_url {
        Some(url) => format!(
            "export MAPLE_API_URL={}\n",
            shell_quote(validate_https_api_url(url)?)
        ),
        None => String::new(),
    };
    let data_home = layout.xdg_data_home_expr();
    let bin_link = format!("{}/current/AppRun", layout.install_root_expr());
    let script = format!(
        r#"set -euo pipefail
{api_export}export XDG_DATA_HOME="{data_home}"
BIN="{bin_link}"
test -x "$BIN"
sudo systemctl stop "{SYSTEMD_UNIT_NAME}" >/dev/null 2>&1 || true
DIR="$(mktemp -d /tmp/maple-auth-XXXXXX)"
chmod 700 "$DIR"
mkfifo -m 600 "$DIR/grant.fifo"
nohup "$BIN" host authorize-managed \
  --account-id {account} \
  --name {name} \
  --ready-file "$DIR/ready.json" \
  --grant-fifo "$DIR/grant.fifo" \
  --result-file "$DIR/result.json" \
  </dev/null >"$DIR/auth.log" 2>&1 &
for _ in $(seq 1 60); do
  if [ -s "$DIR/ready.json" ]; then
    READY="$(cat "$DIR/ready.json")"
    python3 -c 'import json,sys; print(json.dumps({{"dir":sys.argv[1],"ready":json.loads(sys.argv[2])}}))' "$DIR" "$READY"
    exit 0
  fi
  if [ -s "$DIR/result.json" ]; then
    cat "$DIR/result.json" >&2
    exit 1
  fi
  sleep 0.25
done
cat "$DIR/auth.log" >&2 || true
rm -rf "$DIR"
exit 1
"#,
        account = shell_quote(account_id),
        name = shell_quote(device_name),
    );
    Ok(script)
}

/// Phase 2 of two-step managed-host authorization: writes the single-use grant
/// JWT to the `0600` FIFO, waits for `result.json`, enables/starts the systemd
/// unit, enables remote access, and optionally opens a 5-minute CPace pairing window.
pub fn build_deliver_grant_script(
    auth_dir: &str,
    grant_jwt: &str,
    api_url: Option<&str>,
    open_pairing_window: bool,
) -> Result<String, String> {
    build_deliver_grant_script_with_layout(
        auth_dir,
        grant_jwt,
        api_url,
        open_pairing_window,
        GuestLayout::StandardHome,
    )
}

pub fn build_deliver_grant_script_with_layout(
    auth_dir: &str,
    grant_jwt: &str,
    api_url: Option<&str>,
    open_pairing_window: bool,
    layout: GuestLayout,
) -> Result<String, String> {
    if !auth_dir.starts_with("/tmp/maple-auth-")
        || auth_dir.contains("..")
        || auth_dir
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("Invalid guest auth directory.".into());
    }
    if grant_jwt.is_empty()
        || grant_jwt.len() > 4096
        || grant_jwt
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("Invalid managed-host grant token.".into());
    }
    let api_export = match api_url {
        Some(url) => format!(
            "export MAPLE_API_URL={}\n",
            shell_quote(validate_https_api_url(url)?)
        ),
        None => String::new(),
    };
    let data_home = layout.xdg_data_home_expr();
    let bin_link = format!("{}/current/AppRun", layout.install_root_expr());
    let pairing_block = if open_pairing_window {
        r#"PAIR_JSON="$("$BIN" remote begin-pairing)""#
    } else {
        r#"PAIR_JSON="null""#
    };
    let script = format!(
        r#"set -euo pipefail
{api_export}export XDG_DATA_HOME="{data_home}"
BIN="{bin_link}"
DIR={dir}
trap 'rm -rf "$DIR"' EXIT
test -p "$DIR/grant.fifo"
cat <<'MAPLE_GRANT_EOF' >"$DIR/grant.fifo"
{grant}
MAPLE_GRANT_EOF
AUTH_JSON=""
for _ in $(seq 1 80); do
  if [ -s "$DIR/result.json" ]; then
    AUTH_JSON="$(cat "$DIR/result.json")"
    break
  fi
  sleep 0.25
done
if [ -z "$AUTH_JSON" ]; then
  cat "$DIR/auth.log" >&2 || true
  exit 1
fi
python3 -c 'import json,sys; d=json.loads(sys.argv[1]); sys.exit(0 if d.get("ok") else 1)' "$AUTH_JSON" || {{
  printf '%s\n' "$AUTH_JSON" >&2
  exit 1
}}
sudo systemctl enable --now "{SYSTEMD_UNIT_NAME}"
sudo systemctl restart "{SYSTEMD_UNIT_NAME}"
# Give host serve a brief moment to open its local IPC socket before remote enable.
for _ in $(seq 1 40); do
  if "$BIN" remote enable >/dev/null 2>&1; then
    break
  fi
  sleep 0.25
done
"$BIN" remote enable >/dev/null
{pairing_block}
python3 -c 'import json,sys; print(json.dumps({{"auth":json.loads(sys.argv[1]),"pairing":json.loads(sys.argv[2])}}))' "$AUTH_JSON" "$PAIR_JSON"
"#,
        dir = shell_quote(auth_dir),
        grant = grant_jwt,
    );
    Ok(script)
}

/// Re-ensure the systemd unit exists (e.g. after a Tinfoil Bunker cold boot /
/// image update where `/etc/systemd/system` overlay reset while `/workspace`
/// kept the installed binary and `maple.db`) and start `maple-work-host.service`.
pub fn build_ensure_unit_and_start_script(
    layout: GuestLayout,
    api_url: Option<&str>,
) -> Result<String, String> {
    let api_env_line = match api_url {
        Some(url) => {
            let clean = validate_https_api_url(url)?;
            format!("Environment=\"MAPLE_API_URL={clean}\"\n")
        }
        None => String::new(),
    };
    let work_dir_expr = layout.working_dir_expr();
    let unit_data_home = match layout {
        GuestLayout::StandardHome => "$HOME_DIR/.local/share",
        GuestLayout::WorkspaceRoot => "/workspace/.local/share",
    };
    let unit_bin = match layout {
        GuestLayout::StandardHome => "$HOME_DIR/.local/share/maple-work/current/AppRun",
        GuestLayout::WorkspaceRoot => "/workspace/.local/share/maple-work/current/AppRun",
    };
    Ok(format!(
        r#"set -euo pipefail
HOME_DIR="$HOME"
BIN="{unit_bin}"
test -x "$BIN"
if [ ! -f "/etc/systemd/system/{SYSTEMD_UNIT_NAME}" ]; then
  USER_NAME="$(id -un)"
  sudo tee "/etc/systemd/system/{SYSTEMD_UNIT_NAME}" >/dev/null <<UNIT
[Unit]
Description=Maple Work Headless Host
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=$USER_NAME
WorkingDirectory={work_dir_expr}
Environment="HOME=$HOME_DIR"
Environment="XDG_DATA_HOME={unit_data_home}"
{api_env_line}ExecStart={unit_bin} host serve
ExecStop={unit_bin} host stop
Restart=on-failure
RestartSec=3
TimeoutStopSec=30

[Install]
WantedBy=multi-user.target
UNIT
  sudo systemctl daemon-reload
fi
sudo systemctl enable --now "{SYSTEMD_UNIT_NAME}"
"#
    ))
}

/// Graceful host drain executed over the provider channel before `restart` or `upgrade`.
pub fn build_graceful_drain_script() -> String {
    format!("set -euo pipefail\nsudo systemctl stop {SYSTEMD_UNIT_NAME} || true\n")
}

/// Start/restart the already-enabled host unit after an in-place upgrade.
pub fn build_restart_host_service_script() -> String {
    format!("set -euo pipefail\nsudo systemctl restart {SYSTEMD_UNIT_NAME}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_script_requires_verified_https_url_and_sha256_and_rejects_shell_metachars() {
        assert!(build_install_script(&BootstrapConfig::default()).is_err());

        let valid = BootstrapConfig {
            api_url: Some("https://enclave.trymaple.ai".into()),
            tarball_url: Some(
                "https://updates.maple.ai/agent/stable/linux/maple.tar.gz?sv=2025&sig=abc".into(),
            ),
            tarball_sha256: Some("a".repeat(64)),
            layout: GuestLayout::StandardHome,
        };
        let script = build_install_script(&valid).unwrap();
        assert!(script.len() < MAX_EXEC_BODY_BYTES);
        assert!(script.contains("--proto =https --proto-redir =https"));
        assert!(script.contains("sha256sum -c -"));
        assert!(!script.contains("systemctl enable"));

        let bad_http = BootstrapConfig {
            api_url: Some("http://insecure.example".into()),
            ..valid.clone()
        };
        assert!(build_install_script(&bad_http).is_err());

        let bad_meta = BootstrapConfig {
            api_url: Some("https://enclave.trymaple.ai/$(id)".into()),
            ..valid.clone()
        };
        assert!(build_install_script(&bad_meta).is_err());

        let bad_sha = BootstrapConfig {
            tarball_sha256: Some("not-a-sha".into()),
            ..valid
        };
        assert!(build_install_script(&bad_sha).is_err());
    }

    #[test]
    fn deliver_grant_rejects_traversal_dir_and_stays_under_cap() {
        assert!(build_deliver_grant_script("/etc/passwd", "a.b.c", None, true).is_err());
        assert!(build_deliver_grant_script("/tmp/maple-auth-../x", "a.b.c", None, true).is_err());
        let ok = build_deliver_grant_script(
            "/tmp/maple-auth-123456",
            "header.payload.sig",
            Some("https://enclave.secretgpt.ai"),
            true,
        )
        .unwrap();
        assert!(ok.len() < MAX_EXEC_BODY_BYTES);
        assert!(ok.contains("remote begin-pairing"));
    }
}
