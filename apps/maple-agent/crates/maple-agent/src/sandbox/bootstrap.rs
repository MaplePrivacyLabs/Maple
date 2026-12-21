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
pub const DESKTOP_SYSTEMD_UNIT_NAME: &str = "maple-sandbox-desktop.service";
pub const TINFOIL_IDLE_POWEROFF_DROPIN_DIR: &str = "/etc/systemd/system/idle-poweroff.service.d";
pub const TINFOIL_IDLE_POWEROFF_DROPIN_PATH: &str =
    "/etc/systemd/system/idle-poweroff.service.d/maple-work.conf";
pub const TINFOIL_SANDBOX_DESKTOP_BIN: &str = "/nix/var/nix/profiles/default/bin/sandbox-desktop";
pub const TINFOIL_HOST_WRAPPER_PATH: &str = "/workspace/.local/share/maple-work/run-host.sh";
pub const MANAGED_X11_ENV_VAR: &str = "MAPLE_MANAGED_X11_DESKTOP";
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

/// Safe host wrapper for Tinfoil Bunkers (`GuestLayout::WorkspaceRoot`).
///
/// Waits briefly for `maple-sandbox-desktop.service`'s `xfce4-session` + `xfwm4`
/// to finish starting and verifies X11 connectivity via `xdpyinfo`, then imports
/// only an explicit allowlist of graphical/font/XDG variables (never
/// `LD_LIBRARY_PATH`, `ALSA_PLUGIN_DIR`, `WAYLAND_DISPLAY`, or the desktop's
/// ephemeral `XDG_RUNTIME_DIR`). Falls back cleanly to headless `host serve`
/// when `sandbox-desktop` is absent or unavailable.
const TINFOIL_HOST_WRAPPER_SCRIPT: &str = r#"#!/usr/bin/env bash
set -euo pipefail

ROOT="/workspace/.local/share/maple-work"
BIN="$ROOT/current/AppRun"

unset LD_LIBRARY_PATH ALSA_PLUGIN_DIR WAYLAND_DISPLAY MAPLE_MANAGED_X11_DESKTOP

case ":${PATH:-}:" in
  *":/nix/var/nix/profiles/default/bin:"*) ;;
  *) export PATH="${PATH:-/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin}:/nix/var/nix/profiles/default/bin" ;;
esac
case ":${XDG_DATA_DIRS:-}:" in
  *":/nix/var/nix/profiles/default/share:"*) ;;
  *) export XDG_DATA_DIRS="/nix/var/nix/profiles/default/share:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}" ;;
esac

if [ -x "/nix/var/nix/profiles/default/bin/sandbox-desktop" ]; then
  if env_exports="$(python3 -I - <<'MAPLE_DESKTOP_PROBE_PY'
import os, subprocess, sys, time

UNIT = "maple-sandbox-desktop.service"
ALLOW = {
    "DISPLAY",
    "XAUTHORITY",
    "DBUS_SESSION_BUS_ADDRESS",
    "FONTCONFIG_FILE",
    "XDG_DATA_DIRS",
    "XDG_CONFIG_DIRS",
    "LIBGL_ALWAYS_SOFTWARE",
    "GALLIUM_DRIVER",
    "SDL_VIDEO_FORCE_EGL",
    "VK_DRIVER_FILES",
    "GDK_BACKEND",
    "QT_QPA_PLATFORM",
    "MOZ_ENABLE_WAYLAND",
    "XDG_SESSION_TYPE",
    "XDG_CURRENT_DESKTOP",
    "PULSE_SERVER",
    "PULSE_CLIENTCONFIG",
}
uid = os.getuid()
deadline = time.monotonic() + 15.0

def scan_desktop():
    session_env = None
    has_wm = False
    for entry in os.listdir("/proc"):
        if not entry.isdigit():
            continue
        pdir = f"/proc/{entry}"
        try:
            if os.stat(pdir).st_uid != uid:
                continue
            with open(f"{pdir}/cmdline", "rb") as f:
                argv0 = f.read().split(b"\0", 1)[0]
            base = os.path.basename(argv0)
            if base not in (b"xfce4-session", b".xfce4-session-wrapped", b"xfwm4", b".xfwm4-wrapped"):
                continue
            with open(f"{pdir}/cgroup", "r", encoding="utf-8", errors="replace") as f:
                cgroup = f.read()
            if UNIT not in cgroup:
                continue
            if base in (b"xfwm4", b".xfwm4-wrapped"):
                has_wm = True
                continue
            with open(f"{pdir}/environ", "rb") as f:
                raw = f.read()
        except OSError:
            continue
        env = {}
        for item in raw.split(b"\0"):
            if b"=" not in item:
                continue
            k, v = item.split(b"=", 1)
            ks = k.decode("utf-8", "ignore")
            vs = v.decode("utf-8", "ignore")
            if (ks in ALLOW or ks == "PATH") and "\n" not in vs and "\r" not in vs and "\0" not in vs:
                env[ks] = vs
        if (
            env.get("DISPLAY")
            and env.get("XAUTHORITY")
            and os.path.isfile(env["XAUTHORITY"])
            and env.get("DBUS_SESSION_BUS_ADDRESS")
        ):
            session_env = env
    return session_env if (session_env and has_wm) else None

def x11_ready(env):
    probe_env = os.environ.copy()
    probe_env.pop("LD_LIBRARY_PATH", None)
    probe_env["DISPLAY"] = env["DISPLAY"]
    probe_env["XAUTHORITY"] = env["XAUTHORITY"]
    if env.get("PATH"):
        probe_env["PATH"] = env["PATH"]
    try:
        res = subprocess.run(
            ["xdpyinfo"],
            env=probe_env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=2.0,
        )
        return res.returncode == 0
    except Exception:
        return False

def sh_quote(s):
    return "'" + s.replace("'", "'\\''") + "'"

while time.monotonic() < deadline:
    env = scan_desktop()
    if env and x11_ready(env):
        lines = []
        for k in sorted(ALLOW):
            if env.get(k):
                lines.append(f"export {k}={sh_quote(env[k])}")
        if env.get("PATH"):
            lines.append(f"export PATH={sh_quote(env['PATH'])}")
        lines.append("export MAPLE_MANAGED_X11_DESKTOP='1'")
        sys.stdout.write("\n".join(lines) + "\n")
        sys.exit(0)
    time.sleep(0.25)
sys.exit(1)
MAPLE_DESKTOP_PROBE_PY
  )"; then
    eval "$env_exports"
  fi
fi

exec "$BIN" host serve
"#;

/// Render the idempotent systemd unit (and Tinfoil desktop supervisor + wrapper)
/// reconciliation shell snippet shared by install, ensure, and reauthorize.
///
/// Sets `RECONCILE_CHANGED=1` when any managed unit or wrapper file changed so
/// callers know whether an already-running host needs a restart.
fn render_systemd_reconcile_snippet(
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

    match layout {
        GuestLayout::StandardHome => Ok(format!(
            r#"USER_NAME="$(id -un)"
HOME_DIR="$HOME"
RECONCILE_CHANGED=0
UNIT_TMP="$(mktemp)"
cat >"$UNIT_TMP" <<UNIT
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
TimeoutStopSec=45

[Install]
WantedBy=multi-user.target
UNIT
if ! sudo cmp -s "$UNIT_TMP" "/etc/systemd/system/{SYSTEMD_UNIT_NAME}" 2>/dev/null; then
  sudo install -m 0644 "$UNIT_TMP" "/etc/systemd/system/{SYSTEMD_UNIT_NAME}"
  RECONCILE_CHANGED=1
fi
rm -f "$UNIT_TMP"
if [ "$RECONCILE_CHANGED" = "1" ]; then
  sudo systemctl daemon-reload
fi
"#
        )),
        GuestLayout::WorkspaceRoot => Ok(format!(
            r#"USER_NAME="$(id -un)"
HOME_DIR="$HOME"
RECONCILE_CHANGED=0
SYSTEMD_CHANGED=0
mkdir -p "/workspace/.local/share/maple-work"
WRAPPER_TMP="$(mktemp)"
cat >"$WRAPPER_TMP" <<'MAPLE_HOST_WRAPPER'
{TINFOIL_HOST_WRAPPER_SCRIPT}MAPLE_HOST_WRAPPER
if ! cmp -s "$WRAPPER_TMP" "{TINFOIL_HOST_WRAPPER_PATH}" 2>/dev/null; then
  install -m 0755 "$WRAPPER_TMP" "{TINFOIL_HOST_WRAPPER_PATH}"
  RECONCILE_CHANGED=1
fi
rm -f "$WRAPPER_TMP"
if [ -x "{TINFOIL_SANDBOX_DESKTOP_BIN}" ]; then
  DESKTOP_UNIT_TMP="$(mktemp)"
  cat >"$DESKTOP_UNIT_TMP" <<DESKTOP_UNIT
[Unit]
Description=Maple Work Sandbox Desktop
After=network-online.target
StartLimitIntervalSec=60
StartLimitBurst=5

[Service]
Type=simple
User=$USER_NAME
WorkingDirectory=/workspace
Environment="HOME=$HOME_DIR"
ExecStart={TINFOIL_SANDBOX_DESKTOP_BIN}
Restart=always
RestartSec=3
TimeoutStopSec=15

[Install]
WantedBy=multi-user.target
DESKTOP_UNIT
  if ! sudo cmp -s "$DESKTOP_UNIT_TMP" "/etc/systemd/system/{DESKTOP_SYSTEMD_UNIT_NAME}" 2>/dev/null; then
    sudo install -m 0644 "$DESKTOP_UNIT_TMP" "/etc/systemd/system/{DESKTOP_SYSTEMD_UNIT_NAME}"
    SYSTEMD_CHANGED=1
    RECONCILE_CHANGED=1
  fi
  rm -f "$DESKTOP_UNIT_TMP"
fi
UNIT_TMP="$(mktemp)"
cat >"$UNIT_TMP" <<UNIT
[Unit]
Description=Maple Work Headless Host
After=network-online.target {DESKTOP_SYSTEMD_UNIT_NAME}
Wants=network-online.target {DESKTOP_SYSTEMD_UNIT_NAME}

[Service]
Type=simple
User=$USER_NAME
WorkingDirectory={work_dir_expr}
RuntimeDirectory=maple-work-host
RuntimeDirectoryMode=0700
Environment="HOME=$HOME_DIR"
Environment="XDG_DATA_HOME={unit_data_home}"
Environment="XDG_RUNTIME_DIR=/run/maple-work-host"
{api_env_line}ExecStart={TINFOIL_HOST_WRAPPER_PATH}
ExecStop={unit_bin} host stop
Restart=on-failure
RestartSec=3
TimeoutStopSec=45

[Install]
WantedBy=multi-user.target
UNIT
if ! sudo cmp -s "$UNIT_TMP" "/etc/systemd/system/{SYSTEMD_UNIT_NAME}" 2>/dev/null; then
  sudo install -m 0644 "$UNIT_TMP" "/etc/systemd/system/{SYSTEMD_UNIT_NAME}"
  SYSTEMD_CHANGED=1
  RECONCILE_CHANGED=1
fi
rm -f "$UNIT_TMP"
IDLE_DROPIN_TMP="$(mktemp)"
cat >"$IDLE_DROPIN_TMP" <<IDLE_DROPIN
[Unit]
ConditionPathExistsGlob=!/sys/fs/cgroup/system.slice/{SYSTEMD_UNIT_NAME}
IDLE_DROPIN
if ! sudo cmp -s "$IDLE_DROPIN_TMP" "{TINFOIL_IDLE_POWEROFF_DROPIN_PATH}" 2>/dev/null; then
  sudo install -d -m 0755 "{TINFOIL_IDLE_POWEROFF_DROPIN_DIR}"
  sudo install -m 0644 "$IDLE_DROPIN_TMP" "{TINFOIL_IDLE_POWEROFF_DROPIN_PATH}"
  SYSTEMD_CHANGED=1
fi
rm -f "$IDLE_DROPIN_TMP"
if command -v loginctl >/dev/null 2>&1; then
  sudo loginctl enable-linger "$USER_NAME" >/dev/null 2>&1 || true
fi
if [ "$SYSTEMD_CHANGED" = "1" ]; then
  sudo systemctl daemon-reload
fi
"#
        )),
    }
}

/// Build the in-VM install/upgrade script for cloud sandboxes (`exe.dev` and Tinfoil).
/// Downloads via HTTPS (with `--proto =https --proto-redir =https`) using the
/// controller-verified package URL and SHA-256 digest, atomically swaps
/// `$ROOT/current`, and writes (but does not yet enable) the systemd unit(s).
pub fn build_install_script(config: &BootstrapConfig) -> Result<String, String> {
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
    let reconcile_block =
        render_systemd_reconcile_snippet(config.layout, config.api_url.as_deref())?;

    let script = format!(
        r#"set -euo pipefail
ROOT="{root_expr}"
mkdir -p "$ROOT/releases" "{data_home_expr}"
TMPDIR="$(mktemp -d)"
trap 'rm -rf "$TMPDIR"' EXIT
{fetch_block}
REL_DIR="$ROOT/releases/$(date -u +%Y%m%dT%H%M%SZ)-$$"
mkdir -p "$REL_DIR"
ARCHIVE_KIND="$(python3 -I -c '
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
  python3 -I -c 'import zipfile,sys; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])' "$ARCHIVE" "$ZIP_DIR"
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
{reconcile_block}"$ROOT/current/AppRun" --version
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
    python3 -I -c 'import json,sys; print(json.dumps({{"dir":sys.argv[1],"ready":json.loads(sys.argv[2])}}))' "$DIR" "$READY"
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
        r#"PAIR_JSON="$(MAPLE_HOST_NO_AUTOSTART=1 "$BIN" remote begin-pairing)""#
    } else {
        r#"PAIR_JSON="null""#
    };
    let desktop_enable_block = match layout {
        GuestLayout::StandardHome => String::new(),
        GuestLayout::WorkspaceRoot => format!(
            r#"if [ -f "/etc/systemd/system/{DESKTOP_SYSTEMD_UNIT_NAME}" ]; then
  sudo systemctl enable --now "{DESKTOP_SYSTEMD_UNIT_NAME}" >/dev/null 2>&1 || true
fi
"#
        ),
    };
    let wrapper_wait_block = match layout {
        GuestLayout::StandardHome => String::new(),
        GuestLayout::WorkspaceRoot => format!(
            r#"# Wait until the systemd-owned host wrapper has exec'd `AppRun host serve`
# and bound its Unix IPC socket before running `remote enable` (prevents older
# guest binaries that don't honor MAPLE_HOST_NO_AUTOSTART from racing systemd).
python3 -I - <<'MAPLE_WAIT_SOCK_PY'
import os, subprocess, time

uid = os.getuid()
sock_prefix = f"/tmp/maple-agent-{{uid}}/"
deadline = time.monotonic() + 25.0
while time.monotonic() < deadline:
    try:
        pid_s = subprocess.check_output(
            ["systemctl", "show", "-p", "MainPID", "--value", "{SYSTEMD_UNIT_NAME}"],
            text=True,
            timeout=2.0,
        ).strip()
        pid = int(pid_s)
        if pid > 1:
            with open(f"/proc/{{pid}}/comm", "rb") as f:
                comm = f.read().strip()
            if comm not in (b"bash", b"sh", b"run-host.sh", b"AppRun"):
                with open("/proc/net/unix", "r", encoding="utf-8", errors="ignore") as f:
                    if sock_prefix in f.read():
                        break
    except Exception:
        pass
    time.sleep(0.25)
MAPLE_WAIT_SOCK_PY
"#
        ),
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
python3 -I -c 'import json,sys; d=json.loads(sys.argv[1]); sys.exit(0 if d.get("ok") else 1)' "$AUTH_JSON" || {{
  printf '%s\n' "$AUTH_JSON" >&2
  exit 1
}}
{desktop_enable_block}sudo systemctl enable "{SYSTEMD_UNIT_NAME}"
sudo systemctl restart "{SYSTEMD_UNIT_NAME}"
{wrapper_wait_block}# Wait for the systemd-owned host to open its local IPC socket without auto-spawning a competing host.
for _ in $(seq 1 120); do
  if MAPLE_HOST_NO_AUTOSTART=1 "$BIN" remote enable >/dev/null 2>&1; then
    break
  fi
  sleep 0.25
done
MAPLE_HOST_NO_AUTOSTART=1 "$BIN" remote enable >/dev/null
{pairing_block}
python3 -I -c 'import json,sys; print(json.dumps({{"auth":json.loads(sys.argv[1]),"pairing":json.loads(sys.argv[2])}}))' "$AUTH_JSON" "$PAIR_JSON"
"#,
        dir = shell_quote(auth_dir),
        grant = grant_jwt,
    );
    Ok(script)
}

/// Reconcile managed systemd unit(s) (and Tinfoil host wrapper) without starting
/// the host service yet (used by `Reauthorize` when `AppRun` is already installed
/// but `/etc/systemd/system` reset or still holds a pre-desktop unit).
pub fn build_reconcile_units_script(
    layout: GuestLayout,
    api_url: Option<&str>,
) -> Result<String, String> {
    let unit_bin = match layout {
        GuestLayout::StandardHome => "$HOME/.local/share/maple-work/current/AppRun",
        GuestLayout::WorkspaceRoot => "/workspace/.local/share/maple-work/current/AppRun",
    };
    let reconcile_block = render_systemd_reconcile_snippet(layout, api_url)?;
    Ok(format!(
        r#"set -euo pipefail
BIN="{unit_bin}"
test -x "$BIN"
{reconcile_block}"#
    ))
}

/// Re-ensure the systemd unit(s) exist and are up to date (e.g. after a Tinfoil
/// Bunker cold boot / image update where `/etc/systemd/system` overlay reset
/// while `/workspace` kept the installed binary and `maple.db`) and start them.
pub fn build_ensure_unit_and_start_script(
    layout: GuestLayout,
    api_url: Option<&str>,
) -> Result<String, String> {
    let unit_bin = match layout {
        GuestLayout::StandardHome => "$HOME/.local/share/maple-work/current/AppRun",
        GuestLayout::WorkspaceRoot => "/workspace/.local/share/maple-work/current/AppRun",
    };
    let reconcile_block = render_systemd_reconcile_snippet(layout, api_url)?;
    let desktop_start_block = match layout {
        GuestLayout::StandardHome => String::new(),
        GuestLayout::WorkspaceRoot => format!(
            r#"if [ -f "/etc/systemd/system/{DESKTOP_SYSTEMD_UNIT_NAME}" ]; then
  sudo systemctl enable --now "{DESKTOP_SYSTEMD_UNIT_NAME}" >/dev/null 2>&1 || true
fi
"#
        ),
    };
    Ok(format!(
        r#"set -euo pipefail
BIN="{unit_bin}"
test -x "$BIN"
{reconcile_block}{desktop_start_block}if [ "$RECONCILE_CHANGED" = "1" ] && sudo systemctl is-active --quiet "{SYSTEMD_UNIT_NAME}"; then
  sudo systemctl enable "{SYSTEMD_UNIT_NAME}"
  sudo systemctl restart "{SYSTEMD_UNIT_NAME}"
else
  sudo systemctl enable --now "{SYSTEMD_UNIT_NAME}"
fi
"#
    ))
}

/// Graceful host drain executed over the provider channel before `restart` or `upgrade`.
pub fn build_graceful_drain_script() -> String {
    format!("set -euo pipefail\nsudo systemctl stop {SYSTEMD_UNIT_NAME} || true\n")
}

/// Start/restart the already-enabled host unit after an in-place upgrade.
pub fn build_restart_host_service_script() -> String {
    build_restart_host_service_script_with_layout(GuestLayout::StandardHome)
}

/// Start/restart the managed service(s) after an in-place upgrade. On Tinfoil
/// Bunkers (`GuestLayout::WorkspaceRoot`), enables and starts the supervised
/// desktop unit if present (without restarting an already-running desktop)
/// before restarting the Maple Work host.
pub fn build_restart_host_service_script_with_layout(layout: GuestLayout) -> String {
    match layout {
        GuestLayout::StandardHome => {
            format!("set -euo pipefail\nsudo systemctl restart {SYSTEMD_UNIT_NAME}\n")
        }
        GuestLayout::WorkspaceRoot => format!(
            r#"set -euo pipefail
if [ -f "/etc/systemd/system/{DESKTOP_SYSTEMD_UNIT_NAME}" ]; then
  sudo systemctl enable --now "{DESKTOP_SYSTEMD_UNIT_NAME}" >/dev/null 2>&1 || true
fi
sudo systemctl enable "{SYSTEMD_UNIT_NAME}"
sudo systemctl restart "{SYSTEMD_UNIT_NAME}"
"#
        ),
    }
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
        assert!(ok.contains("MAPLE_HOST_NO_AUTOSTART=1"));
        assert!(!ok.contains(DESKTOP_SYSTEMD_UNIT_NAME));
    }

    #[test]
    fn tinfoil_install_script_writes_supervised_desktop_and_safe_wrapper_while_keeping_standard_home_clean()
     {
        let base = BootstrapConfig {
            api_url: Some("https://enclave.trymaple.ai".into()),
            tarball_url: Some("https://updates.maple.ai/agent/stable/linux/maple.tar.gz".into()),
            tarball_sha256: Some("b".repeat(64)),
            layout: GuestLayout::StandardHome,
        };
        let exe_script = build_install_script(&base).unwrap();
        assert!(exe_script.len() < 32 * 1024);
        assert!(!exe_script.contains("sandbox-desktop"));
        assert!(!exe_script.contains("run-host.sh"));
        assert!(!exe_script.contains(DESKTOP_SYSTEMD_UNIT_NAME));

        let tinfoil = base.with_layout(GuestLayout::WorkspaceRoot);
        let tf_script = build_install_script(&tinfoil).unwrap();
        assert!(tf_script.len() < MAX_EXEC_BODY_BYTES);
        assert!(!tf_script.contains("systemctl enable"));
        assert!(tf_script.contains(DESKTOP_SYSTEMD_UNIT_NAME));
        assert!(tf_script.contains("<<'MAPLE_HOST_WRAPPER'"));
        assert!(tf_script.contains("RuntimeDirectory=maple-work-host"));
        assert!(tf_script.contains("XDG_RUNTIME_DIR=/run/maple-work-host"));
        assert!(tf_script.contains(
            "unset LD_LIBRARY_PATH ALSA_PLUGIN_DIR WAYLAND_DISPLAY MAPLE_MANAGED_X11_DESKTOP"
        ));
        assert!(tf_script.contains("MAPLE_MANAGED_X11_DESKTOP='1'"));
        assert!(tf_script.contains("python3 -I - <<'MAPLE_DESKTOP_PROBE_PY'"));
        assert!(tf_script.contains("Restart=always"));
        assert!(tf_script.contains("TimeoutStopSec=45"));
        assert!(tf_script.contains(TINFOIL_IDLE_POWEROFF_DROPIN_PATH));
        assert!(tf_script.contains(
            "ConditionPathExistsGlob=!/sys/fs/cgroup/system.slice/maple-work-host.service"
        ));
        assert!(tf_script.contains("sudo loginctl enable-linger \"$USER_NAME\""));
        assert!(!exe_script.contains(TINFOIL_IDLE_POWEROFF_DROPIN_PATH));
        assert!(!exe_script.contains("loginctl enable-linger"));
    }

    #[test]
    fn tinfoil_lifecycle_scripts_reconcile_idempotently_and_avoid_host_autostart_race() {
        let deliver = build_deliver_grant_script_with_layout(
            "/tmp/maple-auth-999999",
            "header.payload.sig",
            Some("https://enclave.trymaple.ai"),
            true,
            GuestLayout::WorkspaceRoot,
        )
        .unwrap();
        assert!(deliver.contains(DESKTOP_SYSTEMD_UNIT_NAME));
        assert!(deliver.contains("sudo systemctl enable \"maple-work-host.service\""));
        assert!(!deliver.contains("sudo systemctl enable --now \"maple-work-host.service\""));
        assert!(deliver.contains("MAPLE_HOST_NO_AUTOSTART=1 \"$BIN\" remote enable"));
        assert!(deliver.contains("MAPLE_HOST_NO_AUTOSTART=1 \"$BIN\" remote begin-pairing"));
        assert!(deliver.contains("MAPLE_WAIT_SOCK_PY"));
        assert!(deliver.contains("python3 -I - <<'MAPLE_WAIT_SOCK_PY'"));

        let ensure = build_ensure_unit_and_start_script(
            GuestLayout::WorkspaceRoot,
            Some("https://enclave.trymaple.ai"),
        )
        .unwrap();
        assert!(ensure.contains("cmp -s"));
        assert!(!ensure.contains("if [ ! -f \"/etc/systemd/system/maple-work-host.service\" ]"));
        assert!(ensure.contains(DESKTOP_SYSTEMD_UNIT_NAME));
        assert!(ensure.contains("RECONCILE_CHANGED"));

        let reconcile = build_reconcile_units_script(
            GuestLayout::WorkspaceRoot,
            Some("https://enclave.trymaple.ai"),
        )
        .unwrap();
        assert!(reconcile.contains(DESKTOP_SYSTEMD_UNIT_NAME));
        assert!(!reconcile.contains("systemctl enable"));
        assert!(!reconcile.contains("systemctl restart"));

        let restart_tf = build_restart_host_service_script_with_layout(GuestLayout::WorkspaceRoot);
        assert!(restart_tf.contains(&format!(
            "sudo systemctl enable --now \"{DESKTOP_SYSTEMD_UNIT_NAME}\""
        )));
        assert!(!restart_tf.contains(&format!("systemctl restart {DESKTOP_SYSTEMD_UNIT_NAME}")));
        assert!(restart_tf.contains(&format!("sudo systemctl restart \"{SYSTEMD_UNIT_NAME}\"")));

        let restart_exe = build_restart_host_service_script_with_layout(GuestLayout::StandardHome);
        assert!(!restart_exe.contains(DESKTOP_SYSTEMD_UNIT_NAME));
    }

    #[cfg(unix)]
    #[test]
    fn generated_tinfoil_scripts_pass_bash_syntax_check() {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let cfg = BootstrapConfig {
            api_url: Some("https://enclave.trymaple.ai".into()),
            tarball_url: Some("https://updates.maple.ai/agent/stable/linux/maple.tar.gz".into()),
            tarball_sha256: Some("c".repeat(64)),
            layout: GuestLayout::WorkspaceRoot,
        };
        let scripts = [
            ("wrapper", TINFOIL_HOST_WRAPPER_SCRIPT.to_string()),
            ("install_tinfoil", build_install_script(&cfg).unwrap()),
            (
                "install_exe",
                build_install_script(&cfg.with_layout(GuestLayout::StandardHome)).unwrap(),
            ),
            (
                "deliver_tinfoil",
                build_deliver_grant_script_with_layout(
                    "/tmp/maple-auth-syntax",
                    "header.payload.sig",
                    Some("https://enclave.trymaple.ai"),
                    true,
                    GuestLayout::WorkspaceRoot,
                )
                .unwrap(),
            ),
            (
                "ensure_tinfoil",
                build_ensure_unit_and_start_script(
                    GuestLayout::WorkspaceRoot,
                    Some("https://enclave.trymaple.ai"),
                )
                .unwrap(),
            ),
            (
                "reconcile_tinfoil",
                build_reconcile_units_script(
                    GuestLayout::WorkspaceRoot,
                    Some("https://enclave.trymaple.ai"),
                )
                .unwrap(),
            ),
            (
                "restart_tinfoil",
                build_restart_host_service_script_with_layout(GuestLayout::WorkspaceRoot),
            ),
        ];

        for (label, script) in scripts {
            let mut child = Command::new("bash")
                .arg("-n")
                .stdin(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("bash should be available on unix");
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(script.as_bytes())
                .unwrap();
            let output = child.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "bash -n failed for {label}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}
