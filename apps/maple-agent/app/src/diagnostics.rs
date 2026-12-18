//! Local diagnostic log helpers shared by Settings > About, the application
//! menu, and the startup error window.

use std::path::{Path, PathBuf};

gpui::actions!(maple_diagnostics, [ShowDiagnosticLog]);

/// Local diagnostic metadata for support replies and revealing the log file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DiagnosticInfo {
    pub(crate) os: String,
    pub(crate) log_file: PathBuf,
    /// The log path with the home folder written as `~` (or `%USERPROFILE%`
    /// on Windows), so copied details do not carry the account name and the
    /// path still pastes into Finder's or Explorer's Go to Folder.
    pub(crate) log_display: String,
    pub(crate) log_exists: bool,
}

impl DiagnosticInfo {
    /// Resolve paths and OS metadata without touching the filesystem.
    pub(crate) fn for_current_profile() -> Self {
        let log_file = crate::backend::store_paths().log_file();
        Self::with_path(log_file, dirs::home_dir().as_deref(), false)
    }

    /// Gather diagnostic metadata once, including whether the log file exists.
    pub(crate) fn collect() -> Self {
        let log_file = crate::backend::store_paths().log_file();
        let log_exists = log_file.is_file();
        Self::with_path(log_file, dirs::home_dir().as_deref(), log_exists)
    }

    pub(crate) fn with_path(log_file: PathBuf, home: Option<&Path>, log_exists: bool) -> Self {
        let log_display = home_relative_path(&log_file, home);
        Self {
            os: crate::system_info::os_description(),
            log_file,
            log_display,
            log_exists,
        }
    }
}

pub(crate) fn home_relative_path(path: &Path, home: Option<&Path>) -> String {
    let Some(relative) = home.and_then(|home| path.strip_prefix(home).ok()) else {
        return path.display().to_string();
    };
    let home = if cfg!(windows) { "%USERPROFILE%" } else { "~" };
    format!("{home}{}{}", std::path::MAIN_SEPARATOR, relative.display())
}

/// Plain text for a support reply. Labels stay English for support and omit
/// account identity, conversation content, and OS usernames.
pub(crate) fn support_details_report(
    info: &DiagnosticInfo,
    startup_error: Option<(&str, Option<&str>)>,
) -> String {
    let source = env!("MAPLE_GIT_SOURCE_SHA");
    let mut report = format!(
        "{} {} ({})\n{}\n",
        crate::profile::DISPLAY_NAME,
        env!("CARGO_PKG_VERSION"),
        source.get(..12).unwrap_or(source),
        info.os,
    );
    if let Some((message, status)) = startup_error {
        report.push_str(&format!("Startup error: {message}\n"));
        if let Some(status) = status {
            report.push_str(&format!("Status: {status}\n"));
        }
    }
    report.push_str(&format!("Log file: {}\n", info.log_display));
    report
}

/// Flush buffered desktop log lines and pick the existing log file (or its
/// containing `logs/` directory) to reveal in the system file manager.
pub(crate) fn reveal_log_target(log_file: &Path) -> Option<PathBuf> {
    crate::flush_logs();
    if log_file.is_file() {
        return Some(log_file.to_path_buf());
    }
    let parent = log_file.parent()?;
    parent.is_dir().then(|| parent.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_relative_path_hides_the_home_folder() {
        let separator = std::path::MAIN_SEPARATOR;
        let home = std::path::PathBuf::from(format!("{separator}Users{separator}alice"));
        let log = home.join("store-v1").join("logs").join("maple-agent.log");
        let prefix = if cfg!(windows) { "%USERPROFILE%" } else { "~" };
        assert_eq!(
            home_relative_path(&log, Some(&home)),
            format!("{prefix}{separator}store-v1{separator}logs{separator}maple-agent.log")
        );
        let elsewhere = std::path::PathBuf::from(format!("{separator}srv{separator}maple.log"));
        assert_eq!(
            home_relative_path(&elsewhere, Some(&home)),
            elsewhere.display().to_string()
        );
    }

    #[test]
    fn support_details_report_formats_in_app_and_startup_summaries() {
        let mut info = DiagnosticInfo::with_path(
            PathBuf::from("/Users/alice/store-v1/logs/maple-agent.log"),
            Some(Path::new("/Users/alice")),
            true,
        );
        info.log_display = "~/fixture/logs/maple-agent.log".into();

        let general = support_details_report(&info, None);
        let lines: Vec<_> = general.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with(crate::profile::DISPLAY_NAME));
        assert!(lines[0].contains(env!("CARGO_PKG_VERSION")));
        assert_eq!(lines[1], info.os);
        assert_eq!(lines[2], "Log file: ~/fixture/logs/maple-agent.log");
        assert!(!general.contains("alice"));

        let startup = support_details_report(&info, Some(("Store is busy", Some("Stopping…"))));
        let lines: Vec<_> = startup.lines().collect();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[2], "Startup error: Store is busy");
        assert_eq!(lines[3], "Status: Stopping…");
        assert_eq!(lines[4], "Log file: ~/fixture/logs/maple-agent.log");
    }

    #[test]
    fn reveal_log_target_prefers_file_then_parent_directory() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        let log_file = logs.join("maple-agent.log");

        assert_eq!(reveal_log_target(&log_file), None);

        std::fs::create_dir_all(&logs).unwrap();
        assert_eq!(reveal_log_target(&log_file), Some(logs.clone()));

        std::fs::write(&log_file, b"hello\n").unwrap();
        assert_eq!(reveal_log_target(&log_file), Some(log_file));
    }
}
