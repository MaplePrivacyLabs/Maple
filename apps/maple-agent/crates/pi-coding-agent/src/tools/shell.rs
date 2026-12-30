//! Which shell runs commands, the environment it gets, and stopping what it started.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Environment variable that carries the command when [`CommandTransport::Env`] is used.
pub const SHELL_COMMAND_ENV_VAR: &str = "PI_BASH_COMMAND";

/// Runner passed to `-c` on Windows bash builds so the command arrives whole through
/// [`SHELL_COMMAND_ENV_VAR`] instead of being clipped or split by Cygwin argv parsing.
const WINDOWS_ENV_COMMAND_RUNNER: &str = ": \"${PI_BASH_COMMAND?pi: the command was not passed in PI_BASH_COMMAND}\"; eval -- \"unset PI_BASH_COMMAND; $PI_BASH_COMMAND\"";

/// How the command reaches the shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandTransport {
    /// As the last argument.
    Argv,
    /// On standard input, for shells that cannot take it as an argument.
    Stdin,
    /// In [`SHELL_COMMAND_ENV_VAR`], for Windows bash builds.
    Env,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellConfig {
    pub shell: PathBuf,
    pub args: Vec<String>,
    pub transport: CommandTransport,
}

impl ShellConfig {
    fn bash(shell: PathBuf) -> Self {
        Self::bash_for_platform(shell, cfg!(windows))
    }

    fn bash_for_platform(shell: PathBuf, is_windows: bool) -> Self {
        // The old WSL `bash.exe` in System32 does not take `-c` reliably.
        if is_legacy_wsl_bash(&shell) {
            Self {
                shell,
                args: vec!["-s".to_string()],
                transport: CommandTransport::Stdin,
            }
        } else if is_windows && is_windows_bash_path(&shell) {
            Self {
                shell,
                args: vec!["-c".to_string(), WINDOWS_ENV_COMMAND_RUNNER.to_string()],
                transport: CommandTransport::Env,
            }
        } else {
            Self {
                shell,
                args: vec!["-c".to_string()],
                transport: CommandTransport::Argv,
            }
        }
    }
}

/// On Windows, keeps a resolved [`ShellConfig`] while its executable still exists; on
/// Unix, resolves every time. Failed lookups are never cached.
#[derive(Clone, Debug, Default)]
pub(crate) struct CachedShellConfig {
    cached: Arc<Mutex<Option<ShellConfig>>>,
}

impl CachedShellConfig {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn resolve(
        &self,
        resolver: impl FnOnce() -> Result<ShellConfig, String>,
    ) -> Result<ShellConfig, String> {
        self.resolve_for_platform(cfg!(windows), shell_path_exists, resolver)
    }

    /// Resolve without blocking a Tokio worker thread or holding the cache mutex across
    /// filesystem/subprocess discovery.
    pub(crate) async fn resolve_async(
        &self,
        resolver: impl FnOnce() -> Result<ShellConfig, String> + Send + 'static,
    ) -> Result<ShellConfig, String> {
        let cache = self.clone();
        tokio::task::spawn_blocking(move || cache.resolve(resolver))
            .await
            .map_err(|error| format!("Shell discovery task failed: {error}"))?
    }

    fn resolve_for_platform(
        &self,
        is_windows: bool,
        exists: impl Fn(&Path) -> bool,
        resolver: impl FnOnce() -> Result<ShellConfig, String>,
    ) -> Result<ShellConfig, String> {
        if !is_windows {
            return resolver();
        }
        let cached = self
            .cached
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        if let Some(config) = cached
            && exists(&config.shell)
        {
            return Ok(config);
        }
        let resolved = resolver()?;
        *self
            .cached
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(resolved.clone());
        Ok(resolved)
    }
}

fn normalize_windows_slashes(path: &str) -> String {
    let mut normalized = String::with_capacity(path.len());
    for ch in path.chars() {
        let ch = if ch == '/' { '\\' } else { ch };
        // Repeated separators are one, as Node's `win32.normalize` reads them.
        if !(ch == '\\' && normalized.ends_with('\\')) {
            normalized.push(ch);
        }
    }
    normalized
}

fn is_windows_bash_path(path: &Path) -> bool {
    let normalized = normalize_windows_slashes(&path.to_string_lossy()).to_ascii_lowercase();
    let mut segments: Vec<&str> = normalized.split('\\').filter(|s| !s.is_empty()).collect();
    let Some(name) = segments.pop() else {
        return false;
    };
    (name == "bash.exe" || name == "bash") && !segments.contains(&"windowsapps")
}

fn is_legacy_wsl_bash(path: &Path) -> bool {
    is_legacy_wsl_bash_in(path, system_root().as_deref())
}

/// Whether `path` is the WSL launcher in the Windows folder `system_root`, or, when that
/// is unknown, in the conventional one on any drive.
fn is_legacy_wsl_bash_in(path: &Path, system_root: Option<&str>) -> bool {
    let normalize = |path: &str| normalize_windows_slashes(path).to_ascii_lowercase();
    let normalized = normalize(&path.to_string_lossy());
    if let Some(root) = system_root {
        let root = normalize(root);
        let bytes = root.as_bytes();
        // Only a drive path names the Windows folder.
        if !(bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && &bytes[1..3] == b":\\") {
            return false;
        }
        let root = root.trim_end_matches('\\');
        return ["system32", "sysnative"]
            .iter()
            .any(|dir| normalized == format!("{root}\\{dir}\\bash.exe"));
    }
    let Some((drive, rest)) = normalized.split_once(':') else {
        return false;
    };
    drive.len() == 1
        && drive.chars().all(|c| c.is_ascii_alphabetic())
        && matches!(
            rest,
            "\\windows\\system32\\bash.exe" | "\\windows\\sysnative\\bash.exe"
        )
}

/// The Windows folder, when the environment names one.
fn system_root() -> Option<String> {
    std::env::var("SystemRoot")
        .ok()
        .filter(|root| !root.is_empty())
}

/// Whether `path` is a Microsoft Store alias: a link that runs the app, which cannot be
/// opened through as an ordinary file or link can. Only Windows has them.
fn is_store_alias(path: &Path) -> bool {
    cfg!(windows) && std::fs::metadata(path).is_err() && std::fs::symlink_metadata(path).is_ok()
}

/// Whether a shell exists at `path`, as Pi checks it, Microsoft Store aliases included.
fn shell_path_exists(path: &Path) -> bool {
    path.exists() || is_store_alias(path)
}

/// The first file named `name` on PATH, a Microsoft Store alias included.
pub(crate) fn find_executable_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file() || is_store_alias(candidate))
}

/// Map `git var GIT_SHELL_PATH` output (`<root>\usr\bin\sh.exe`) to `<root>\bin\bash.exe`.
fn git_bash_from_git_shell_path(stdout: &str) -> Option<PathBuf> {
    const SUFFIX: &str = "usr\\bin\\sh.exe";
    let git_shell = normalize_windows_slashes(stdout.trim());
    let lower = git_shell.to_ascii_lowercase();
    if !lower.ends_with(&format!("\\{SUFFIX}")) {
        return None;
    }
    let root = &git_shell[..git_shell.len() - SUFFIX.len()];
    Some(PathBuf::from(format!("{root}bin\\bash.exe")))
}

const GIT_SHELL_PATH_TIMEOUT: Duration = Duration::from_secs(5);
const GIT_SHELL_PATH_MAX_STDOUT_BYTES: usize = 1024 * 1024;

/// Run `command` and capture stdout within a single shared `timeout` and byte cap.
/// Drains stdout concurrently so large output cannot deadlock on the pipe buffer, and
/// bounds stdout collection to the same deadline so a descendant inheriting stdout
/// cannot block discovery indefinitely.
fn run_capture_stdout_with_timeout(
    mut command: std::process::Command,
    timeout: Duration,
    max_bytes: usize,
) -> Option<String> {
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = command.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel::<Result<Vec<u8>, ()>>();
    let reader_spawned = std::thread::Builder::new()
        .name("shell-discovery-stdout".into())
        .spawn(move || {
            use std::io::Read;
            let mut reader = stdout;
            let mut captured = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => {
                        let _ = tx.send(Ok(captured));
                        break;
                    }
                    Ok(read) => {
                        if captured.len().saturating_add(read) > max_bytes {
                            let _ = tx.send(Err(()));
                            break;
                        }
                        captured.extend_from_slice(&chunk[..read]);
                    }
                    Err(_) => {
                        let _ = tx.send(Err(()));
                        break;
                    }
                }
            }
        });
    if reader_spawned.is_err() {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }

    let deadline = Instant::now() + timeout;
    let mut reader_result: Option<Result<Vec<u8>, ()>> = None;
    let status = loop {
        if reader_result.is_none()
            && let Ok(result) = rx.try_recv()
        {
            if result.is_err() {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            reader_result = Some(result);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(Duration::from_millis(10).min(remaining));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    if !status.success() {
        return None;
    }
    let bytes = match reader_result {
        Some(Ok(bytes)) => bytes,
        Some(Err(())) => return None,
        None => match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(())) | Err(_) => return None,
        },
    };
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Find Git Bash of the Git for Windows installation whose `git.exe` is on PATH.
fn find_git_bash_of_git_on_path() -> Option<PathBuf> {
    let git = find_executable_on_path("git.exe")?;
    let mut command = std::process::Command::new(git);
    command.args(["var", "GIT_SHELL_PATH"]);
    let stdout = run_capture_stdout_with_timeout(
        command,
        GIT_SHELL_PATH_TIMEOUT,
        GIT_SHELL_PATH_MAX_STDOUT_BYTES,
    )?;
    let bash = git_bash_from_git_shell_path(&stdout)?;
    shell_path_exists(&bash).then_some(bash)
}

/// The shell for `bash`: `custom_path` when given, else on Windows Git Bash (known
/// locations, then Git for Windows of `git.exe` on PATH), then `bash.exe` on PATH;
/// elsewhere `/bin/bash`, then `bash` on PATH, then `sh`.
pub fn shell_config(custom_path: Option<&Path>) -> Result<ShellConfig, String> {
    if let Some(path) = custom_path {
        if shell_path_exists(path) {
            return Ok(ShellConfig::bash(path.to_path_buf()));
        }
        return Err(format!("Custom shell path not found: {}", path.display()));
    }
    if cfg!(windows) {
        let mut searched = Vec::new();
        for variable in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(dir) = std::env::var_os(variable) {
                searched.push(PathBuf::from(dir).join("Git").join("bin").join("bash.exe"));
            }
        }
        if let Some(found) = searched.iter().find(|path| shell_path_exists(path)) {
            return Ok(ShellConfig::bash(found.clone()));
        }
        if let Some(found) = find_git_bash_of_git_on_path() {
            return Ok(ShellConfig::bash(found));
        }
        if let Some(found) = find_executable_on_path("bash.exe") {
            return Ok(ShellConfig::bash(found));
        }
        let searched = searched
            .iter()
            .map(|path| format!("  {}", path.display()))
            .collect::<Vec<_>>()
            .join("\n");
        return Err(format!(
            "No bash shell found. Options:\n  1. Install Git for Windows: https://git-scm.com/download/win\n  2. Add your bash to PATH (Cygwin, MSYS2, etc.)\n  3. Set shellPath in settings.json\n\nSearched Git Bash in:\n{searched}\n  the Git for Windows installation of git.exe on PATH"
        ));
    }
    let system_bash = Path::new("/bin/bash");
    if shell_path_exists(system_bash) {
        return Ok(ShellConfig::bash(system_bash.to_path_buf()));
    }
    if let Some(found) = find_executable_on_path("bash") {
        return Ok(ShellConfig::bash(found));
    }
    Ok(ShellConfig {
        shell: PathBuf::from("sh"),
        args: vec!["-c".to_string()],
        transport: CommandTransport::Argv,
    })
}

pub const POWERSHELL_ARGS: [&str; 5] = [
    "-NoProfile",
    "-NonInteractive",
    "-ExecutionPolicy",
    "Bypass",
    "-Command",
];

/// PowerShell on Windows, PowerShell 7 when it is installed. Each is also looked for in
/// its installation folder, which need not be on PATH or on drive C.
pub fn powershell_config() -> Result<ShellConfig, String> {
    if !cfg!(windows) {
        return Err("The powershell tool is only available on Windows.".to_string());
    }
    let installed = |dir: Option<PathBuf>, path: &[&str]| {
        dir.map(|dir| path.iter().fold(dir, |dir, part| dir.join(part)))
            .filter(|path| shell_path_exists(path))
    };
    let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from);
    let system_root = system_root().map(PathBuf::from);
    let shell = find_executable_on_path("pwsh.exe")
        .or_else(|| installed(program_files, &["PowerShell", "7", "pwsh.exe"]))
        .or_else(|| find_executable_on_path("powershell.exe"))
        .or_else(|| {
            installed(
                system_root,
                &["System32", "WindowsPowerShell", "v1.0", "powershell.exe"],
            )
        })
        .ok_or_else(|| {
            "No PowerShell executable found. Install PowerShell or add powershell.exe/pwsh.exe to PATH."
                .to_string()
        })?;
    Ok(ShellConfig {
        shell,
        args: POWERSHELL_ARGS.iter().map(|arg| arg.to_string()).collect(),
        transport: CommandTransport::Argv,
    })
}

/// The environment commands start from: this process's, with variables that are not
/// valid UTF-8 left out.
pub fn shell_env() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .collect()
}

/// Set `key` in `env`. On Windows, where names ignore case, it replaces `Path` when
/// setting `PATH`.
pub fn set_env_var(env: &mut BTreeMap<String, String>, key: &str, value: impl Into<String>) {
    if cfg!(windows) {
        env.retain(|existing, _| !existing.eq_ignore_ascii_case(key));
    }
    env.insert(key.to_string(), value.into());
}

/// The value of `key` in `env`, ignoring case on Windows.
pub fn env_var<'a>(env: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    if cfg!(windows) {
        env.iter()
            .find(|(existing, _)| existing.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.as_str())
    } else {
        env.get(key).map(String::as_str)
    }
}

fn tracked() -> &'static Mutex<HashSet<u32>> {
    static TRACKED: OnceLock<Mutex<HashSet<u32>>> = OnceLock::new();
    TRACKED.get_or_init(Default::default)
}

pub(crate) fn track_child(pid: u32) {
    tracked()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(pid);
}

pub(crate) fn untrack_child(pid: u32) {
    tracked()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(&pid);
}

#[cfg(windows)]
fn taskkill_path() -> PathBuf {
    // The trusted System32 copy, so cleanup does not depend on PATH.
    let system_root = system_root().unwrap_or_else(|| "C:\\Windows".into());
    PathBuf::from(system_root)
        .join("System32")
        .join("taskkill.exe")
}

/// Stop every command still running, with whatever it started. Call it when the
/// process is about to exit, as Pi does on SIGTERM and SIGHUP. On Windows this runs a
/// single batched `taskkill` and waits up to 2 seconds so descendants are not orphaned.
pub fn kill_tracked_children() {
    let pids: Vec<u32> = tracked()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .drain()
        .collect();
    if pids.is_empty() {
        return;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut command = std::process::Command::new(taskkill_path());
        command.args(["/F", "/T"]);
        for pid in &pids {
            command.args(["/PID", &pid.to_string()]);
        }
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        if let Ok(mut child) = command.spawn() {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) | Err(_) => break,
                    Ok(None) if Instant::now() >= deadline => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                    Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        for pid in pids {
            kill_process_tree(pid);
        }
    }
}

/// Kill a command and everything it started: its process group on Unix, its process
/// tree on Windows.
pub fn kill_process_tree(pid: u32) {
    #[cfg(unix)]
    {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return;
        };
        #[cfg(target_os = "macos")]
        {
            // Stop the group first on macOS to reduce the `a; b` race where a killed
            // child wakes its waiting shell before the shell receives SIGKILL.
            // SAFETY: kill only sends a signal; a negative pid names the process group.
            let _ = unsafe { libc::kill(-pid, libc::SIGSTOP) };
        }
        // SAFETY: kill only sends a signal; a negative pid names the process group.
        if unsafe { libc::kill(-pid, libc::SIGKILL) } != 0 {
            // SAFETY: as above, for the process alone.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new(taskkill_path())
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[test]
    fn legacy_wsl_bash_reads_the_command_from_stdin() {
        let config =
            ShellConfig::bash_for_platform(PathBuf::from("C:\\Windows\\System32\\bash.exe"), true);
        assert_eq!(config.args, ["-s"]);
        assert_eq!(config.transport, CommandTransport::Stdin);

        let git_bash = ShellConfig::bash_for_platform(
            PathBuf::from("C:\\Program Files\\Git\\bin\\bash.exe"),
            true,
        );
        assert_eq!(git_bash.args, ["-c", WINDOWS_ENV_COMMAND_RUNNER]);
        assert_eq!(git_bash.transport, CommandTransport::Env);

        let unix_bash = ShellConfig::bash_for_platform(PathBuf::from("/bin/bash"), false);
        assert_eq!(unix_bash.args, ["-c"]);
        assert_eq!(unix_bash.transport, CommandTransport::Argv);
    }

    #[test]
    fn windows_bash_path_detection_handles_git_bash_msys2_and_windowsapps() {
        assert!(is_windows_bash_path(Path::new(
            r"C:\Program Files\Git\bin\bash.exe"
        )));
        assert!(is_windows_bash_path(Path::new(r"C:/msys64/usr/bin/bash")));
        assert!(!is_windows_bash_path(Path::new(
            r"C:\Users\me\AppData\Local\Microsoft\WindowsApps\bash.exe"
        )));
        assert!(!is_windows_bash_path(Path::new(
            r"C:\Program Files\Git\bin\sh.exe"
        )));
    }

    #[test]
    fn git_shell_path_maps_to_git_bash() {
        assert_eq!(
            git_bash_from_git_shell_path("D:/Apps/Git/usr/bin/sh.exe\r\n"),
            Some(PathBuf::from(r"D:\Apps\Git\bin\bash.exe"))
        );
        assert_eq!(
            git_bash_from_git_shell_path(r"C:\Scoop\apps\git\current\USR\BIN\SH.EXE"),
            Some(PathBuf::from(r"C:\Scoop\apps\git\current\bin\bash.exe"))
        );
        assert_eq!(git_bash_from_git_shell_path("/bin/sh"), None);
    }

    #[test]
    fn cached_shell_config_caches_on_windows_until_missing_and_never_caches_errors() {
        let cache = CachedShellConfig::new();
        let calls = AtomicUsize::new(0);
        let present = AtomicBool::new(true);

        // Errors are not cached on Windows.
        assert!(
            cache
                .resolve_for_platform(
                    true,
                    |_| present.load(Ordering::SeqCst),
                    || {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Err("missing".to_string())
                    },
                )
                .is_err()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Successful lookup is cached while the shell exists.
        let make = || {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(ShellConfig {
                shell: PathBuf::from(r"C:\Git\bin\bash.exe"),
                args: vec!["-c".to_string()],
                transport: CommandTransport::Argv,
            })
        };
        let first = cache
            .resolve_for_platform(true, |_| present.load(Ordering::SeqCst), make)
            .unwrap();
        let second = cache
            .resolve_for_platform(true, |_| present.load(Ordering::SeqCst), make)
            .unwrap();
        assert_eq!(first, second);
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Once the file disappears, it re-resolves.
        present.store(false, Ordering::SeqCst);
        let _ = cache
            .resolve_for_platform(true, |_| present.load(Ordering::SeqCst), make)
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        // Unix never caches.
        let _ = cache.resolve_for_platform(false, |_| true, make).unwrap();
        let _ = cache.resolve_for_platform(false, |_| true, make).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 5);
    }

    #[test]
    fn the_wsl_launcher_is_found_in_the_windows_folder() {
        let launcher =
            |path: &str, root: Option<&str>| is_legacy_wsl_bash_in(Path::new(path), root);
        // Wherever Windows is installed, when the environment says where.
        assert!(launcher("D:\\Win\\System32\\bash.exe", Some("D:\\Win")));
        assert!(launcher("d:/win//sysnative/BASH.EXE", Some("D:\\Win\\")));
        assert!(!launcher(
            "C:\\Windows\\System32\\bash.exe",
            Some("D:\\Win")
        ));
        // A Windows folder that is no drive path names no launcher.
        assert!(!launcher(
            "C:\\Windows\\System32\\bash.exe",
            Some("Windows")
        ));
        // Otherwise the conventional folder on any drive.
        assert!(launcher("E:\\Windows\\System32\\bash.exe", None));
        assert!(!launcher("C:\\Program Files\\Git\\bin\\bash.exe", None));
    }

    #[test]
    fn a_missing_custom_shell_is_an_error() {
        assert_eq!(
            shell_config(Some(Path::new("/custom/bash"))).unwrap_err(),
            "Custom shell path not found: /custom/bash"
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_finds_a_shell() {
        let config = shell_config(None).unwrap();
        assert_eq!(config.args, ["-c"]);
        assert!(powershell_config().is_err());
    }

    #[test]
    fn setting_a_variable_replaces_its_other_spellings_on_windows() {
        let mut env = BTreeMap::from([("Path".to_string(), "old".to_string())]);
        set_env_var(&mut env, "PATH", "new");
        assert_eq!(env_var(&env, "PATH"), Some("new"));
        if cfg!(windows) {
            assert_eq!(env.len(), 1);
        }
    }

    #[cfg(unix)]
    #[test]
    fn capture_stdout_bounds_hanging_descendant_and_excessive_output_without_deadlock() {
        // 1. Hanging process is killed at the deadline.
        let mut hang = std::process::Command::new("/bin/sh");
        hang.args(["-c", "sleep 5"]);
        let start = Instant::now();
        assert_eq!(
            run_capture_stdout_with_timeout(hang, Duration::from_millis(120), 1024),
            None
        );
        assert!(start.elapsed() < Duration::from_secs(2));

        // 2. Process exits immediately while a background descendant keeps stdout open:
        // stdout collection must still stop at the shared deadline rather than hang.
        let mut inherited = std::process::Command::new("/bin/sh");
        inherited.args(["-c", "(sleep 2) & exit 0"]);
        let start = Instant::now();
        assert_eq!(
            run_capture_stdout_with_timeout(inherited, Duration::from_millis(120), 1024),
            None
        );
        assert!(start.elapsed() < Duration::from_secs(1));

        // 3. Large output within max_bytes (> 64 KiB pipe buffer) drains without deadlock.
        let mut large_ok = std::process::Command::new("/bin/sh");
        large_ok.args([
            "-c",
            "dd if=/dev/zero bs=1024 count=96 2>/dev/null | tr '\\0' 'a'",
        ]);
        let output = run_capture_stdout_with_timeout(large_ok, Duration::from_secs(3), 256 * 1024)
            .expect("96 KiB output within 256 KiB cap must succeed");
        assert_eq!(output.len(), 96 * 1024);

        // 4. Excessive output beyond max_bytes returns None promptly.
        let mut overflow = std::process::Command::new("/bin/sh");
        overflow.args([
            "-c",
            "dd if=/dev/zero bs=1024 count=64 2>/dev/null | tr '\\0' 'a'",
        ]);
        assert_eq!(
            run_capture_stdout_with_timeout(overflow, Duration::from_secs(3), 1024),
            None
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn resolve_async_does_not_block_tokio_worker_thread() {
        let cache = CachedShellConfig::new();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let discovery = tokio::spawn({
            let cache = cache.clone();
            async move {
                cache
                    .resolve_async(move || {
                        let _ = release_rx.recv_timeout(Duration::from_secs(5));
                        Ok(ShellConfig {
                            shell: PathBuf::from("/bin/sh"),
                            args: vec!["-c".to_string()],
                            transport: CommandTransport::Argv,
                        })
                    })
                    .await
            }
        });

        // On a current_thread runtime, this sleep + release can only progress if
        // resolve_async runs off the executor thread.
        tokio::time::sleep(Duration::from_millis(20)).await;
        release_tx.send(()).unwrap();
        let resolved = discovery.await.unwrap().unwrap();
        assert_eq!(resolved.shell, PathBuf::from("/bin/sh"));
    }
}
