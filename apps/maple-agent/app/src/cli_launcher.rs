//! The `maple-agent` command for terminals and ACP clients.
//!
//! An installed app can write a small launcher script that execs the app
//! where it is installed: `/usr/local/bin` on macOS for system `/Applications`
//! bundles (through an administrator prompt when the folder is not writable),
//! and `~/.local/bin` for per-user macOS installs (`~/Applications`), unpackaged
//! development overrides, and Linux. A script rather than a copy keeps the
//! command current across updates, which replace the app in place; rather than
//! a symlink, it keeps `current_exe()` inside the bundle, which macOS would
//! otherwise report as the symlink's path. Maple replaces or removes only a
//! file that carries its own marker. The Linux installer already writes its own
//! wrapper at the same path, which this treats as installed when it runs this
//! app.

use std::path::{Path, PathBuf};

#[cfg(unix)]
const MARKER: &str = "# maple-agent-cli-launcher-v1";
/// The marker of the wrapper `scripts/linux-install.py` writes.
#[cfg(unix)]
const LINUX_INSTALLER_MARKER: &str = "# maple-agent-user-install-v1";
/// Larger files are not a launcher Maple wrote.
#[cfg(unix)]
const MAX_LAUNCHER_BYTES: u64 = 4096;

#[cfg(unix)]
const ROOT_UID: u32 = 0;
#[cfg(unix)]
const WHEEL_GID: u32 = 0;
#[cfg(unix)]
const MACOS_ADMIN_GID: u32 = 80;

#[cfg(unix)]
const WORLD_WRITE: u32 = 0o002;
#[cfg(unix)]
const GROUP_WRITE: u32 = 0o020;
#[cfg(unix)]
const WORLD_READ_EXEC: u32 = 0o005;
#[cfg(unix)]
const ANY_EXEC: u32 = 0o111;
#[cfg(unix)]
const LAUNCHER_MODE: u32 = 0o755;

/// Why the command line launcher is not offered in this build or environment.
/// Variants are constructed on their respective target platforms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum UnavailableReason {
    Unpackaged,
    NoHomeDir,
    LocateApp,
    MacosTemporaryLocation,
    Flatpak,
    Windows,
    UnsupportedPlatform,
    CheckFailed,
    NonUtf8InstallPath,
}

/// Source-owned failures from installing or removing the launcher.
/// Variants are constructed on their respective target platforms.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum LauncherError {
    Unavailable(UnavailableReason),
    Cancelled,
    AdminPromptFailed,
    AdminChangeFailed,
    AdminUnavailable,
    UnsafeDirectory { dir: String },
    Foreign { path: String },
    WriteFailed { path: String, detail: String },
    RemoveFailed { path: String, detail: String },
    InvalidPath,
    TaskFailed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
// Windows only reports `Unavailable` until its installer adds the command.
#[cfg_attr(not(unix), allow(dead_code))]
pub enum LauncherState {
    /// This build cannot install the command; the reason is formatted by the UI.
    Unavailable(UnavailableReason),
    Missing,
    /// Maple's launcher runs this app.
    Installed,
    /// The Linux installer's wrapper provides the command for this app.
    InstalledByInstaller,
    /// Maple's launcher runs a different copy of the app or lost execute bits.
    Stale,
    /// A file Maple did not write already uses the name.
    Foreign,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LauncherStatus {
    pub state: LauncherState,
    pub command: &'static str,
    /// The launcher's path, with the home folder shown as `~`.
    pub display_path: String,
    /// The launcher's folder, with the home folder shown as `~`.
    pub display_dir: String,
    /// Whether the launcher's folder is on the login shell's PATH; `None`
    /// when that is unknown or does not matter.
    pub on_path: Option<bool>,
}

impl LauncherStatus {
    pub(crate) fn unavailable(reason: UnavailableReason) -> Self {
        Self {
            state: LauncherState::Unavailable(reason),
            command: command_name(),
            display_path: String::new(),
            display_dir: String::new(),
            on_path: None,
        }
    }
}

/// Where the launcher goes and what it runs.
#[derive(Clone, Debug)]
struct Plan {
    home: PathBuf,
    launcher: PathBuf,
    // Windows has no launcher to point at it yet.
    #[cfg_attr(not(unix), allow(dead_code))]
    target: PathBuf,
    command: &'static str,
    /// Whether this plan targets macOS's system-wide `/usr/local/bin` folder
    /// and may escalate through the macOS administrator prompt.
    #[cfg_attr(not(unix), allow(dead_code))]
    allow_admin: bool,
}

impl Plan {
    fn status(&self, state: LauncherState) -> LauncherStatus {
        let dir = self.launcher.parent().unwrap_or(&self.home);
        LauncherStatus {
            state,
            command: self.command,
            display_path: display(&self.home, &self.launcher),
            display_dir: display(&self.home, dir),
            on_path: None,
        }
    }
}

/// The command name matches the Linux installer's: Dev installs side by side.
fn command_name() -> &'static str {
    if crate::profile::PROFILE == "dev" {
        "maple-agent-dev"
    } else {
        "maple-agent"
    }
}

/// Local builds can name the executable to launch, so the row can be
/// exercised without a package. Installed builds ignore it.
const TARGET_OVERRIDE: &str = "MAPLE_CLI_LAUNCHER_TARGET";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DestinationScope {
    System,
    PerUser,
}

#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteMode {
    Create,
    Replace,
}

fn plan() -> Result<Plan, UnavailableReason> {
    let packaged = crate::profile::PACKAGED;
    let target = if packaged {
        installed_target()?
    } else {
        parse_target_override(crate::env::env_string(TARGET_OVERRIDE))?
    };
    let home = dirs::home_dir().ok_or(UnavailableReason::NoHomeDir)?;
    let command = command_name();
    let global_target_ok =
        packaged && is_system_macos_app(&target) && macos_system_target_shareable(&target);
    let global_dir_ok = global_target_ok && macos_system_dir_usable(Path::new("/usr/local/bin"));
    let scope = if global_target_ok && global_dir_ok {
        DestinationScope::System
    } else {
        DestinationScope::PerUser
    };
    let (dir, allow_admin) = launcher_destination(&home, scope);
    let launcher = dir.join(command);
    Ok(Plan {
        home,
        launcher,
        target,
        command,
        allow_admin,
    })
}

fn parse_target_override(value: Option<String>) -> Result<PathBuf, UnavailableReason> {
    let Some(raw) = value else {
        return Err(UnavailableReason::Unpackaged);
    };
    let path = PathBuf::from(raw);
    if !path.is_absolute() {
        return Err(UnavailableReason::LocateApp);
    }
    Ok(path)
}

/// System-installed macOS bundles under `/Applications/` install globally into
/// `/usr/local/bin` when both the bundle and `/usr/local/bin` pass safety
/// checks; per-user bundles (e.g. `~/Applications/`), restricted bundles,
/// unpackaged development overrides, and Linux install per-user into
/// `~/.local/bin`.
fn launcher_destination(home: &Path, scope: DestinationScope) -> (PathBuf, bool) {
    if cfg!(target_os = "macos") && scope == DestinationScope::System {
        (PathBuf::from("/usr/local/bin"), true)
    } else {
        (home.join(".local").join("bin"), false)
    }
}

/// Returns the enclosing `.app` bundle directory for an executable at
/// `<...>/<Name>.app/Contents/MacOS/<binary>`.
fn macos_bundle_app_dir(target: &Path) -> Option<&Path> {
    let macos_dir = target.parent()?;
    let contents_dir = macos_dir.parent()?;
    let app_dir = contents_dir.parent()?;
    let is_macos_dir = macos_dir.file_name() == Some(std::ffi::OsStr::new("MacOS"));
    let is_contents_dir = contents_dir.file_name() == Some(std::ffi::OsStr::new("Contents"));
    let is_app_bundle = app_dir.extension() == Some(std::ffi::OsStr::new("app"));
    (is_macos_dir && is_contents_dir && is_app_bundle).then_some(app_dir)
}

/// True only for a canonical bundle path inside the system `/Applications`
/// directory (not `~/Applications` or another user-controlled path).
fn is_system_macos_app(target: &Path) -> bool {
    target.starts_with("/Applications") && macos_bundle_app_dir(target).is_some()
}

#[cfg(unix)]
fn is_world_writable(mode: u32) -> bool {
    (mode & WORLD_WRITE) != 0
}

#[cfg(unix)]
fn is_group_writable(mode: u32) -> bool {
    (mode & GROUP_WRITE) != 0
}

#[cfg(unix)]
fn is_world_readable_and_executable(mode: u32) -> bool {
    (mode & WORLD_READ_EXEC) == WORLD_READ_EXEC
}

#[cfg(unix)]
fn is_root_owned_by_group(uid: u32, gid: u32, expected_gid: u32) -> bool {
    uid == ROOT_UID && gid == expected_gid
}

/// Verify that a `/Applications/.../*.app/Contents/MacOS/<bin>` target, every
/// intermediate directory under `/Applications`, and its enclosing bundle
/// directories are non-symlinked, readable/executable by other users (`o+rx`),
/// never world-writable (`!o+w`), and never group-writable by a non-root group
/// before exposing it globally in `/usr/local/bin`.
#[cfg(unix)]
fn macos_system_target_shareable(target: &Path) -> bool {
    macos_system_target_shareable_under(target, Path::new("/Applications"))
}

#[cfg(unix)]
fn macos_system_target_shareable_under(target: &Path, apps_root: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    if macos_bundle_app_dir(target).is_none() || !target.starts_with(apps_root) {
        return false;
    }
    let Some(macos_dir) = target.parent() else {
        return false;
    };

    // Check every directory from `apps_root` down to `target`'s parent, then `target` itself.
    let mut dirs = checked_dir_chain(macos_dir, apps_root);
    dirs.insert(0, apps_root.to_path_buf());

    for dir in dirs {
        let Ok(metadata) = std::fs::symlink_metadata(&dir) else {
            return false;
        };
        let mode = metadata.mode();
        if !metadata.file_type().is_dir()
            || is_world_writable(mode)
            || !is_world_readable_and_executable(mode)
        {
            return false;
        }
        if is_group_writable(mode) {
            // macOS's `/Applications` root itself is `root:admin` (0:80) mode 0775.
            // Every path inside it must reject group-write unless owned by `root:wheel`.
            let is_macos_apps_root = dir == Path::new("/Applications")
                && metadata.uid() == ROOT_UID
                && matches!(metadata.gid(), WHEEL_GID | MACOS_ADMIN_GID);
            let is_root_wheel = is_root_owned_by_group(metadata.uid(), metadata.gid(), WHEEL_GID);
            if !is_macos_apps_root && !is_root_wheel {
                return false;
            }
        }
    }

    let Ok(metadata) = std::fs::symlink_metadata(target) else {
        return false;
    };
    let mode = metadata.mode();
    let is_root_wheel = is_root_owned_by_group(metadata.uid(), metadata.gid(), WHEEL_GID);
    let unsafe_group_writable = is_group_writable(mode) && !is_root_wheel;
    metadata.file_type().is_file()
        && !is_world_writable(mode)
        && !unsafe_group_writable
        && is_world_readable_and_executable(mode)
}

#[cfg(not(unix))]
fn macos_system_target_shareable(_target: &Path) -> bool {
    false
}

/// Every existing directory along `dir` must be a real, non-symlink directory
/// that is not world-writable before the unprivileged path writes into it.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn system_dir_chain_safe_unprivileged(dir: &Path, stop_at: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    for candidate in checked_dir_chain(dir, stop_at) {
        let metadata = match std::fs::symlink_metadata(&candidate) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return false,
        };
        if !metadata.file_type().is_dir() || is_world_writable(metadata.mode()) {
            return false;
        }
    }
    true
}

#[cfg(any(target_os = "macos", all(test, unix)))]
fn macos_system_dir_usable_under(
    dir: &Path,
    stop_at: &Path,
    expected_uid: u32,
    expected_gid: u32,
) -> bool {
    if dir_needs_admin(dir) {
        verify_privileged_dirs(dir, stop_at, expected_uid, expected_gid).is_ok()
    } else {
        system_dir_chain_safe_unprivileged(dir, stop_at)
    }
}

/// True when `/usr/local/bin` is either directly writable by this user (with a
/// non-symlink, non-world-writable directory chain) or passes the root-only
/// directory hierarchy safety check for privilege escalation. Otherwise callers
/// fall back to `~/.local/bin`.
#[cfg(target_os = "macos")]
fn macos_system_dir_usable(dir: &Path) -> bool {
    macos_system_dir_usable_under(dir, Path::new("/"), ROOT_UID, WHEEL_GID)
}

#[cfg(not(target_os = "macos"))]
fn macos_system_dir_usable(_dir: &Path) -> bool {
    false
}

#[cfg(target_os = "macos")]
fn installed_target() -> Result<PathBuf, UnavailableReason> {
    let executable = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|_| UnavailableReason::LocateApp)?;
    macos_target(executable)
}

/// Accept only an executable inside an app bundle that stays put: not on
/// the mounted disk image and not a translocated copy, both of which vanish.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn macos_target(executable: PathBuf) -> Result<PathBuf, UnavailableReason> {
    let is_translocated = executable
        .components()
        .any(|component| component.as_os_str() == "AppTranslocation");
    if !executable.is_absolute()
        || macos_bundle_app_dir(&executable).is_none()
        || executable.starts_with("/Volumes")
        || is_translocated
    {
        return Err(UnavailableReason::MacosTemporaryLocation);
    }
    Ok(executable)
}

#[cfg(target_os = "linux")]
fn installed_target() -> Result<PathBuf, UnavailableReason> {
    // Inside Flatpak the bundle path does not exist on the host.
    if Path::new("/.flatpak-info").exists() {
        return Err(UnavailableReason::Flatpak);
    }
    crate::self_launch::executable().map_err(|_| UnavailableReason::LocateApp)
}

#[cfg(windows)]
fn installed_target() -> Result<PathBuf, UnavailableReason> {
    Err(UnavailableReason::Windows)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn installed_target() -> Result<PathBuf, UnavailableReason> {
    Err(UnavailableReason::UnsupportedPlatform)
}

/// Check the launcher without changing anything. When it is installed, ask
/// the login shell whether its folder is on PATH.
pub async fn load_status() -> LauncherStatus {
    let checked = tokio::task::spawn_blocking(|| {
        let plan = match plan() {
            Ok(plan) => plan,
            Err(reason) => return (None, LauncherStatus::unavailable(reason)),
        };
        let status = plan.status(classify(&plan));
        (Some(plan), status)
    })
    .await;
    let (plan, mut status) = match checked {
        Ok(result) => result,
        Err(_) => return LauncherStatus::unavailable(UnavailableReason::CheckFailed),
    };
    let Some(plan) = plan else {
        return status;
    };
    if matches!(
        status.state,
        LauncherState::Installed | LauncherState::InstalledByInstaller
    ) {
        let search_path = maple_agent::agent::login_search_path()
            .await
            .or_else(|| std::env::var("PATH").ok());
        status.on_path = match (search_path, plan.launcher.parent().map(Path::to_path_buf)) {
            (Some(search_path), Some(dir)) => {
                tokio::task::spawn_blocking(move || path_contains(&search_path, &dir))
                    .await
                    .ok()
            }
            _ => None,
        };
    }
    status
}

/// Write the launcher, or point Maple's existing launcher at this app.
pub async fn install() -> Result<(), LauncherError> {
    tokio::task::spawn_blocking(|| {
        let plan = plan().map_err(LauncherError::Unavailable)?;
        install_plan(&plan)
    })
    .await
    .map_err(|_| LauncherError::TaskFailed)?
}

/// Delete Maple's launcher. Any other file is left alone.
pub async fn remove() -> Result<(), LauncherError> {
    tokio::task::spawn_blocking(|| {
        let plan = plan().map_err(LauncherError::Unavailable)?;
        remove_plan(&plan)
    })
    .await
    .map_err(|_| LauncherError::TaskFailed)?
}

fn display(home: &Path, path: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

fn path_contains(search_path: &str, dir: &Path) -> bool {
    let canonical = dir.canonicalize().ok();
    std::env::split_paths(search_path).any(|entry| {
        entry == dir || (canonical.is_some() && entry.canonicalize().ok() == canonical)
    })
}

/// Single quotes keep every byte literal; a quote closes, escapes and reopens.
/// Rejects CR/LF so generated launcher scripts and single-line AppleScript
/// commands stay unambiguous.
#[cfg(unix)]
fn shell_quote(path: &Path) -> Result<String, LauncherError> {
    let text = path.to_str().ok_or(LauncherError::Unavailable(
        UnavailableReason::NonUtf8InstallPath,
    ))?;
    if text.contains(['\n', '\r']) {
        return Err(LauncherError::InvalidPath);
    }
    Ok(quote_text(text))
}

#[cfg(unix)]
fn quote_text(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

#[cfg(unix)]
fn launcher_script(target: &Path) -> Result<String, LauncherError> {
    Ok(format!(
        "#!/bin/sh\n{MARKER}\nexec {} \"$@\"\n",
        shell_quote(target)?
    ))
}

/// Extract the executed path from a `linux-install.py` wrapper's third line
/// (`exec <shlex-quoted-path> "$@"`). Handles plain tokens, Python
/// `shlex.quote()` (`'"'"'`) and standard POSIX `'\''` apostrophe escapes.
#[cfg(unix)]
fn parse_linux_installer_target(line: &str) -> Option<PathBuf> {
    let rest = line.strip_prefix("exec ")?.strip_suffix(" \"$@\"")?;
    if rest.is_empty() {
        return None;
    }
    let mut out = String::new();
    let mut bytes = rest;
    while !bytes.is_empty() {
        if let Some(after) = bytes.strip_prefix('\'') {
            let end = after.find('\'')?;
            out.push_str(&after[..end]);
            bytes = &after[end + 1..];
        } else if let Some(after) = bytes.strip_prefix("\"'\"") {
            out.push('\'');
            bytes = after;
        } else if let Some(after) = bytes.strip_prefix(r"\'") {
            out.push('\'');
            bytes = after;
        } else {
            let next = bytes.chars().next()?;
            if next.is_whitespace() || matches!(next, '"' | '\\') {
                return None;
            }
            out.push(next);
            bytes = &bytes[next.len_utf8()..];
        }
    }
    let path = PathBuf::from(out);
    path.is_absolute().then_some(path)
}

#[cfg(unix)]
fn linux_installer_matches_target(line: &str, expected_target: &Path) -> bool {
    let Some(actual) = parse_linux_installer_target(line) else {
        return false;
    };
    if actual == expected_target {
        return true;
    }
    match (actual.canonicalize(), expected_target.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// The launcher folder (or its nearest existing ancestor when creating it) is
/// not a writable, traversable real directory for this user. Uses
/// `symlink_metadata` so dangling symlinks are not skipped.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn dir_needs_admin(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    let Some((existing, metadata)) = dir.ancestors().find_map(|ancestor| {
        std::fs::symlink_metadata(ancestor)
            .ok()
            .map(|metadata| (ancestor, metadata))
    }) else {
        return true;
    };
    if !metadata.file_type().is_dir() {
        return true;
    }
    let Ok(path) = std::ffi::CString::new(existing.as_os_str().as_bytes()) else {
        return true;
    };
    // SAFETY: `path` is a NUL-terminated string that outlives the call.
    unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) != 0 }
}

/// Only macOS's system folder takes an administrator prompt.
#[cfg(target_os = "macos")]
fn needs_admin(dir: &Path) -> bool {
    dir_needs_admin(dir)
}

#[cfg(all(unix, not(target_os = "macos")))]
fn needs_admin(_dir: &Path) -> bool {
    false
}

/// Directories along `dir` that must be real, non-symlink directories owned by
/// `expected_uid` with no group/world write bits before root touches `dir`.
/// `stop_at` lets tests scope the hierarchy check to a temporary root.
#[cfg(unix)]
fn checked_dir_chain(dir: &Path, stop_at: &Path) -> Vec<PathBuf> {
    let mut chain = Vec::new();
    for ancestor in dir.ancestors() {
        if ancestor == stop_at || ancestor.as_os_str().is_empty() {
            break;
        }
        chain.push(ancestor.to_path_buf());
    }
    chain.reverse();
    chain
}

/// Pre-flight check matching the privileged shell guard: every existing
/// directory in `chain` must be a non-symlink directory owned by `expected_uid`,
/// never world-writable (`mode & 0o002 == 0`), and group-writable only when its
/// group is `expected_gid` (e.g. `root:wheel` mode `0775` on macOS).
#[cfg(unix)]
fn verify_privileged_dirs(
    dir: &Path,
    stop_at: &Path,
    expected_uid: u32,
    expected_gid: u32,
) -> Result<(), LauncherError> {
    use std::os::unix::fs::MetadataExt as _;

    for candidate in checked_dir_chain(dir, stop_at) {
        let metadata = match std::fs::symlink_metadata(&candidate) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                return Err(LauncherError::UnsafeDirectory {
                    dir: candidate.display().to_string(),
                });
            }
        };
        let mode = metadata.mode();
        let unsafe_group_writable = is_group_writable(mode) && metadata.gid() != expected_gid;
        if !metadata.file_type().is_dir()
            || metadata.uid() != expected_uid
            || is_world_writable(mode)
            || unsafe_group_writable
        {
            return Err(LauncherError::UnsafeDirectory {
                dir: candidate.display().to_string(),
            });
        }
    }
    Ok(())
}

/// POSIX `sh` guard enforcing inside the privileged boundary that every
/// existing path in `chain` is a non-symlink directory owned by `expected_uid`,
/// not world-writable, and group-writable only when its group is `expected_gid`.
#[cfg(unix)]
fn privileged_dir_guard(
    dir: &Path,
    stop_at: &Path,
    expected_uid: u32,
    expected_gid: u32,
) -> Result<String, LauncherError> {
    let chain = checked_dir_chain(dir, stop_at);
    if chain.is_empty() {
        return Err(LauncherError::InvalidPath);
    }
    let quoted: Vec<String> = chain
        .iter()
        .map(|path| shell_quote(path))
        .collect::<Result<_, _>>()?;
    #[cfg(target_os = "macos")]
    let stat_cmd = "/usr/bin/stat -f '%u %g %Lp'";
    #[cfg(not(target_os = "macos"))]
    let stat_cmd = "stat -c '%u %g %a'";
    Ok(format!(
        "for d in {dirs}; do \
         if [ -e \"$d\" ] || [ -L \"$d\" ]; then \
         [ ! -L \"$d\" ] && [ -d \"$d\" ] || exit 1; \
         set -- $({stat_cmd} \"$d\"); \
         [ \"$1\" = '{expected_uid}' ] || exit 1; \
         case \"$3\" in *[2367]) exit 1 ;; esac; \
         case \"$3\" in *[2367]?) [ \"$2\" = '{expected_gid}' ] || exit 1 ;; esac; \
         fi; \
         done",
        dirs = quoted.join(" "),
    ))
}

/// POSIX `sh` condition verifying that `target` is still a regular, non-symlink
/// file whose first two lines are Maple's launcher header and marker.
#[cfg(unix)]
fn privileged_marker_guard(target: &str) -> String {
    format!(
        "[ ! -L {target} ] && [ -f {target} ] && \
         {{ IFS= read -r l1 && IFS= read -r l2; }} < {target} && \
         [ \"$l1\" = '#!/bin/sh' ] && [ \"$l2\" = {marker} ]",
        marker = quote_text(MARKER),
    )
}

/// One `sh` command line that writes the launcher through a `mktemp` staged
/// file after verifying the destination directory hierarchy is owned by root
/// (`0:0`) with safe root-only write permissions.
#[cfg(unix)]
fn privileged_write_script(
    launcher: &Path,
    script: &str,
    mode: WriteMode,
) -> Result<String, LauncherError> {
    privileged_write_script_scoped(launcher, script, mode, Path::new("/"), ROOT_UID, WHEEL_GID)
}

#[cfg(unix)]
fn privileged_write_script_scoped(
    launcher: &Path,
    script: &str,
    mode: WriteMode,
    stop_at: &Path,
    expected_uid: u32,
    expected_gid: u32,
) -> Result<String, LauncherError> {
    let dir = launcher.parent().ok_or(LauncherError::InvalidPath)?;
    let name = launcher
        .file_name()
        .ok_or(LauncherError::InvalidPath)?
        .to_string_lossy();
    let dir_guard = privileged_dir_guard(dir, stop_at, expected_uid, expected_gid)?;
    let template = shell_quote(&dir.join(format!(".{name}.maple.XXXXXX")))?;
    let target = shell_quote(launcher)?;
    let dir_quoted = shell_quote(dir)?;
    let lines: Vec<String> = script.lines().map(quote_text).collect();
    #[cfg(target_os = "macos")]
    let mktemp_cmd = "/usr/bin/mktemp";
    #[cfg(not(target_os = "macos"))]
    let mktemp_cmd = "mktemp";
    let guard = match mode {
        WriteMode::Create => format!(
            "/bin/mkdir -p -m 0755 {dir_quoted} && [ ! -L {dir_quoted} ] && [ -d {dir_quoted} ] \
             && [ ! -e {target} ] && [ ! -L {target} ]"
        ),
        WriteMode::Replace => privileged_marker_guard(&target),
    };
    let publish = match mode {
        WriteMode::Create => {
            format!("[ ! -d {target} ] && /bin/ln \"$tmp\" {target} && /bin/rm -f \"$tmp\"")
        }
        WriteMode::Replace => format!("[ ! -d {target} ] && /bin/mv -f \"$tmp\" {target}"),
    };
    Ok(format!(
        "umask 022 && {dir_guard} && {guard} && tmp=$({mktemp_cmd} {template}) && \
         ( /usr/bin/printf '%s\\n' {lines} > \"$tmp\" && /bin/chmod 0755 \"$tmp\" && \
         {publish} || {{ /bin/rm -f \"$tmp\"; exit 1; }} )",
        lines = lines.join(" "),
    ))
}

/// One `sh` command line that verifies the directory hierarchy and Maple's
/// ownership marker under root before deleting `launcher`.
#[cfg(unix)]
fn privileged_remove_script(launcher: &Path) -> Result<String, LauncherError> {
    privileged_remove_script_scoped(launcher, Path::new("/"), ROOT_UID, WHEEL_GID)
}

#[cfg(unix)]
fn privileged_remove_script_scoped(
    launcher: &Path,
    stop_at: &Path,
    expected_uid: u32,
    expected_gid: u32,
) -> Result<String, LauncherError> {
    let dir = launcher.parent().ok_or(LauncherError::InvalidPath)?;
    let dir_guard = privileged_dir_guard(dir, stop_at, expected_uid, expected_gid)?;
    let target = shell_quote(launcher)?;
    let guard = privileged_marker_guard(&target);
    Ok(format!("{dir_guard} && {guard} && /bin/rm -f {target}"))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn run_as_admin(_command: &str) -> Result<(), LauncherError> {
    Err(LauncherError::AdminUnavailable)
}

/// Run `command` as root after macOS's own administrator prompt.
#[cfg(target_os = "macos")]
fn run_as_admin(command: &str) -> Result<(), LauncherError> {
    let output = std::process::Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(format!(
            "do shell script \"{}\" with administrator privileges",
            applescript_escape(command)
        ))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .map_err(|_| LauncherError::AdminPromptFailed)?;
    if output.status.success() {
        return Ok(());
    }
    // -128 is AppleScript's "User canceled."
    if String::from_utf8_lossy(&output.stderr).contains("(-128)") {
        Err(LauncherError::Cancelled)
    } else {
        Err(LauncherError::AdminChangeFailed)
    }
}

#[cfg(any(target_os = "macos", all(test, unix)))]
fn applescript_escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(unix)]
fn classify(plan: &Plan) -> LauncherState {
    match launcher_script(&plan.target) {
        Ok(expected) => match classify_file(&plan.launcher, &expected, &plan.target) {
            Ok(state) => state,
            Err(_) => LauncherState::Unavailable(UnavailableReason::CheckFailed),
        },
        Err(LauncherError::Unavailable(reason)) => LauncherState::Unavailable(reason),
        Err(_) => LauncherState::Unavailable(UnavailableReason::CheckFailed),
    }
}

#[cfg(not(unix))]
fn classify(_plan: &Plan) -> LauncherState {
    LauncherState::Unavailable(UnavailableReason::UnsupportedPlatform)
}

#[cfg(unix)]
fn classify_file(
    launcher: &Path,
    expected: &str,
    expected_target: &Path,
) -> std::io::Result<LauncherState> {
    use std::os::unix::fs::PermissionsExt as _;

    let metadata = match std::fs::symlink_metadata(launcher) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LauncherState::Missing);
        }
        Err(error) => return Err(error),
    };
    // A symlink or folder is someone else's, whatever it points at.
    if !metadata.file_type().is_file() || metadata.len() > MAX_LAUNCHER_BYTES {
        return Ok(LauncherState::Foreign);
    }
    let Ok(contents) = String::from_utf8(std::fs::read(launcher)?) else {
        return Ok(LauncherState::Foreign);
    };
    let executable = metadata.permissions().mode() & ANY_EXEC != 0;
    if contents == expected {
        return Ok(if executable {
            LauncherState::Installed
        } else {
            LauncherState::Stale
        });
    }
    let mut lines = contents.lines();
    let (first, second, third) = (lines.next(), lines.next(), lines.next());
    Ok(match (first, second) {
        (Some("#!/bin/sh"), Some(MARKER)) => LauncherState::Stale,
        (Some("#!/bin/sh"), Some(LINUX_INSTALLER_MARKER)) => {
            if executable
                && third.is_some_and(|line| linux_installer_matches_target(line, expected_target))
            {
                LauncherState::InstalledByInstaller
            } else {
                LauncherState::Foreign
            }
        }
        _ => LauncherState::Foreign,
    })
}

#[cfg(unix)]
fn install_plan(plan: &Plan) -> Result<(), LauncherError> {
    let script = launcher_script(&plan.target)?;
    let dir = plan.launcher.parent().ok_or(LauncherError::InvalidPath)?;
    let shown = display(&plan.home, &plan.launcher);
    let failed = |error: std::io::Error| LauncherError::WriteFailed {
        path: shown.clone(),
        detail: error.to_string(),
    };
    let state = classify_file(&plan.launcher, &script, &plan.target).map_err(failed)?;
    if plan.allow_admin
        && matches!(state, LauncherState::Missing | LauncherState::Stale)
        && needs_admin(dir)
    {
        verify_privileged_dirs(dir, Path::new("/"), ROOT_UID, WHEEL_GID)?;
        let mode = if state == LauncherState::Missing {
            WriteMode::Create
        } else {
            WriteMode::Replace
        };
        return run_as_admin(&privileged_write_script(&plan.launcher, &script, mode)?);
    }
    match state {
        LauncherState::Installed | LauncherState::InstalledByInstaller => Ok(()),
        LauncherState::Missing => std::fs::create_dir_all(dir)
            .and_then(|()| write_new(&plan.launcher, &script))
            .map_err(failed),
        LauncherState::Stale => replace_own(&plan.launcher, &script).map_err(failed),
        LauncherState::Foreign | LauncherState::Unavailable(_) => {
            Err(LauncherError::Foreign { path: shown })
        }
    }
}

#[cfg(not(unix))]
fn install_plan(_plan: &Plan) -> Result<(), LauncherError> {
    Err(LauncherError::Unavailable(
        UnavailableReason::UnsupportedPlatform,
    ))
}

#[cfg(unix)]
fn remove_plan(plan: &Plan) -> Result<(), LauncherError> {
    let script = launcher_script(&plan.target)?;
    let shown = display(&plan.home, &plan.launcher);
    let failed = |error: std::io::Error| LauncherError::RemoveFailed {
        path: shown.clone(),
        detail: error.to_string(),
    };
    match classify_file(&plan.launcher, &script, &plan.target).map_err(failed)? {
        LauncherState::Missing => Ok(()),
        LauncherState::Installed | LauncherState::Stale => {
            if plan.allow_admin
                && let Some(dir) = plan.launcher.parent().filter(|dir| needs_admin(dir))
            {
                verify_privileged_dirs(dir, Path::new("/"), ROOT_UID, WHEEL_GID)?;
                run_as_admin(&privileged_remove_script(&plan.launcher)?)
            } else {
                std::fs::remove_file(&plan.launcher).map_err(failed)
            }
        }
        _ => Err(LauncherError::Foreign { path: shown }),
    }
}

#[cfg(not(unix))]
fn remove_plan(_plan: &Plan) -> Result<(), LauncherError> {
    Err(LauncherError::Unavailable(
        UnavailableReason::UnsupportedPlatform,
    ))
}

/// Create the launcher, failing if anything appeared at the path meanwhile.
#[cfg(unix)]
fn write_new(path: &Path, script: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(LAUNCHER_MODE)
        .open(path)?;
    let written = file
        .write_all(script.as_bytes())
        .and_then(|()| file.set_permissions(std::fs::Permissions::from_mode(LAUNCHER_MODE)))
        .and_then(|()| file.sync_all());
    if written.is_err() {
        let _ = std::fs::remove_file(path);
    }
    written
}

/// Replace Maple's own launcher atomically so the command never disappears.
#[cfg(unix)]
fn replace_own(path: &Path, script: &str) -> std::io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("launcher has no file name"))?;
    let staged = path.with_file_name(format!(
        ".{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    write_new(&staged, script)?;
    let renamed = std::fs::rename(&staged, path);
    if renamed.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    renamed
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn plan_in(home: &Path, target: &str) -> Plan {
        Plan {
            home: home.to_path_buf(),
            launcher: home.join(".local/bin/maple-agent"),
            target: PathBuf::from(target),
            command: "maple-agent",
            allow_admin: false,
        }
    }

    const TARGET: &str = "/Applications/Maple Work.app/Contents/MacOS/maple-agent";

    fn current_uid() -> u32 {
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        unsafe { libc::geteuid() }
    }

    #[test]
    fn install_writes_an_executable_marked_launcher() {
        let home = tempfile::tempdir().unwrap();
        let plan = plan_in(home.path(), TARGET);
        assert_eq!(classify(&plan), LauncherState::Missing);

        install_plan(&plan).unwrap();

        let script = std::fs::read_to_string(&plan.launcher).unwrap();
        assert_eq!(
            script,
            "#!/bin/sh\n# maple-agent-cli-launcher-v1\n\
             exec '/Applications/Maple Work.app/Contents/MacOS/maple-agent' \"$@\"\n"
        );
        let mode = std::fs::metadata(&plan.launcher)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
        assert_eq!(classify(&plan), LauncherState::Installed);
        // Installing again is a no-op.
        install_plan(&plan).unwrap();
    }

    #[test]
    fn non_executable_maple_launcher_is_stale_and_repaired_by_install() {
        let home = tempfile::tempdir().unwrap();
        let plan = plan_in(home.path(), TARGET);
        install_plan(&plan).unwrap();
        std::fs::set_permissions(&plan.launcher, std::fs::Permissions::from_mode(0o644)).unwrap();

        assert_eq!(classify(&plan), LauncherState::Stale);
        install_plan(&plan).unwrap();
        assert_eq!(classify(&plan), LauncherState::Installed);
        let mode = std::fs::metadata(&plan.launcher)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
    }

    #[test]
    fn the_launcher_passes_arguments_and_stdio_through() {
        let home = tempfile::tempdir().unwrap();
        let target = home.path().join("it's the app");
        std::fs::write(&target, "#!/bin/sh\nprintf '%s|' \"$@\"\ncat\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        let plan = plan_in(home.path(), target.to_str().unwrap());
        install_plan(&plan).unwrap();

        // Another test thread forking while these files were open for
        // writing can briefly make them busy to exec.
        let mut attempts = 0;
        let mut child = loop {
            match std::process::Command::new(&plan.launcher)
                .args(["acp", "two words"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
            {
                Err(error) if error.raw_os_error() == Some(libc::ETXTBSY) && attempts < 50 => {
                    attempts += 1;
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                spawned => break spawned.unwrap(),
            }
        };
        use std::io::Write as _;
        child.stdin.take().unwrap().write_all(b"frame").unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"acp|two words|frame");
    }

    #[test]
    fn a_launcher_for_another_copy_is_updated_in_place() {
        let home = tempfile::tempdir().unwrap();
        install_plan(&plan_in(home.path(), "/Volumes/Old/Maple Work.app/x")).unwrap();
        let plan = plan_in(home.path(), TARGET);
        assert_eq!(classify(&plan), LauncherState::Stale);

        install_plan(&plan).unwrap();

        assert_eq!(classify(&plan), LauncherState::Installed);
        let leftovers: Vec<_> = std::fs::read_dir(plan.launcher.parent().unwrap())
            .unwrap()
            .collect();
        assert_eq!(leftovers.len(), 1, "no staged file is left behind");
    }

    #[test]
    fn files_maple_did_not_write_are_never_replaced_or_removed() {
        let home = tempfile::tempdir().unwrap();
        let plan = plan_in(home.path(), TARGET);
        std::fs::create_dir_all(plan.launcher.parent().unwrap()).unwrap();
        std::fs::write(&plan.launcher, "#!/bin/sh\nexec something-else\n").unwrap();

        assert_eq!(classify(&plan), LauncherState::Foreign);
        assert!(matches!(
            install_plan(&plan),
            Err(LauncherError::Foreign { .. })
        ));
        assert!(matches!(
            remove_plan(&plan),
            Err(LauncherError::Foreign { .. })
        ));
        assert_eq!(
            std::fs::read_to_string(&plan.launcher).unwrap(),
            "#!/bin/sh\nexec something-else\n"
        );
    }

    #[test]
    fn a_symlink_is_foreign_even_when_it_points_at_a_launcher() {
        let home = tempfile::tempdir().unwrap();
        let plan = plan_in(home.path(), TARGET);
        let real = home.path().join("real");
        std::fs::write(&real, launcher_script(&plan.target).unwrap()).unwrap();
        std::fs::create_dir_all(plan.launcher.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&real, &plan.launcher).unwrap();

        assert_eq!(classify(&plan), LauncherState::Foreign);
        assert!(matches!(
            install_plan(&plan),
            Err(LauncherError::Foreign { .. })
        ));
    }

    #[test]
    fn the_linux_installer_wrapper_counts_as_installed_only_when_it_runs_this_app() {
        let home = tempfile::tempdir().unwrap();
        let app_run = home.path().join(".local/maple-agent.app/AppRun");
        let plan = plan_in(home.path(), app_run.to_str().unwrap());
        std::fs::create_dir_all(plan.launcher.parent().unwrap()).unwrap();

        // Matches shlex.quote output for a plain path without quotes.
        let wrapper = format!(
            "#!/bin/sh\n# maple-agent-user-install-v1\nexec {} \"$@\"\n",
            app_run.display()
        );
        std::fs::write(&plan.launcher, &wrapper).unwrap();
        std::fs::set_permissions(&plan.launcher, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(classify(&plan), LauncherState::InstalledByInstaller);
        install_plan(&plan).unwrap();
        assert!(matches!(
            remove_plan(&plan),
            Err(LauncherError::Foreign { .. })
        ));
        assert_eq!(std::fs::read_to_string(&plan.launcher).unwrap(), wrapper);

        // Non-executable or pointing at another bundle is treated as Foreign and left untouched.
        std::fs::set_permissions(&plan.launcher, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(classify(&plan), LauncherState::Foreign);

        let other = "#!/bin/sh\n# maple-agent-user-install-v1\nexec '/other/AppRun' \"$@\"\n";
        std::fs::write(&plan.launcher, other).unwrap();
        std::fs::set_permissions(&plan.launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(classify(&plan), LauncherState::Foreign);
        assert!(matches!(
            install_plan(&plan),
            Err(LauncherError::Foreign { .. })
        ));
    }

    #[test]
    fn remove_deletes_only_maples_launcher() {
        let home = tempfile::tempdir().unwrap();
        let plan = plan_in(home.path(), TARGET);
        remove_plan(&plan).unwrap();
        install_plan(&plan).unwrap();

        remove_plan(&plan).unwrap();

        assert_eq!(classify(&plan), LauncherState::Missing);
    }

    #[test]
    fn parse_linux_installer_target_handles_shlex_and_posix_quotes() {
        assert_eq!(
            parse_linux_installer_target("exec /home/me/.local/maple-agent.app/AppRun \"$@\""),
            Some(PathBuf::from("/home/me/.local/maple-agent.app/AppRun"))
        );
        // Python shlex.quote("/home/o'brien/.local/maple-agent.app/AppRun")
        assert_eq!(
            parse_linux_installer_target(
                "exec '/home/o'\"'\"'brien/.local/maple-agent.app/AppRun' \"$@\""
            ),
            Some(PathBuf::from("/home/o'brien/.local/maple-agent.app/AppRun"))
        );
        // Standard POSIX single-quote escape
        assert_eq!(
            parse_linux_installer_target(
                "exec '/home/o'\\''brien/.local/maple-agent.app/AppRun' \"$@\""
            ),
            Some(PathBuf::from("/home/o'brien/.local/maple-agent.app/AppRun"))
        );
        assert_eq!(
            parse_linux_installer_target("exec relative/AppRun \"$@\""),
            None
        );
    }

    #[test]
    fn system_vs_per_user_destination_isolates_user_controlled_targets() {
        let home = Path::new("/Users/alice");
        let system_app = Path::new("/Applications/Maple Work.app/Contents/MacOS/maple-agent");
        let user_app =
            Path::new("/Users/alice/Applications/Maple Work.app/Contents/MacOS/maple-agent");
        let nested_fake =
            Path::new("/Applications/Fake.app/Contents/MacOS/Nested.app/Other/Dir/maple-agent");

        assert!(is_system_macos_app(system_app));
        assert!(!is_system_macos_app(user_app));
        assert!(!is_system_macos_app(nested_fake));

        let (sys_dir, sys_admin) = launcher_destination(home, DestinationScope::System);
        if cfg!(target_os = "macos") {
            assert_eq!(sys_dir, Path::new("/usr/local/bin"));
            assert!(sys_admin);
        } else {
            assert_eq!(sys_dir, home.join(".local/bin"));
            assert!(!sys_admin);
        }

        // ~/Applications, unshareable bundles, unusable /usr/local/bin, and unpackaged
        // overrides fall back to per-user ~/.local/bin and never escalate.
        let (user_dir, user_admin) = launcher_destination(home, DestinationScope::PerUser);
        assert_eq!(user_dir, home.join(".local/bin"));
        assert!(!user_admin);
    }

    #[test]
    fn macos_system_target_shareable_checks_bundle_and_executable_permissions() {
        let root = tempfile::tempdir().unwrap();
        let apps = root.path().join("Applications");
        let subdir = apps.join("Custom");
        let app = subdir.join("Maple Work.app");
        let contents = app.join("Contents");
        let macos = contents.join("MacOS");
        let bin = macos.join("maple-agent");
        std::fs::create_dir_all(&macos).unwrap();
        std::fs::write(&bin, "#!/bin/sh\n").unwrap();
        for path in [&apps, &subdir, &app, &contents, &macos, &bin] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert!(macos_system_target_shareable_under(&bin, &apps));

        // Private (0700) bundle is not shareable across accounts.
        std::fs::set_permissions(&app, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!macos_system_target_shareable_under(&bin, &apps));
        std::fs::set_permissions(&app, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Group-writable (0775) intermediate directory, bundle, or binary is rejected (when non-root).
        if current_uid() != 0 {
            for path in [&subdir, &app, &bin] {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o775)).unwrap();
                assert!(
                    !macos_system_target_shareable_under(&bin, &apps),
                    "group-writable {} must be rejected",
                    path.display()
                );
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }

        // World-writable (0777) executable is rejected.
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(!macos_system_target_shareable_under(&bin, &apps));
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn relative_target_override_is_rejected() {
        assert_eq!(
            parse_target_override(None),
            Err(UnavailableReason::Unpackaged)
        );
        assert_eq!(
            parse_target_override(Some("target/debug/maple-agent".to_string())),
            Err(UnavailableReason::LocateApp)
        );
        assert_eq!(
            parse_target_override(Some("/opt/maple/maple-agent".to_string())),
            Ok(PathBuf::from("/opt/maple/maple-agent"))
        );
    }

    #[test]
    fn shell_quote_rejects_line_breaks() {
        assert_eq!(
            shell_quote(Path::new("/Applications/Bad\nPath/maple-agent")),
            Err(LauncherError::InvalidPath)
        );
        assert_eq!(
            shell_quote(Path::new("/Applications/Bad\rPath/maple-agent")),
            Err(LauncherError::InvalidPath)
        );
        assert_eq!(
            shell_quote(Path::new("/Applications/Maple's Work.app")),
            Ok(r"'/Applications/Maple'\''s Work.app'".to_string())
        );
    }

    #[test]
    fn macos_accepts_only_a_bundle_that_stays_put() {
        assert!(macos_target(PathBuf::from(TARGET)).is_ok());
        assert!(
            macos_target(PathBuf::from(
                "/Users/a/Applications/Maple Work.app/Contents/MacOS/maple-agent"
            ))
            .is_ok()
        );
        for rejected in [
            "Applications/Maple Work.app/Contents/MacOS/maple-agent",
            "/Volumes/Maple Work/Maple Work.app/Contents/MacOS/maple-agent",
            "/private/var/folders/x/T/AppTranslocation/1/d/Maple Work.app/Contents/MacOS/maple-agent",
            "/Users/a/src/target/debug/maple-agent",
            "/Applications/Fake.app/Contents/MacOS/Nested.app/Other/Dir/maple-agent",
        ] {
            assert_eq!(
                macos_target(PathBuf::from(rejected)),
                Err(UnavailableReason::MacosTemporaryLocation),
                "{rejected}"
            );
        }
    }

    fn run_sh(command: &str) -> bool {
        std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(command)
            .status()
            .unwrap()
            .success()
    }

    struct PrivilegedFixture {
        root: tempfile::TempDir,
        uid: u32,
        gid: u32,
        launcher: PathBuf,
        old_script: String,
        new_script: String,
    }

    impl PrivilegedFixture {
        fn new() -> Self {
            use std::os::unix::fs::MetadataExt as _;

            let root = tempfile::tempdir().unwrap();
            let uid = current_uid();
            let gid = std::fs::metadata(root.path()).unwrap().gid();
            let launcher = root.path().join("usr local/bin/maple-agent");
            let old_target = Path::new("/Applications/Maple Agent.app/Contents/MacOS/maple-agent");
            let new_target = Path::new("/Applications/Maple's Work.app/Contents/MacOS/maple-agent");
            Self {
                root,
                uid,
                gid,
                launcher,
                old_script: launcher_script(old_target).unwrap(),
                new_script: launcher_script(new_target).unwrap(),
            }
        }

        fn write_cmd(&self, script: &str, mode: WriteMode) -> String {
            privileged_write_script_scoped(
                &self.launcher,
                script,
                mode,
                self.root.path(),
                self.uid,
                self.gid,
            )
            .unwrap()
        }

        fn remove_cmd(&self) -> String {
            privileged_remove_script_scoped(&self.launcher, self.root.path(), self.uid, self.gid)
                .unwrap()
        }
    }

    #[test]
    fn privileged_command_creates_updates_and_removes_maples_launcher() {
        let fixture = PrivilegedFixture::new();

        let create = fixture.write_cmd(&fixture.old_script, WriteMode::Create);
        assert!(
            !create.contains('\n'),
            "AppleScript gets one line: {create}"
        );
        if cfg!(target_os = "macos") {
            assert!(create.contains("/usr/bin/mktemp"), "{create}");
        }
        assert!(run_sh(&create));
        assert_eq!(
            std::fs::read_to_string(&fixture.launcher).unwrap(),
            fixture.old_script
        );
        let mode = std::fs::metadata(&fixture.launcher)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);

        let update = fixture.write_cmd(&fixture.new_script, WriteMode::Replace);
        assert!(!update.contains('\n'));
        assert!(run_sh(&update));
        assert_eq!(
            std::fs::read_to_string(&fixture.launcher).unwrap(),
            fixture.new_script
        );
        assert_eq!(
            std::fs::read_dir(fixture.launcher.parent().unwrap())
                .unwrap()
                .count(),
            1
        );

        let remove = fixture.remove_cmd();
        assert!(!remove.contains('\n'));
        assert!(run_sh(&remove));
        assert!(!fixture.launcher.exists());
    }

    #[test]
    fn privileged_commands_refuse_foreign_file() {
        let fixture = PrivilegedFixture::new();
        std::fs::create_dir_all(fixture.launcher.parent().unwrap()).unwrap();
        std::fs::write(&fixture.launcher, "someone else's").unwrap();

        let create = fixture.write_cmd(&fixture.old_script, WriteMode::Create);
        let update = fixture.write_cmd(&fixture.new_script, WriteMode::Replace);
        let remove = fixture.remove_cmd();

        assert!(!run_sh(&create));
        assert!(!run_sh(&update));
        assert!(!run_sh(&remove));
        assert_eq!(
            std::fs::read_to_string(&fixture.launcher).unwrap(),
            "someone else's"
        );
    }

    #[test]
    fn privileged_commands_refuse_directory_target() {
        let fixture = PrivilegedFixture::new();
        std::fs::create_dir_all(&fixture.launcher).unwrap();

        let create = fixture.write_cmd(&fixture.old_script, WriteMode::Create);
        let update = fixture.write_cmd(&fixture.new_script, WriteMode::Replace);
        let remove = fixture.remove_cmd();

        assert!(!run_sh(&create));
        assert!(!run_sh(&update));
        assert!(!run_sh(&remove));
        assert!(fixture.launcher.is_dir());
    }

    #[test]
    fn privileged_commands_refuse_symlink_to_marked_launcher() {
        let fixture = PrivilegedFixture::new();
        std::fs::create_dir_all(fixture.launcher.parent().unwrap()).unwrap();
        let decoy = fixture.root.path().join("decoy");
        std::fs::write(&decoy, &fixture.old_script).unwrap();
        std::os::unix::fs::symlink(&decoy, &fixture.launcher).unwrap();

        let create = fixture.write_cmd(&fixture.old_script, WriteMode::Create);
        let update = fixture.write_cmd(&fixture.new_script, WriteMode::Replace);
        let remove = fixture.remove_cmd();

        assert!(!run_sh(&create));
        assert!(!run_sh(&update));
        assert!(!run_sh(&remove));
        assert!(
            std::fs::symlink_metadata(&fixture.launcher)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    struct GuardFixture {
        root: tempfile::TempDir,
        owned_dir: PathBuf,
        uid: u32,
        gid: u32,
        script: String,
    }

    impl GuardFixture {
        fn new() -> Self {
            use std::os::unix::fs::MetadataExt as _;

            let root = tempfile::tempdir().unwrap();
            let owned_dir = root.path().join("local/bin");
            std::fs::create_dir_all(&owned_dir).unwrap();
            let uid = current_uid();
            let gid = std::fs::metadata(&owned_dir).unwrap().gid();
            let script = launcher_script(Path::new(TARGET)).unwrap();
            Self {
                root,
                owned_dir,
                uid,
                gid,
                script,
            }
        }
    }

    #[test]
    fn privileged_guard_accepts_expected_owner_and_group_0775() {
        let fixture = GuardFixture::new();
        // macOS standard `/usr/local/bin` is `root:wheel` mode `0775`.
        std::fs::set_permissions(&fixture.owned_dir, std::fs::Permissions::from_mode(0o775))
            .unwrap();
        assert!(
            verify_privileged_dirs(
                &fixture.owned_dir,
                fixture.root.path(),
                fixture.uid,
                fixture.gid
            )
            .is_ok()
        );
        let cmd = privileged_write_script_scoped(
            &fixture.owned_dir.join("maple-agent"),
            &fixture.script,
            WriteMode::Create,
            fixture.root.path(),
            fixture.uid,
            fixture.gid,
        )
        .unwrap();
        assert!(run_sh(&cmd));
        assert!(fixture.owned_dir.join("maple-agent").exists());
    }

    #[test]
    fn privileged_guard_rejects_group_writable_dir_with_wrong_group() {
        let fixture = GuardFixture::new();
        let wrong_gid = if fixture.gid == 0 { 1 } else { 0 };
        std::fs::set_permissions(&fixture.owned_dir, std::fs::Permissions::from_mode(0o775))
            .unwrap();
        assert!(matches!(
            verify_privileged_dirs(
                &fixture.owned_dir,
                fixture.root.path(),
                fixture.uid,
                wrong_gid,
            ),
            Err(LauncherError::UnsafeDirectory { .. })
        ));
        let cmd = privileged_write_script_scoped(
            &fixture.owned_dir.join("maple-agent"),
            &fixture.script,
            WriteMode::Create,
            fixture.root.path(),
            fixture.uid,
            wrong_gid,
        )
        .unwrap();
        assert!(!run_sh(&cmd));
        assert!(!fixture.owned_dir.join("maple-agent").exists());
    }

    #[test]
    fn privileged_guard_rejects_world_writable_dir() {
        let fixture = GuardFixture::new();
        std::fs::set_permissions(&fixture.owned_dir, std::fs::Permissions::from_mode(0o777))
            .unwrap();
        assert!(matches!(
            verify_privileged_dirs(
                &fixture.owned_dir,
                fixture.root.path(),
                fixture.uid,
                fixture.gid
            ),
            Err(LauncherError::UnsafeDirectory { .. })
        ));
        let cmd = privileged_write_script_scoped(
            &fixture.owned_dir.join("maple-agent"),
            &fixture.script,
            WriteMode::Create,
            fixture.root.path(),
            fixture.uid,
            fixture.gid,
        )
        .unwrap();
        assert!(!run_sh(&cmd));
        assert!(!fixture.owned_dir.join("maple-agent").exists());
    }

    #[test]
    fn privileged_guard_rejects_wrong_owner_uid() {
        let fixture = GuardFixture::new();
        let wrong_uid = if fixture.uid == 0 { 1 } else { 0 };
        std::fs::set_permissions(&fixture.owned_dir, std::fs::Permissions::from_mode(0o755))
            .unwrap();
        assert!(matches!(
            verify_privileged_dirs(
                &fixture.owned_dir,
                fixture.root.path(),
                wrong_uid,
                fixture.gid,
            ),
            Err(LauncherError::UnsafeDirectory { .. })
        ));
        let cmd = privileged_write_script_scoped(
            &fixture.owned_dir.join("maple-agent"),
            &fixture.script,
            WriteMode::Create,
            fixture.root.path(),
            wrong_uid,
            fixture.gid,
        )
        .unwrap();
        assert!(!run_sh(&cmd));
        assert!(!fixture.owned_dir.join("maple-agent").exists());
    }

    #[test]
    fn privileged_guard_rejects_symlinked_ancestor_dir() {
        let fixture = GuardFixture::new();
        let real_target_dir = fixture.root.path().join("real-bin");
        std::fs::create_dir(&real_target_dir).unwrap();
        std::fs::set_permissions(&real_target_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let link_bin = fixture.root.path().join("link-bin");
        std::os::unix::fs::symlink(&real_target_dir, &link_bin).unwrap();
        assert!(matches!(
            verify_privileged_dirs(&link_bin, fixture.root.path(), fixture.uid, fixture.gid),
            Err(LauncherError::UnsafeDirectory { .. })
        ));
        let cmd = privileged_write_script_scoped(
            &link_bin.join("maple-agent"),
            &fixture.script,
            WriteMode::Create,
            fixture.root.path(),
            fixture.uid,
            fixture.gid,
        )
        .unwrap();
        assert!(!run_sh(&cmd));
        assert!(!real_target_dir.join("maple-agent").exists());
    }

    #[test]
    fn applescript_strings_keep_quotes_and_backslashes() {
        assert_eq!(
            applescript_escape(r#"printf '%s\n' 'a "b"' '\''"#),
            r#"printf '%s\\n' 'a \"b\"' '\\''"#
        );
    }

    #[test]
    fn path_lookup_matches_the_launcher_folder() {
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let joined = std::env::join_paths([Path::new("/usr/bin"), &bin])
            .unwrap()
            .into_string()
            .unwrap();
        assert!(path_contains(&joined, &bin));
        assert!(!path_contains("/usr/bin:/bin", &bin));
        assert_eq!(display(home.path(), &bin), "~/.local/bin");
    }

    #[test]
    fn dir_needs_admin_checks_nearest_existing_ancestor_and_rejects_symlinks() {
        let home = tempfile::tempdir().unwrap();
        let nested = home.path().join(".local/bin");
        assert!(
            !dir_needs_admin(&nested),
            "missing dir inside a writable parent must not ask for admin rights"
        );
        let dangling = home.path().join("dangling-bin");
        std::os::unix::fs::symlink(home.path().join("missing-target"), &dangling).unwrap();
        assert!(
            dir_needs_admin(&dangling),
            "dangling symlink must not be skipped to its writable parent"
        );
        if current_uid() != 0 {
            let locked = home.path().join("locked");
            std::fs::create_dir(&locked).unwrap();
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
            assert!(dir_needs_admin(&locked));
            assert!(dir_needs_admin(&locked.join("child")));
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn macos_system_dir_usable_rejects_symlink_and_world_writable_dirs() {
        let fixture = GuardFixture::new();
        std::fs::set_permissions(&fixture.owned_dir, std::fs::Permissions::from_mode(0o755))
            .unwrap();
        assert!(macos_system_dir_usable_under(
            &fixture.owned_dir,
            fixture.root.path(),
            fixture.uid,
            fixture.gid,
        ));

        // World-writable directory is rejected even when directly writable by the user.
        std::fs::set_permissions(&fixture.owned_dir, std::fs::Permissions::from_mode(0o777))
            .unwrap();
        assert!(!macos_system_dir_usable_under(
            &fixture.owned_dir,
            fixture.root.path(),
            fixture.uid,
            fixture.gid,
        ));
        std::fs::set_permissions(&fixture.owned_dir, std::fs::Permissions::from_mode(0o755))
            .unwrap();

        // Symlinked directory and dangling symlink are both rejected.
        let link_dir = fixture.root.path().join("link-bin");
        std::os::unix::fs::symlink(&fixture.owned_dir, &link_dir).unwrap();
        assert!(!macos_system_dir_usable_under(
            &link_dir,
            fixture.root.path(),
            fixture.uid,
            fixture.gid,
        ));
        let dangling = fixture.root.path().join("dangling-bin");
        std::os::unix::fs::symlink(fixture.root.path().join("missing"), &dangling).unwrap();
        assert!(!macos_system_dir_usable_under(
            &dangling,
            fixture.root.path(),
            fixture.uid,
            fixture.gid,
        ));
    }
}
