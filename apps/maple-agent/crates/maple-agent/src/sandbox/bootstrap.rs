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
}

impl BootstrapConfig {
    /// Load optional dev/test overrides from controller environment variables.
    pub fn from_env(api_url: Option<String>) -> Self {
        let tarball_url = std::env::var("MAPLE_SANDBOX_LINUX_TARBALL_URL")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let tarball_sha256 = std::env::var("MAPLE_SANDBOX_LINUX_TARBALL_SHA256")
            .ok()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()));
        Self {
            api_url,
            tarball_url,
            tarball_sha256,
        }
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

fn validate_https_url(url: &str) -> Result<&str, String> {
    let trimmed = url.trim();
    if !trimmed.starts_with("https://")
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("Sandbox package/API URL must be a valid https:// URL.".into());
    }
    Ok(trimmed)
}

/// Build the in-VM install/upgrade script for `exe.dev` (`exeuntu` Linux `x86_64`).
/// Downloads via HTTPS inside the VM, verifies SHA-256, atomically swaps
/// `$HOME/.local/share/maple-work/current`, and writes (but does not yet enable)
/// `/etc/systemd/system/maple-work-host.service`.
pub fn build_install_script(config: &BootstrapConfig) -> Result<String, String> {
    let api_env_line = match config.api_url.as_deref() {
        Some(url) => {
            let clean = validate_https_url(url)?;
            format!("Environment=\"MAPLE_API_URL={clean}\"\n")
        }
        None => String::new(),
    };

    let fetch_block = if let Some(url) = config.tarball_url.as_deref() {
        let clean_url = validate_https_url(url)?;
        let sha_check = match config.tarball_sha256.as_deref() {
            Some(sha) => format!(
                "printf '%s  %s\\n' {} \"$ARCHIVE\" | sha256sum -c - >&2\n",
                shell_quote(sha)
            ),
            None => String::new(),
        };
        format!(
            "TARBALL_URL={}\nARCHIVE=\"$TMPDIR/maple-agent.tar.gz\"\ncurl -fsSL --retry 3 --connect-timeout 15 -o \"$ARCHIVE\" \"$TARBALL_URL\"\n{sha_check}",
            shell_quote(clean_url)
        )
    } else {
        format!(
            r#"MANIFEST_URL={manifest}
MANIFEST="$TMPDIR/latest.json"
curl -fsSL --retry 3 --connect-timeout 15 -o "$MANIFEST" "$MANIFEST_URL"
read -r TARBALL_URL EXPECTED_SHA < <(python3 -c '
import json, sys, urllib.parse
outer = json.load(open(sys.argv[1]))
m = json.loads(outer["manifest"]) if isinstance(outer.get("manifest"), str) else outer
plat = (
    (m.get("artifacts") or {{}}).get("linux-x86_64")
    or (m.get("downloads") or {{}}).get("linux-bundle")
    or (m.get("platforms") or {{}}).get("linux-x86_64")
    or m
)
raw_url = plat.get("url") or plat.get("tarball_url") or plat.get("path") or ""
url = urllib.parse.urljoin(sys.argv[2], raw_url) if raw_url.startswith("/") else raw_url
sha = (plat.get("sha256") or "").lower()
if not url.startswith("https://") or len(sha) != 64:
    raise SystemExit("invalid manifest entry")
print(url, sha)
' "$MANIFEST" "$MANIFEST_URL")
ARCHIVE="$TMPDIR/maple-agent.tar.gz"
curl -fsSL --retry 3 --connect-timeout 15 -o "$ARCHIVE" "$TARBALL_URL"
printf '%s  %s\n' "$EXPECTED_SHA" "$ARCHIVE" | sha256sum -c - >&2
"#,
            manifest = shell_quote(DEFAULT_LINUX_MANIFEST_URL)
        )
    };

    let script = format!(
        r#"set -euo pipefail
ROOT="{GUEST_INSTALL_ROOT}"
mkdir -p "$ROOT/releases" "$HOME/.local/share"
TMPDIR="$(mktemp -d)"
trap 'rm -rf "$TMPDIR"' EXIT
{fetch_block}
REL_DIR="$ROOT/releases/$(date -u +%Y%m%dT%H%M%SZ)-$$"
mkdir -p "$REL_DIR"
if file "$ARCHIVE" | grep -qi 'gzip\|tar'; then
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
WorkingDirectory=$HOME_DIR
Environment="HOME=$HOME_DIR"
Environment="XDG_DATA_HOME=$HOME_DIR/.local/share"
{api_env_line}ExecStart=$HOME_DIR/.local/share/maple-work/current/AppRun host serve
ExecStop=$HOME_DIR/.local/share/maple-work/current/AppRun host stop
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
    let api_export = match api_url {
        Some(url) => format!(
            "export MAPLE_API_URL={}\n",
            shell_quote(validate_https_url(url)?)
        ),
        None => String::new(),
    };
    let script = format!(
        r#"set -euo pipefail
{api_export}export XDG_DATA_HOME="$HOME/.local/share"
BIN="{GUEST_BIN_LINK}"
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
            shell_quote(validate_https_url(url)?)
        ),
        None => String::new(),
    };
    let pairing_block = if open_pairing_window {
        r#"PAIR_JSON="$("$BIN" remote begin-pairing)""#
    } else {
        r#"PAIR_JSON="null""#
    };
    let script = format!(
        r#"set -euo pipefail
{api_export}export XDG_DATA_HOME="$HOME/.local/share"
BIN="{GUEST_BIN_LINK}"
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
    fn install_script_stays_under_exec_cap_and_rejects_non_https() {
        let default_script = build_install_script(&BootstrapConfig::default()).unwrap();
        assert!(default_script.len() < MAX_EXEC_BODY_BYTES);
        assert!(default_script.contains(DEFAULT_LINUX_MANIFEST_URL));
        assert!(default_script.contains("sha256sum -c -"));
        assert!(!default_script.contains("systemctl enable"));

        let bad = BootstrapConfig {
            api_url: Some("http://insecure.example".into()),
            ..Default::default()
        };
        assert!(build_install_script(&bad).is_err());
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
