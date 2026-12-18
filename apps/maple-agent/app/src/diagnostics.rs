//! Local diagnostic log helpers shared by Settings > About, the application
//! menu, and the startup error window.

use std::path::{Path, PathBuf};

use maple_agent::store::StorePaths;

gpui::actions!(maple_diagnostics, [ShowDiagnosticLog]);

/// Local diagnostic metadata for support replies and revealing the log file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DiagnosticInfo {
    pub(crate) os: String,
    pub(crate) store_paths: StorePaths,
    /// The log path with the home folder written as `~` (or `%USERPROFILE%`
    /// on Windows), so copied details paste cleanly into Finder's or Explorer's
    /// Go to Folder.
    pub(crate) log_display: String,
}

impl DiagnosticInfo {
    /// Resolve paths and cached OS metadata without touching the filesystem.
    pub(crate) fn for_current_profile() -> Self {
        let (store_paths, log_display) = log_display_for_current_profile();
        Self {
            os: crate::system_info::os_description(),
            store_paths,
            log_display,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_store_paths(store_paths: StorePaths, home: Option<&Path>) -> Self {
        let log_display = home_relative_path(&store_paths.log_file(), home);
        Self {
            os: crate::system_info::os_description(),
            store_paths,
            log_display,
        }
    }
}

/// Resolve the active profile's store paths and displayable log path without
/// touching the filesystem or reading OS metadata.
pub(crate) fn log_display_for_current_profile() -> (StorePaths, String) {
    let store_paths = crate::backend::store_paths();
    let log_display = home_relative_path(&store_paths.log_file(), dirs::home_dir().as_deref());
    (store_paths, log_display)
}

pub(crate) fn home_relative_path(path: &Path, home: Option<&Path>) -> String {
    let Some(relative) = home.and_then(|home| path.strip_prefix(home).ok()) else {
        return path.display().to_string();
    };
    let home = if cfg!(windows) { "%USERPROFILE%" } else { "~" };
    format!("{home}{}{}", std::path::MAIN_SEPARATOR, relative.display())
}

/// Plain text for a support reply. Labels stay English for support and omit
/// account identity and conversation content.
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

/// Validate the existing store log path (or its `logs/` directory when the log
/// file is genuinely absent) without creating files or following symlinks.
pub(crate) fn reveal_log_target(paths: &StorePaths) -> Option<PathBuf> {
    match paths.verified_log_reveal_target() {
        Ok(target) => target,
        Err(error) => {
            log::warn!("Refusing to reveal diagnostic log path: {error}");
            None
        }
    }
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
        let mut info = DiagnosticInfo::with_store_paths(
            StorePaths::new(PathBuf::from("/Users/alice/maple-agent")),
            Some(Path::new("/Users/alice")),
        );
        info.log_display = "~/fixture/logs/maple-agent.log".into();

        let general = support_details_report(&info, None);
        let lines: Vec<_> = general.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with(crate::profile::DISPLAY_NAME));
        assert!(lines[0].contains(env!("CARGO_PKG_VERSION")));
        assert_eq!(lines[1], info.os);
        assert_eq!(lines[2], "Log file: ~/fixture/logs/maple-agent.log");

        let startup = support_details_report(&info, Some(("Store is busy", Some("Stopping…"))));
        let lines: Vec<_> = startup.lines().collect();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[2], "Startup error: Store is busy");
        assert_eq!(lines[3], "Status: Stopping…");
        assert_eq!(lines[4], "Log file: ~/fixture/logs/maple-agent.log");
    }

    #[test]
    fn reveal_log_target_uses_verified_store_paths_only() {
        let dir = tempfile::tempdir().unwrap();
        let paths = StorePaths::new(dir.path());
        assert_eq!(reveal_log_target(&paths), None);

        let paths = paths.prepare().unwrap();
        assert_eq!(reveal_log_target(&paths), Some(paths.logs()));

        paths.open_log().unwrap();
        assert_eq!(reveal_log_target(&paths), Some(paths.log_file()));

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            std::fs::remove_file(paths.log_file()).unwrap();
            let outside = dir.path().join("outside");
            std::fs::write(&outside, b"do not reveal").unwrap();
            symlink(&outside, paths.log_file()).unwrap();
            assert_eq!(reveal_log_target(&paths), None);
        }
    }
}
