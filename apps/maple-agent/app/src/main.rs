//! Process entry: picks the startup mode from the command line and runs
//! the desktop window, the ACP agent, or the OpenAI-compatible proxy.
//! Every mode shares the backend, settings, and logging below.

#[cfg(feature = "desktop")]
mod assets;
#[cfg(feature = "desktop")]
mod audio;
mod backend;
mod billing;
#[cfg(feature = "desktop")]
mod cli_launcher;
#[cfg(feature = "desktop")]
mod desktop;
#[cfg(feature = "desktop")]
mod diagnostics;
mod env;
#[cfg(feature = "desktop")]
mod feedback;
mod flags;
mod framing;
mod host;
mod hosted_oauth;
#[cfg(feature = "desktop")]
mod keymap;
#[cfg(feature = "proxy")]
mod local_api;
#[cfg(feature = "desktop")]
mod notify;
#[cfg(feature = "desktop")]
mod platform;
mod profile;
mod remote;
mod remote_updates;
mod sandbox;
mod self_launch;
mod settings;
#[cfg(feature = "desktop")]
mod shortcuts;
mod system_info;
#[cfg(all(feature = "desktop", any(target_os = "linux", target_os = "windows")))]
mod tray;
#[cfg(feature = "desktop")]
mod ui;
#[cfg(feature = "desktop")]
mod update;
mod usage_cli;
#[cfg(all(feature = "desktop", target_os = "windows"))]
mod windows_bootstrap;
#[cfg(all(feature = "desktop", target_os = "windows"))]
mod windows_integration;
#[cfg(windows)]
mod windows_ownership;

use backend::AgentBackend;
use clap::{Args, Parser, Subcommand};

/// Shown when a mode was compiled out with `--no-default-features`.
#[cfg(not(all(feature = "desktop", feature = "acp", feature = "proxy")))]
fn disabled_mode(mode: &str, feature: &str) -> ! {
    eprintln!("maple-agent {mode} is not available: this build lacks the `{feature}` feature.");
    std::process::exit(2);
}

/// Command line for the binary. With no subcommand it opens the desktop
/// window; `acp` and `proxy` run headless services.
/// The `--version` string: package version plus the git revision baked in
/// by `build.rs`, so a running binary can be matched back to a checkout.
/// Clap wants a `&'static str` and both inputs are compile-time constants,
/// but `format!` is still runtime, hence the leak of one small string.
fn version_string() -> &'static str {
    let hash = option_env!("MAPLE_GIT_HASH").unwrap_or("unknown");
    Box::leak(format!("{} ({})", env!("CARGO_PKG_VERSION"), hash).into_boxed_str())
}

#[derive(Debug, Parser)]
#[command(name = "maple-agent", version = version_string(), about, disable_help_subcommand = true, args_conflicts_with_subcommands = true)]
#[cfg_attr(all(feature = "desktop", target_os = "windows"), command(group(clap::ArgGroup::new("windows_installer").args(["internal_windows_installer_preflight", "internal_windows_installer_prepare", "internal_windows_installer_activate", "internal_windows_installer_install"]))))]
struct Cli {
    /// Print the immutable build profile as JSON and exit without opening state.
    #[arg(long)]
    build_info: bool,
    /// Internal read-only checker. Key material is accepted only on stdin.
    #[arg(
        long,
        hide = true,
        value_name = "STORE_V1_ROOT",
        conflicts_with = "build_info"
    )]
    internal_store_integrity_check: Option<std::path::PathBuf>,
    /// Internal Linux desktop-portal watcher; never opens application state.
    #[cfg(all(feature = "desktop", target_os = "linux"))]
    #[arg(long, hide = true, conflicts_with_all = ["build_info", "internal_store_integrity_check"])]
    internal_theme_watch: bool,
    /// Internal Linux file-chooser portal request; never opens application state.
    #[cfg(all(feature = "desktop", target_os = "linux"))]
    #[arg(long, hide = true, num_args = 4, allow_hyphen_values = true, value_names = ["KIND", "PARENT", "TITLE", "ACCEPT_LABEL"], conflicts_with_all = ["build_info", "internal_store_integrity_check", "internal_theme_watch"])]
    internal_file_chooser: Vec<String>,
    /// Credential-free native installer admission before any installed write.
    #[cfg(all(feature = "desktop", target_os = "windows"))]
    #[arg(long, hide = true, value_name = "INSTALL_ROOT", conflicts_with_all = ["build_info", "internal_store_integrity_check", "internal_windows_installer_activate", "internal_windows_uninstall_cleanup", "internal_windows_restart"])]
    internal_windows_installer_preflight: Option<std::path::PathBuf>,
    #[cfg(all(feature = "desktop", target_os = "windows"))]
    #[arg(long, hide = true, num_args = 2, value_names = ["INSTALL_ROOT", "GENERATION"], conflicts_with_all = ["build_info", "internal_store_integrity_check", "internal_windows_installer_preflight", "internal_windows_installer_activate", "internal_windows_uninstall_cleanup", "internal_windows_restart"])]
    internal_windows_installer_prepare: Vec<std::ffi::OsString>,
    #[cfg(all(feature = "desktop", target_os = "windows"))]
    #[arg(long, hide = true, value_name = "GENERATION", conflicts_with_all = ["build_info", "internal_store_integrity_check", "internal_windows_uninstall_cleanup", "internal_windows_restart"])]
    internal_windows_installer_activate: Option<String>,
    #[cfg(all(feature = "desktop", target_os = "windows"))]
    #[arg(long, hide = true, conflicts_with_all = ["build_info", "internal_store_integrity_check", "internal_windows_restart"])]
    internal_windows_uninstall_cleanup: bool,
    #[cfg(all(feature = "desktop", target_os = "windows"))]
    #[arg(long, hide = true, value_name = "PROCESS_IDENTITY", conflicts_with_all = ["build_info", "internal_store_integrity_check"])]
    internal_windows_restart: Option<String>,
    #[cfg(all(feature = "desktop", target_os = "windows"))]
    #[arg(long, hide = true, requires = "windows_installer")]
    internal_windows_installer_report: Option<std::path::PathBuf>,
    #[cfg(all(feature = "desktop", target_os = "windows"))]
    #[arg(long, hide = true, num_args = 2, value_names = ["INSTALL_ROOT", "GENERATION"], conflicts_with_all = ["build_info", "internal_store_integrity_check", "internal_windows_uninstall_cleanup", "internal_windows_restart"])]
    internal_windows_installer_install: Vec<std::ffi::OsString>,
    #[command(subcommand)]
    mode: Option<Mode>,
}

#[derive(Debug, Subcommand, PartialEq, Eq)]
enum Mode {
    /// Manage the local shared host. `serve` is normally started automatically.
    Host {
        #[command(subcommand)]
        command: HostCommand,
    },
    /// Manage this computer's remote access and paired computers.
    Remote {
        #[command(subcommand)]
        command: RemoteCommand,
    },
    /// Serve the Agent Client Protocol on stdio.
    ///
    /// Trailing arguments belong to the ACP client and are ignored, except a
    /// final `--login`: ACP terminal sign-in appends it to the client's command.
    #[command(disable_version_flag = true, disable_help_flag = true)]
    Acp {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, hide = true)]
        client_args: Vec<String>,
    },
    /// Serve an OpenAI-compatible HTTP endpoint in front of Maple.
    Proxy(ProxyArgs),
    /// Sign in with email and password and save the session for `acp`.
    Login(LoginArgs),
    /// Sign out and remove the saved session. Local tasks, settings and
    /// remote pairings are kept.
    Logout,
    /// Unlock Maple local data; the password is prompted on the controlling TTY.
    Unlock,
    /// Show plan usage and credit balances for the signed-in account.
    Usage {
        /// Output usage as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Start the bundled Python, unpacking it first on Windows, and run one
    /// cell. Packaging checks use this; it needs no account.
    #[command(hide = true)]
    PythonCheck,
}

#[derive(Debug, Subcommand, PartialEq, Eq)]
enum HostCommand {
    #[command(hide = true)]
    Serve,
    /// Stop this profile's host and all its running tasks.
    Stop,
    /// Headless managed-host authorization used inside cloud sandboxes.
    #[command(hide = true)]
    AuthorizeManaged(sandbox::auth::AuthorizeManagedArgs),
}

#[derive(Debug, Subcommand, PartialEq, Eq)]
enum RemoteCommand {
    /// Show this computer's remote access state and paired computers.
    Status,
    /// Enable remote access on this computer.
    Enable,
    /// Disable remote access on this computer; paired computers are kept.
    Disable,
    /// List this account's discoverable computers.
    Discover,
    /// Display a new five-minute, single-attempt code on this computer.
    BeginPairing,
    /// Cancel this computer's current pairing window.
    CancelPairing,
    /// Pair with an endpoint from Discover; the code is prompted privately.
    Pair { endpoint: String },
    /// Revoke a pairing on this computer; the other computer is unchanged.
    Revoke { endpoint: String },
}

fn run_remote(command: RemoteCommand) -> Result<(), String> {
    let no_autostart = std::env::var("MAPLE_HOST_NO_AUTOSTART")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true"));
    let backend = if no_autostart {
        AgentBackend::connect_existing(configured_api_url())?
    } else {
        AgentBackend::new(configured_api_url(), String::new())?
    };
    require_open_cli(&backend)?;
    let (method, params) = match command {
        RemoteCommand::Status => ("remote_status", serde_json::json!([])),
        RemoteCommand::Enable => ("remote_enable", serde_json::json!([true])),
        RemoteCommand::Disable => ("remote_enable", serde_json::json!([false])),
        RemoteCommand::Discover => ("remote_discover", serde_json::json!([])),
        RemoteCommand::BeginPairing => ("remote_begin_pairing", serde_json::json!([])),
        RemoteCommand::CancelPairing => ("remote_cancel_pairing", serde_json::json!([])),
        RemoteCommand::Pair { endpoint } => {
            let code = rpassword::prompt_password("Code shown on the other computer: ")
                .map_err(|_| "Could not read pairing code")?;
            (
                "remote_pair",
                serde_json::json!([endpoint, code.trim().to_ascii_uppercase()]),
            )
        }
        RemoteCommand::Revoke { endpoint } => ("remote_revoke", serde_json::json!([endpoint])),
    };
    let value: serde_json::Value = backend
        .runtime_handle()
        .block_on(backend.remote_setting(method, params))?;
    let value = display_byte_arrays_as_hex(value);
    write_remote_output(&mut std::io::stdout().lock(), &value)
}

/// Rewrites the raw byte arrays the host serializes for pairing capabilities
/// as hex strings, matching the endpoint strings in the same output. Display
/// only: the store and the wire format keep the raw arrays.
fn display_byte_arrays_as_hex(mut value: serde_json::Value) -> serde_json::Value {
    const BYTE_ARRAY_KEYS: [&str; 3] = ["grant", "host_grant", "pending_confirmation"];
    match &mut value {
        serde_json::Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                let hex = (BYTE_ARRAY_KEYS.contains(&key.as_str()))
                    .then(|| match child {
                        serde_json::Value::Array(bytes)
                            if bytes.len() == 16
                                && bytes.iter().all(|b| b.as_u64().is_some_and(|b| b <= 255)) =>
                        {
                            Some(bytes.iter().fold(String::with_capacity(32), |mut acc, b| {
                                use std::fmt::Write;
                                let _ = write!(acc, "{:02x}", b.as_u64().unwrap());
                                acc
                            }))
                        }
                        _ => None,
                    })
                    .flatten();
                match hex {
                    Some(hex) => *child = serde_json::Value::String(hex),
                    None => *child = display_byte_arrays_as_hex(std::mem::take(child)),
                }
            }
            value
        }
        serde_json::Value::Array(items) => {
            for item in items {
                *item = display_byte_arrays_as_hex(std::mem::take(item));
            }
            value
        }
        _ => value,
    }
}

fn write_remote_output(
    output: &mut impl std::io::Write,
    value: &serde_json::Value,
) -> Result<(), String> {
    // Mutation commands return null as an acknowledgement, not display data.
    if !value.is_null() {
        let json =
            serde_json::to_string_pretty(value).map_err(|_| "Could not display remote response")?;
        writeln!(output, "{json}").map_err(|_| "Could not write remote response")?;
    }
    Ok(())
}

/// Settings for `maple-agent login`. The password is always prompted for
/// so it never lands in shell history or a process listing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Args)]
struct LoginArgs {
    /// Account email; prompted for when omitted.
    #[arg(long, conflicts_with = "account_id")]
    email: Option<String>,
    /// Sign in to an anonymous account with its account ID instead.
    #[arg(long)]
    account_id: Option<String>,
}

/// Settings for `maple-agent proxy`, from flags with environment fallbacks.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
struct ProxyArgs {
    /// Bind address.
    #[arg(long, env = "MAPLE_PROXY_HOST", default_value = "127.0.0.1")]
    host: String,
    /// Bind port.
    #[arg(long, env = "MAPLE_PORT", default_value_t = 8080)]
    port: u16,
    /// Maple API key for requests without an Authorization header.
    ///
    /// Never combined with --cors: a browser-reachable proxy must not
    /// spend a saved credential.
    #[arg(long, env = "MAPLE_API_KEY")]
    api_key: Option<String>,
    /// Allow browser origins; every request must then carry its own key.
    #[arg(
        long,
        env = "MAPLE_ENABLE_CORS",
        value_parser = clap::builder::BoolishValueParser::new(),
    )]
    cors: bool,
}

impl ProxyArgs {
    /// Rejects `--cors` together with a default key. This is checked here
    /// and not with clap's `conflicts_with`: an env var counts as present
    /// to clap even when it holds `0` or `false`.
    fn validate(&self) -> Result<(), String> {
        if self.cors && self.api_key.is_some() {
            return Err(
                "--cors (MAPLE_ENABLE_CORS) cannot be combined with a default API key \
                 (--api-key or MAPLE_API_KEY): a browser-reachable proxy must not spend \
                 a saved credential. Drop --cors or the key."
                    .to_string(),
            );
        }
        Ok(())
    }
}

/// Process start time, for the startup milestone logs. Set once at the
/// top of `main`; `startup_elapsed` reads it from anywhere.
#[cfg(feature = "desktop")]
static PROCESS_START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// Milliseconds since `main` began.
#[cfg(feature = "desktop")]
pub(crate) fn startup_elapsed() -> u128 {
    PROCESS_START
        .get()
        .map(|start| start.elapsed().as_millis())
        .unwrap_or(0)
}

/// The full path of a nested command with this name, such as
/// `remote begin-pairing` for `begin-pairing`.
fn nested_command_path(command: &clap::Command, word: &str) -> Option<String> {
    command
        .get_subcommands()
        .filter(|sub| !sub.is_hide_set())
        .find_map(|sub| {
            if sub.get_name() == word {
                return Some(word.to_owned());
            }
            nested_command_path(sub, word).map(|path| format!("{} {path}", sub.get_name()))
        })
}

/// Parse the command line. Clap rejects unknown input and suggests top-level
/// typos itself; it does not look into nested commands, so an unknown word
/// that names one (`begin-pairing`) gets its full path as the tip.
fn parse_cli<I, T>(args: I) -> Result<Cli, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    use clap::error::{ContextKind, ContextValue, ErrorKind};
    Cli::try_parse_from(args).map_err(|mut error| {
        if error.kind() != ErrorKind::InvalidSubcommand
            || error.get(ContextKind::SuggestedSubcommand).is_some()
        {
            return error;
        }
        let Some(ContextValue::String(word)) = error.get(ContextKind::InvalidSubcommand) else {
            return error;
        };
        let command = <Cli as clap::CommandFactory>::command();
        if let Some(path) = nested_command_path(&command, word) {
            let tip = format!("did you mean '{} {path}'?", command.get_name());
            error.insert(
                ContextKind::Suggested,
                ContextValue::StyledStrs(vec![tip.into()]),
            );
        }
        error
    })
}

fn main() {
    #[cfg(all(feature = "desktop", target_os = "windows"))]
    if profile::PACKAGED {
        // Delegate before Clap so the immutable bootstrap does not freeze the
        // selected generation's CLI grammar or report its own old version.
        match windows_bootstrap::delegate_before_parse(profile::PROFILE) {
            Ok(Some(code)) => std::process::exit(code),
            Ok(None) => {}
            Err(message) => {
                eprintln!("{message}");
                std::process::exit(1);
            }
        }
    }
    let cli = parse_cli(std::env::args_os()).unwrap_or_else(|error| error.exit());
    #[cfg(all(feature = "desktop", target_os = "windows"))]
    {
        // The stable launcher and installer modes never open application data,
        // credentials or a host. Their paths and code identities are checked
        // by the updater's native installer before mutation or delegation.
        let phase = if !cli.internal_windows_installer_install.is_empty() {
            Some("installation")
        } else if cli.internal_windows_installer_preflight.is_some() {
            Some("preflight")
        } else if !cli.internal_windows_installer_prepare.is_empty() {
            Some("preparation")
        } else if cli.internal_windows_installer_activate.is_some() {
            Some("activation")
        } else {
            None
        };
        let mut build = profile::build_info();
        let generation = cli
            .internal_windows_installer_install
            .get(1)
            .or_else(|| cli.internal_windows_installer_prepare.get(1))
            .and_then(|s| s.to_str())
            .or(cli.internal_windows_installer_activate.as_deref());
        if let Some(number) = generation
            .and_then(|s| s.rsplit_once('-'))
            .map(|(_, number)| number)
            .filter(|s| s.len() <= 18 && s.bytes().all(|b| b.is_ascii_digit()))
        {
            build["build"] = serde_json::json!(number);
        }
        let mut trace = phase.map(|phase| {
            maple_agent_updater::installer::WindowsInstallerTrace::begin(
                phase,
                &build,
                cli.internal_windows_installer_report.as_deref(),
            )
        });

        let mut installer_diagnostic = None;
        let mut internal_exit_code = 1;
        let internal = if !cli.internal_windows_installer_install.is_empty() {
            Some(
                std::env::current_exe()
                    .map_err(|_| "Could not locate the Windows installer".to_owned())
                    .and_then(|exe| {
                        let root =
                            std::path::PathBuf::from(&cli.internal_windows_installer_install[0]);
                        let generation = cli.internal_windows_installer_install[1]
                            .to_str()
                            .ok_or_else(|| "Invalid Windows generation".to_owned())?;
                        maple_agent_updater::installer::install_windows_bundle_with_progress(
                            &exe,
                            &root,
                            profile::PROFILE,
                            generation,
                            &mut |operation, changed| {
                                if let Some(trace) = &mut trace {
                                    trace.record(operation, changed);
                                }
                            },
                        )
                        .map_err(|error| {
                            installer_diagnostic = Some(error.windows_installer_diagnostic());
                            internal_exit_code = error.windows_installer_exit_code();
                            error.to_string()
                        })
                    }),
            )
        } else if let Some(root) = &cli.internal_windows_installer_preflight {
            Some(
                std::env::current_exe()
                    .map_err(|_| "Could not locate the Windows installer checker".to_owned())
                    .and_then(|exe| {
                        maple_agent_updater::installer::preflight_windows_installation(
                            &exe,
                            root,
                            profile::PROFILE,
                        )
                        .map_err(|error| {
                            installer_diagnostic = Some(error.windows_installer_diagnostic());
                            internal_exit_code = error.windows_installer_exit_code();
                            error.to_string()
                        })
                    }),
            )
        } else if !cli.internal_windows_installer_prepare.is_empty() {
            Some(
                std::env::current_exe()
                    .map_err(|_| "Could not locate the Windows installer checker".to_owned())
                    .and_then(|exe| {
                        let root =
                            std::path::PathBuf::from(&cli.internal_windows_installer_prepare[0]);
                        let generation = cli.internal_windows_installer_prepare[1]
                            .to_str()
                            .ok_or_else(|| "Invalid Windows generation".to_owned())?;
                        maple_agent_updater::installer::prepare_windows_installation(
                            &exe,
                            &root,
                            profile::PROFILE,
                            generation,
                        )
                        .map_err(|error| {
                            installer_diagnostic = Some(error.windows_installer_diagnostic());
                            internal_exit_code = error.windows_installer_exit_code();
                            error.to_string()
                        })
                    }),
            )
        } else if let Some(generation) = &cli.internal_windows_installer_activate {
            Some(
                std::env::current_exe()
                    .map_err(|_| "Could not locate the Windows bootstrap".to_owned())
                    .and_then(|exe| {
                        maple_agent_updater::installer::activate_windows_installation(
                            &exe,
                            profile::PROFILE,
                            generation,
                        )
                        .map_err(|error| {
                            installer_diagnostic = Some(error.windows_installer_diagnostic());
                            internal_exit_code = error.windows_activation_exit_code().unwrap_or(1);
                            error.to_string()
                        })
                    }),
            )
        } else if cli.internal_windows_uninstall_cleanup {
            Some(
                std::env::current_exe()
                    .map_err(|_| "Could not locate the Windows bootstrap".to_owned())
                    .and_then(|exe| {
                        maple_agent_updater::installer::cleanup_windows_installation(
                            &exe,
                            profile::PROFILE,
                        )
                        .map(|_| ())
                        .map_err(|error| error.to_string())
                    }),
            )
        } else {
            cli.internal_windows_restart
                .as_deref()
                .map(|identity| windows_bootstrap::run_restart(identity, profile::PROFILE))
        };
        if let Some(result) = internal {
            if phase.is_some() {
                if result.is_err() && installer_diagnostic.is_none() {
                    installer_diagnostic = Some(
                        maple_agent_updater::installer::WindowsInstallerDiagnostic::unavailable(),
                    );
                }
                let report = trace
                    .take()
                    .expect("installer phase has a trace")
                    .finish(installer_diagnostic.as_ref());
                eprintln!("{report}");
            }
            if let Err(error) = result {
                if phase.is_none() {
                    eprintln!("{error}");
                }
                std::process::exit(internal_exit_code);
            }
            return;
        }
    }
    if cli.build_info {
        println!(
            "{}",
            serde_json::to_string(&profile::build_info()).expect("build metadata")
        );
        return;
    }
    #[cfg(all(feature = "desktop", target_os = "linux"))]
    if cli.internal_theme_watch {
        // The helper is a separate, credential-free process. It must remain
        // identifiable to the portal, but never reaches normal app startup.
        if platform::portal::run_helper().is_err() {
            eprintln!("Desktop theme watcher unavailable.");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(all(feature = "desktop", target_os = "linux"))]
    if !cli.internal_file_chooser.is_empty() {
        // Like the theme watcher: one portal request from a credential-free
        // process the portal can identify. It never reaches normal startup.
        if platform::file_chooser::run_helper(&cli.internal_file_chooser).is_err() {
            eprintln!("Desktop file chooser unavailable.");
            std::process::exit(1);
        }
        return;
    }
    if let Err(error) = host::hardening::apply() {
        eprintln!("{error}");
        std::process::exit(1);
    }
    if let Some(root) = cli.internal_store_integrity_check {
        let result = maple_agent::store::integrity::run_checker_stdio(&root);
        if let Err(error) = result {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    // Every later mode may open a store whose checks re-launch this binary.
    maple_agent::store::integrity::register_checker_entry();
    let role = startup_role(cli.mode.as_ref());
    #[cfg(windows)]
    if let Err(error) = windows_ownership::prepare() {
        init_logging(LogOutput::FileAndStderr, role);
        log::error!("Cannot prepare Windows per-user object ownership: {error}");
        std::process::exit(1);
    }
    // SAFETY: argument parsing, hardening and ownership preparation start no threads. No other
    // thread exists yet, so environment mutation cannot race a reader.
    unsafe { maple_agent::prepare_process_environment() };
    #[cfg(feature = "desktop")]
    let _ = PROCESS_START.set(std::time::Instant::now());
    match cli.mode {
        Some(Mode::Host { command }) => {
            init_logging(LogOutput::FileOnly, role);
            let result = match &command {
                HostCommand::Serve => host::run(configured_api_url()),
                HostCommand::Stop => host::stop(&configured_api_url()),
                HostCommand::AuthorizeManaged(args) => {
                    sandbox::auth::run_authorize_managed(configured_api_url(), args.clone())
                }
            };
            if let Err(error) = result {
                exit_host_error(&command, &error);
            }
        }
        Some(Mode::Remote { command }) => {
            init_logging(LogOutput::FileOnly, role);
            if let Err(error) = run_remote(command) {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        Some(Mode::Acp { client_args }) => {
            // stdout is the ACP channel. Logs go to the log file only, so
            // the client's stderr capture stays quiet. An inherited
            // RUST_LOG belongs to the client, which may set it for its own
            // log, so it is ignored here or it would silence Maple's log.
            #[cfg(not(feature = "acp"))]
            {
                let _ = client_args;
                disabled_mode("acp", "acp");
            }
            #[cfg(feature = "acp")]
            {
                init_logging(LogOutput::FileOnly, role);
                let result = if is_acp_login(&client_args) {
                    run_acp_login()
                } else {
                    run_acp()
                };
                if let Err(error) = result {
                    log::error!("{error}");
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            }
        }
        Some(Mode::Proxy(args)) => {
            if let Err(message) = args.validate() {
                eprintln!("{message}");
                std::process::exit(2);
            }
            #[cfg(not(feature = "proxy"))]
            {
                let _ = args;
                disabled_mode("proxy", "proxy");
            }
            #[cfg(feature = "proxy")]
            {
                init_logging(LogOutput::FileAndStderr, role);
                if let Err(error) = run_proxy(args) {
                    log::error!("{error}");
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            }
        }
        Some(Mode::Unlock) => {
            init_logging(LogOutput::FileOnly, role);
            if let Err(error) = run_unlock() {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        Some(Mode::Usage { json }) => {
            init_logging(LogOutput::FileOnly, role);
            if let Err(error) = run_usage(json) {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        Some(Mode::PythonCheck) => match run_python_check() {
            Ok(report) => print!("{report}"),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        },
        Some(Mode::Login(args)) => {
            init_logging(LogOutput::FileOnly, role);
            if let Err(error) = run_login(args) {
                log::error!("{error}");
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        Some(Mode::Logout) => {
            init_logging(LogOutput::FileOnly, role);
            if let Err(error) = run_logout() {
                log::error!("{error}");
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        None => {
            #[cfg(all(feature = "desktop", target_os = "windows"))]
            windows_integration::start();
            #[cfg(feature = "desktop")]
            desktop::run();
            #[cfg(not(feature = "desktop"))]
            disabled_mode("(desktop)", "desktop");
        }
    }
}

/// A detached host has no stderr, so leave a diagnostic before exiting. Only
/// fixed summaries reach the log: errors can contain service URLs or paths.
fn exit_host_error(command: &HostCommand, error: &str) -> ! {
    let operation = match command {
        HostCommand::Serve => "serve",
        HostCommand::Stop => "stop",
        HostCommand::AuthorizeManaged(_) => "authorize-managed",
    };
    // env_logger's Pipe target writes and flushes each record synchronously,
    // and TeeWriter also flushes ERROR records. process::exit skips destructors.
    log::error!(
        "Maple host {operation} failed: {}",
        host_error_summary(error)
    );
    eprintln!("{error}");
    std::process::exit(1);
}

fn host_error_summary(error: &str) -> &'static str {
    if error.starts_with("failed to build the billing HTTP client:")
        || error == "builder error"
        || error.contains("no root certificates found")
        || error.contains("No CA certificates were loaded from the system")
    {
        "HTTP client initialization failed; check OS CA certificates and TLS trust configuration."
    } else if error.starts_with("Cannot open host lock:")
        || error.starts_with("Cannot acquire Maple host ownership:")
    {
        "Host profile lock is unavailable; check profile storage permissions and existing host processes."
    } else {
        "Host operation failed; check profile configuration and runtime dependencies."
    }
}

/// `maple-agent proxy`: an OpenAI-compatible endpoint in front of Maple's
/// enclave, for tools that speak the OpenAI API. Runs until killed.
#[cfg(feature = "proxy")]
fn run_proxy(args: ProxyArgs) -> Result<(), String> {
    let backend_url = maple_agent::maple_api::validate_api_url(&configured_api_url())?;
    let pcr0 = maple_agent::open_secret_config::configured_pcr0_environment()?;
    // The host owns the browser boundary; the shared config keeps proxy CORS off.
    let mut config = local_api::work_proxy_config(args.host.clone(), args.port, backend_url, pcr0);
    if let Some(api_key) = args.api_key.clone() {
        config = config.with_api_key(api_key);
    }
    let addr = config
        .socket_addr()
        .map_err(|error| format!("Invalid proxy address: {error}"))?;
    let app = local_api::apply_browser_policy(maple_proxy::create_app(config), args.cors);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("Failed to start the proxy runtime: {error}"))?;
    runtime.block_on(async move {
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .map_err(|error| format!("Failed to bind {addr}: {error}"))?;
        log::info!(
            "Maple proxy listening on http://{addr} (cors={}, default key={})",
            args.cors,
            args.api_key.is_some()
        );
        eprintln!("Maple proxy listening on http://{addr}");
        eprintln!("  GET  /v1/models    POST /v1/chat/completions    POST /v1/embeddings");
        if args.api_key.is_none() {
            eprintln!("  Requests must send: Authorization: Bearer <Maple API key>");
        }
        axum::serve(listener, app)
            .await
            .map_err(|error| format!("Proxy server error: {error}"))
    })
}

fn configured_api_url() -> String {
    profile::runtime_value("MAPLE_API_URL", profile::API_URL)
}

/// `maple-agent acp`: a standalone ACP agent over stdio. It reuses the
/// sign-in saved by the desktop app and hosts its own agent runtime, so
/// the desktop app does not need to run.
#[cfg(feature = "acp")]
fn run_acp() -> Result<(), String> {
    host::acp(&configured_api_url())
}

#[cfg(feature = "acp")]
fn is_acp_login(client_args: &[String]) -> bool {
    client_args
        .last()
        .is_some_and(|argument| argument == maple_agent::acp::TERMINAL_LOGIN_ARG)
}

/// `maple-agent acp --login`: the terminal sign-in an ACP client runs. The
/// client reads the exit status, and may offer sign-in again at any time, so
/// a saved sign-in that still works is a success.
#[cfg(feature = "acp")]
fn run_acp_login() -> Result<(), String> {
    use backend::local::RestoreOutcome;
    let backend = std::sync::Arc::new(AgentBackend::new(configured_api_url(), String::new())?);
    require_open_cli(&backend)?;
    if backend.saved_user_id().is_some() {
        match backend
            .runtime_handle()
            .block_on(backend.restore_in_background())
        {
            Ok(RestoreOutcome::Valid(_)) => {
                eprintln!("Maple is already signed in.");
                return Ok(());
            }
            // The server refused it and the host has forgotten it.
            Ok(RestoreOutcome::Rejected) => {}
            Ok(RestoreOutcome::Unavailable) | Err(_) => {
                return Err(
                    "Could not check your saved sign-in. Check your connection and try again."
                        .into(),
                );
            }
        }
    }
    sign_in_from_terminal(&backend, LoginArgs::default())
}

/// `maple-agent login`: sign in from a terminal. The saved session is the
/// same one the desktop app writes, so `maple-agent acp` can run on a
/// machine that never opened the window.
fn run_login(args: LoginArgs) -> Result<(), String> {
    let backend = AgentBackend::new(configured_api_url(), String::new())?;
    require_open_cli(&backend)?;
    // The host never replaces a saved session in place; account switches go
    // through an explicit sign-out. Say so before asking for a password.
    if backend.saved_user_id().is_some() {
        return Err(
            "Maple is already signed in. Run `maple-agent logout` first, then sign in again."
                .into(),
        );
    }
    sign_in_from_terminal(&backend, args)
}

fn sign_in_from_terminal(backend: &AgentBackend, args: LoginArgs) -> Result<(), String> {
    let login = match (args.account_id, args.email) {
        (Some(account_id), _) => Err(account_id),
        (None, Some(email)) => Ok(email),
        (None, None) => Ok(prompt_line("Email: ")?),
    };
    let password = rpassword::prompt_password("Password: ")
        .map_err(|error| format!("Could not read the password: {error}"))?;
    let session = backend.runtime_handle().block_on(async {
        match login {
            Ok(email) => backend.login(email, password).await,
            Err(account_id) => backend.login_guest(account_id, password).await,
        }
    })?;
    let account = backend
        .runtime_handle()
        .block_on(backend.account(&session.user_id))
        .ok();
    match account.and_then(|account| account.email) {
        Some(email) => eprintln!("Signed in as {email}."),
        None => eprintln!("Signed in."),
    }
    eprintln!("`maple-agent acp` and the desktop app will use this sign-in.");
    Ok(())
}

/// `maple-agent usage`: fetch the signed-in account's billing status and
/// render a terminal summary or JSON snapshot.
fn run_usage(json: bool) -> Result<(), String> {
    let backend = std::sync::Arc::new(AgentBackend::new(configured_api_url(), String::new())?);
    let result = (|| {
        require_open_cli(&backend)?;
        let Some(user_id) = backend.saved_user_id() else {
            return Err(
                "Maple is not signed in. Run `maple-agent login` or sign in through the desktop app."
                    .into(),
            );
        };
        let (status_result, account_result) = backend.runtime_handle().block_on(async {
            tokio::join!(backend.billing_status(&user_id), backend.account(&user_id))
        });
        let status = status_result?;
        let email = account_result.ok().and_then(|account| account.email);
        let usage =
            usage_cli::UsageOutput::from_status(&user_id, email, &status, chrono::Utc::now());
        let mut stdout = std::io::stdout().lock();
        if json {
            usage_cli::write_json(&mut stdout, &usage)
        } else {
            usage_cli::write_human(&mut stdout, &usage, chrono::Local::now())
        }
    })();
    let _ = backend.runtime_handle().block_on(backend.detach());
    result
}

/// `maple-agent logout`: the desktop's Sign out from a terminal. Account-scoped
/// local data and remote pairings stay for the next sign-in to that account.
fn run_logout() -> Result<(), String> {
    let backend = AgentBackend::new(configured_api_url(), String::new())?;
    require_open_cli(&backend)?;
    let Some(user_id) = backend.saved_user_id() else {
        eprintln!("Maple is not signed in.");
        return Ok(());
    };
    // The desktop's Sign out sequence: stop the account's runtime, then
    // report the sign-out and remove the saved session.
    backend.runtime_handle().block_on(async {
        backend.stop_runtime(&user_id).await?;
        backend.logout_and_clear(&user_id).await
    })?;
    log::info!("signed out account {user_id} from the command line");
    eprintln!("Signed out. Run `maple-agent login` to sign in again.");
    Ok(())
}

fn require_open_cli(backend: &AgentBackend) -> Result<(), String> {
    let status: serde_json::Value = backend
        .runtime_handle()
        .block_on(backend.local_control("store_status", ()))?;
    let state: maple_agent::store::StoreState =
        serde_json::from_value(status.get("state").cloned().ok_or("Invalid store status")?)
            .map_err(|_| "Invalid store status")?;
    match state {
        maple_agent::store::StoreState::Open => Ok(()),
        maple_agent::store::StoreState::Locked => {
            Err("Maple is locked. Open Maple or run `maple-agent unlock`, then try again.".into())
        }
        maple_agent::store::StoreState::NeedsSetup => {
            Err("Maple needs local store setup. Open Maple to continue.".into())
        }
        maple_agent::store::StoreState::Refused { reason } => Err(reason.message().into()),
        _ => Err("Maple local data is not ready. Open Maple and try again.".into()),
    }
}

fn run_python_check() -> Result<String, String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("Failed to start the check: {error}"))?;
    runtime.block_on(maple_agent::agent::check_bundled_python(
        &backend::store_paths(),
    ))
}

fn run_unlock() -> Result<(), String> {
    #[derive(serde::Serialize)]
    struct Unlock<'a> {
        password: &'a str,
    }
    let backend = std::sync::Arc::new(AgentBackend::new(configured_api_url(), String::new())?);
    let password = zeroize::Zeroizing::new(
        rpassword::prompt_password("Maple unlock password: ")
            .map_err(|_| "Could not read the unlock password")?,
    );
    let result: serde_json::Value = backend.runtime_handle().block_on(backend.local_control(
        "unlock",
        Unlock {
            password: &password,
        },
    ))?;
    if result
        .get("used_previous_password")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
    {
        eprintln!("That was your previous unlock password. Your current password is still active.");
    } else {
        eprintln!("Maple is unlocked.");
    }
    backend
        .runtime_handle()
        .block_on(backend.detach())
        .map_err(|_| "Could not detach from Maple")?;
    Ok(())
}

/// One trimmed line from the terminal, with `prompt` shown first.
fn prompt_line(prompt: &str) -> Result<String, String> {
    use std::io::{BufRead, Write};
    eprint!("{prompt}");
    std::io::stderr().flush().ok();
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|error| format!("Could not read from the terminal: {error}"))?;
    let line = line.trim().to_string();
    if line.is_empty() {
        return Err("No input; nothing was changed.".to_string());
    }
    Ok(line)
}

/// Log to stderr and to the new `store-v1/logs/maple-agent.log` so a freeze or
/// crash leaves evidence on disk. `RUST_LOG` still controls the level;
/// the default is `info`. Panics are logged as well.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LogOutput {
    /// Log file plus stderr, with `RUST_LOG` honored. The desktop default.
    FileAndStderr,
    /// Log file only, with the default filter. For stdio protocol modes
    /// and the login prompt, whose terminal must stay clean.
    FileOnly,
}

fn startup_role(mode: Option<&Mode>) -> &'static str {
    match mode {
        None => "desktop",
        Some(Mode::Host { command }) => match command {
            HostCommand::Serve => "host",
            HostCommand::Stop => "host-stop",
            HostCommand::AuthorizeManaged(_) => "host-authorize-managed",
        },
        Some(Mode::Remote { .. }) => "remote",
        Some(Mode::Acp { .. }) => "acp",
        Some(Mode::Proxy(_)) => "proxy",
        Some(Mode::Login(_)) => "login",
        Some(Mode::Logout) => "logout",
        Some(Mode::Unlock) => "unlock",
        Some(Mode::Usage { .. }) => "usage",
        Some(Mode::PythonCheck) => "python-check",
    }
}

fn home_relative_log_path(path: &std::path::Path, home: Option<&std::path::Path>) -> String {
    let Some(relative) = home.and_then(|home| path.strip_prefix(home).ok()) else {
        return path.display().to_string();
    };
    let home = if cfg!(windows) { "%USERPROFILE%" } else { "~" };
    format!("{home}{}{}", std::path::MAIN_SEPARATOR, relative.display())
}

fn format_startup_log(
    version: &str,
    role: &str,
    pid: u32,
    os: &str,
    log_file: &std::path::Path,
    home: Option<&std::path::Path>,
) -> String {
    let log_display = home_relative_log_path(log_file, home);
    format!("maple-agent {version} ({role}, pid={pid}) starting on {os}; log file: {log_display}")
}

fn init_logging(output: LogOutput, role: &'static str) {
    let paths = backend::store_paths();
    let log_file = paths.log_file();
    let file = paths
        .prepare_control_root()
        .and_then(|paths| paths.open_log())
        .ok();
    const DEFAULT_FILTER: &str =
        "info,iroh=warn,iroh_relay=warn,noq=warn,noq_proto=warn,netwatch=warn,tracing::span=warn";
    let mut builder = match output {
        LogOutput::FileAndStderr => env_logger::Builder::from_env(
            env_logger::Env::default().default_filter_or(DEFAULT_FILTER),
        ),
        LogOutput::FileOnly => {
            let mut builder = env_logger::Builder::new();
            builder.parse_filters(DEFAULT_FILTER);
            builder
        }
    };
    let stderr = output == LogOutput::FileAndStderr;
    if let Some(file) = file {
        builder.target(env_logger::Target::Pipe(Box::new(TeeWriter {
            file: std::io::BufWriter::with_capacity(16 * 1024, file),
            stderr: stderr.then(std::io::stderr),
        })));
    }
    builder.init();
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("panic: {info}");
        default_hook(info);
    }));
    log::info!(
        "{}",
        format_startup_log(
            env!("CARGO_PKG_VERSION"),
            role,
            std::process::id(),
            &system_info::os_description(),
            &log_file,
            dirs::home_dir().as_deref(),
        )
    );
}

/// Buffered file sink plus stderr. Warnings and errors flush the file at
/// once so a crash still leaves them on disk; info lines are batched.
struct TeeWriter {
    file: std::io::BufWriter<std::fs::File>,
    stderr: Option<std::io::Stderr>,
}

impl std::io::Write for TeeWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _ = self.file.write_all(buf);
        let urgent = buf.windows(4).any(|w| w == b"WARN" || w == b"ERRO");
        if urgent || buf.windows(5).any(|w| w == b"panic") {
            let _ = self.file.flush();
        }
        if let Some(stderr) = &mut self.stderr {
            stderr.write_all(buf)?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let _ = self.file.flush();
        match &mut self.stderr {
            Some(stderr) => stderr.flush(),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Cli, HostCommand, LoginArgs, Mode};
    use clap::Parser;

    fn parse(args: &[&str]) -> Result<Option<Mode>, clap::Error> {
        super::parse_cli(std::iter::once("maple-agent").chain(args.iter().copied()))
            .map(|cli| cli.mode)
    }

    #[test]
    fn remote_output_renders_byte_arrays_as_hex() {
        let value = serde_json::json!({
            "peers": {
                "ab".repeat(32): {
                    "name": "other",
                    "grant": [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
                    "controls_this_computer": true,
                    "can_connect": true,
                    "host_grant": [255, 254, 253, 252, 251, 250, 249, 248, 247, 246, 245, 244, 243, 242, 241, 240],
                    "pending_confirmation": null
                }
            }
        });
        let rendered = super::display_byte_arrays_as_hex(value);
        let peers = &rendered["peers"];
        let peer = &peers[peers.as_object().unwrap().keys().next().unwrap()];
        assert_eq!(peer["grant"], "000102030405060708090a0b0c0d0e0f");
        assert_eq!(peer["host_grant"], "fffefdfcfbfaf9f8f7f6f5f4f3f2f1f0");
        assert_eq!(peer["pending_confirmation"], serde_json::Value::Null);
        assert_eq!(peer["controls_this_computer"], true);
    }

    #[test]
    fn remote_output_leaves_non_byte_arrays_alone() {
        let value = serde_json::json!({
            "grant": [1, 2, 3],
            "attempted_windows": [[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]],
            "note": "grant is not a string"
        });
        let rendered = super::display_byte_arrays_as_hex(value);
        assert_eq!(rendered["grant"], serde_json::json!([1, 2, 3]));
        // Not a byte-array key: untouched even though it nests 16 ints.
        assert_eq!(
            rendered["attempted_windows"][0].as_array().map(Vec::len),
            Some(16)
        );
        assert_eq!(rendered["note"], "grant is not a string");
    }

    #[test]
    fn remote_output_is_silent_for_successful_acknowledgements() {
        let mut output = Vec::new();
        super::write_remote_output(&mut output, &serde_json::Value::Null).unwrap();
        assert!(output.is_empty());
    }

    #[test]
    fn remote_output_preserves_json_data_and_trailing_newline() {
        for value in [
            serde_json::json!({"enabled": true, "ready": false, "error": null}),
            serde_json::json!([]),
            serde_json::json!([{"endpoint": "test-endpoint"}]),
            serde_json::json!({"code": "TEST-CODE"}),
        ] {
            let mut output = Vec::new();
            super::write_remote_output(&mut output, &value).unwrap();
            assert_eq!(
                String::from_utf8(output).unwrap(),
                format!("{}\n", serde_json::to_string_pretty(&value).unwrap())
            );
        }
    }

    #[test]
    fn remote_output_reports_write_errors() {
        let error = super::write_remote_output(
            &mut std::io::Cursor::new(&mut [][..]),
            &serde_json::json!([]),
        )
        .unwrap_err();
        assert_eq!(error, "Could not write remote response");
    }

    #[test]
    fn host_error_summaries_include_only_fixed_guidance() {
        let private = "https://fake-user:fake-password@example.invalid/private?token=fake-token account=fake-account";
        for error in [
            format!("failed to build the billing HTTP client: builder error: {private}"),
            "builder error".to_string(),
            format!("no root certificates found: {private}"),
            format!("No CA certificates were loaded from the system: {private}"),
        ] {
            assert_eq!(
                super::host_error_summary(&error),
                "HTTP client initialization failed; check OS CA certificates and TLS trust configuration."
            );
        }
        for error in [
            format!("Cannot open host lock: /private/fake-account: {private}"),
            format!("Cannot acquire Maple host ownership: {private}"),
        ] {
            assert_eq!(
                super::host_error_summary(&error),
                "Host profile lock is unavailable; check profile storage permissions and existing host processes."
            );
        }
        assert_eq!(
            super::host_error_summary(private),
            "Host operation failed; check profile configuration and runtime dependencies."
        );
    }

    #[test]
    fn host_error_exit_leaves_sanitized_log_after_process_exit() {
        const CHILD_OPERATION: &str = "MAPLE_TEST_HOST_ERROR_LOG_CHILD";
        if let Ok(operation) = std::env::var(CHILD_OPERATION) {
            let command = match operation.as_str() {
                "serve" => HostCommand::Serve,
                "stop" => HostCommand::Stop,
                _ => panic!("invalid child operation"),
            };
            super::init_logging(
                super::LogOutput::FileOnly,
                match &command {
                    HostCommand::Serve => "host",
                    HostCommand::Stop => "host-stop",
                    HostCommand::AuthorizeManaged(_) => "host-authorize-managed",
                },
            );
            super::exit_host_error(
                &command,
                "failed to build the billing HTTP client: builder error: https://fake-user:fake-password@example.invalid/private?token=fake-token account=fake-account",
            );
        }

        for operation in ["serve", "stop"] {
            let root = tempfile::tempdir().unwrap();
            let data = root.path().join("data");
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::host_error_exit_leaves_sanitized_log_after_process_exit",
                ])
                .env(CHILD_OPERATION, operation)
                .env("XDG_CONFIG_HOME", root.path().join("config"))
                .env("XDG_DATA_HOME", &data)
                .env("RUST_LOG", "off")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(1));
            let log = std::fs::read_to_string(
                data.join(crate::profile::DATA_NAMESPACE)
                    .join("store-v1/logs/maple-agent.log"),
            )
            .unwrap();
            assert!(log.contains("ERROR"));
            assert!(log.contains(&format!("Maple host {operation} failed:")));
            assert!(log.contains("check OS CA certificates and TLS trust configuration"));
            for private in [
                "https://",
                "fake-user",
                "fake-password",
                "example.invalid",
                "?token=",
                "fake-token",
                "fake-account",
            ] {
                assert!(!log.contains(private), "private input reached the log");
            }
        }
    }

    #[test]
    fn build_info_is_a_standalone_exit_mode() {
        let cli = Cli::try_parse_from(["maple-agent", "--build-info"]).unwrap();
        assert!(cli.build_info);
        assert!(cli.mode.is_none());
        assert!(parse(&["--build-info", "login"]).is_err());
        assert!(parse(&["--build-info", "some/file.txt"]).is_err());
    }

    #[test]
    fn login_takes_an_optional_email_and_never_a_password() {
        assert_eq!(
            parse(&["login"]).unwrap(),
            Some(Mode::Login(LoginArgs::default()))
        );
        assert_eq!(
            parse(&["login", "--email", "a@b.c"]).unwrap(),
            Some(Mode::Login(LoginArgs {
                email: Some("a@b.c".into()),
                account_id: None,
            }))
        );
        assert_eq!(
            parse(&["login", "--account-id", "id"]).unwrap(),
            Some(Mode::Login(LoginArgs {
                email: None,
                account_id: Some("id".into()),
            }))
        );
        assert!(parse(&["login", "--email", "a@b.c", "--account-id", "id"]).is_err());
        assert!(parse(&["login", "--password", "x"]).is_err());
    }

    #[test]
    fn logout_takes_no_arguments() {
        assert_eq!(parse(&["logout"]).unwrap(), Some(Mode::Logout));
        assert!(parse(&["logout", "--email", "a@b.c"]).is_err());
        assert!(parse(&["logout", "extra"]).is_err());
    }

    #[test]
    fn usage_takes_an_optional_json_flag() {
        assert_eq!(
            parse(&["usage"]).unwrap(),
            Some(Mode::Usage { json: false })
        );
        assert_eq!(
            parse(&["usage", "--json"]).unwrap(),
            Some(Mode::Usage { json: true })
        );
        assert!(parse(&["usage", "--unknown"]).is_err());
        assert!(parse(&["usage", "extra"]).is_err());
    }

    #[test]
    fn version_flags_print_the_package_version() {
        let expected = format!(
            "maple-agent {} ({})",
            env!("CARGO_PKG_VERSION"),
            option_env!("MAPLE_GIT_HASH").unwrap_or("unknown")
        );
        for flag in ["--version", "-V"] {
            let error = parse(&[flag]).expect_err("version exits early");
            assert_eq!(error.kind(), clap::error::ErrorKind::DisplayVersion);
            assert_eq!(error.to_string().trim(), expected);
        }
    }

    #[test]
    fn acp_subcommand_keeps_precedence_over_following_flags() {
        assert!(matches!(parse(&["acp"]), Ok(Some(Mode::Acp { .. }))));
        assert_eq!(parse(&["python-check"]).unwrap(), Some(Mode::PythonCheck));
        assert!(matches!(
            parse(&["acp", "--version"]),
            Ok(Some(Mode::Acp { .. }))
        ));
    }

    #[cfg(feature = "acp")]
    #[test]
    fn acp_terminal_sign_in_appends_login_to_the_client_command() {
        for (args, login) in [
            (&["acp"][..], false),
            (&["acp", "--login"], true),
            (&["acp", "--client-flag", "--login"], true),
            (&["acp", "--login", "--client-flag"], false),
        ] {
            let Ok(Some(Mode::Acp { client_args })) = parse(args) else {
                panic!("{args:?} must stay an ACP command");
            };
            assert_eq!(super::is_acp_login(&client_args), login, "{args:?}");
        }
    }

    #[test]
    fn proxy_flags_parse_with_defaults() {
        let Ok(Some(Mode::Proxy(args))) = parse(&["proxy"]) else {
            panic!("proxy without flags must parse");
        };
        assert_eq!(args.host, "127.0.0.1");
        assert_eq!(args.port, 8080);
        assert!(!args.cors);

        let Ok(Some(Mode::Proxy(args))) =
            parse(&["proxy", "--host", "0.0.0.0", "--port", "9999", "--cors"])
        else {
            panic!("proxy flags must parse");
        };
        assert_eq!(
            (args.host.as_str(), args.port, args.cors),
            ("0.0.0.0", 9999, true)
        );

        assert!(parse(&["proxy", "--port", "x"]).is_err());
        assert!(parse(&["proxy", "--bogus"]).is_err());
        let Ok(Some(Mode::Proxy(args))) = parse(&["proxy", "--cors", "--api-key", "k"]) else {
            panic!("clap accepts the pair; validate rejects it");
        };
        assert!(args.validate().is_err());
        let Ok(Some(Mode::Proxy(args))) = parse(&["proxy", "--api-key", "k"]) else {
            panic!("key alone must parse");
        };
        assert!(args.validate().is_ok());
    }

    #[test]
    fn no_arguments_start_the_desktop_app() {
        assert!(matches!(parse(&[]), Ok(None)));
    }

    #[test]
    fn unknown_arguments_are_errors_not_desktop_startup() {
        use clap::error::ErrorKind;
        for (args, kind) in [
            (vec!["frobnicate"], ErrorKind::InvalidSubcommand),
            (vec!["begin-pairing"], ErrorKind::InvalidSubcommand),
            (vec!["some/file.txt"], ErrorKind::InvalidSubcommand),
            (
                vec!["file:///home/user/notes"],
                ErrorKind::InvalidSubcommand,
            ),
            (vec!["--unknown"], ErrorKind::UnknownArgument),
        ] {
            let error = parse(&args).expect_err("unknown input must not parse");
            assert_eq!(error.kind(), kind, "{args:?}");
            assert_eq!(error.exit_code(), 2);
        }
    }

    #[test]
    fn an_unknown_word_naming_a_nested_command_gets_its_full_path() {
        let tip = |word: &str| {
            let rendered = parse(&[word]).expect_err("unknown").to_string();
            rendered
                .lines()
                .find_map(|line| line.trim().strip_prefix("tip: ").map(str::to_owned))
        };
        assert_eq!(
            tip("begin-pairing").as_deref(),
            Some("did you mean 'maple-agent remote begin-pairing'?")
        );
        assert_eq!(
            tip("stop").as_deref(),
            Some("did you mean 'maple-agent host stop'?")
        );
        // Hidden commands are not suggested, and nothing is invented.
        assert_eq!(tip("serve"), None);
        assert_eq!(tip("frobnicate"), None);
        // Clap's own suggestion for a top-level typo is kept.
        assert!(tip("remot").is_some_and(|tip| tip.contains("'remote'")));
    }

    /// Only `main` registers this binary as the store checker. Copies of the
    /// test harness cannot answer the checker flag and outlived their tests
    /// (issue 1698). A 1 ms budget cannot fit a launch, so a launch would
    /// report `Budget` rather than `CheckerUnavailable`.
    #[test]
    fn test_harness_never_launches_itself_as_the_store_checker() {
        use maple_agent::store::integrity::{
            CheckIncomplete, IntegrityCancellation, IntegrityKind, IntegrityOutcome,
        };
        let root = tempfile::tempdir().unwrap();
        let store =
            maple_agent::store::Store::open(maple_agent::store::StorePaths::new(root.path()))
                .unwrap();
        let report = store
            .check_integrity(
                IntegrityKind::Full,
                std::time::Duration::from_millis(1),
                &IntegrityCancellation::default(),
            )
            .unwrap();
        assert_eq!(
            report.outcome,
            IntegrityOutcome::Partial {
                reason: CheckIncomplete::CheckerUnavailable
            }
        );
    }

    #[test]
    fn startup_role_and_log_format_distinguish_process_modes() {
        assert_eq!(super::startup_role(None), "desktop");
        assert_eq!(
            super::startup_role(Some(&Mode::Host {
                command: HostCommand::Serve,
            })),
            "host"
        );
        assert_eq!(
            super::startup_role(Some(&Mode::Host {
                command: HostCommand::Stop,
            })),
            "host-stop"
        );
        assert_eq!(
            super::startup_role(Some(&Mode::Acp {
                client_args: Vec::new(),
            })),
            "acp"
        );
        assert_eq!(
            super::startup_role(Some(&Mode::Proxy(super::ProxyArgs {
                host: "127.0.0.1".into(),
                port: 8080,
                api_key: None,
                cors: false,
            }))),
            "proxy"
        );
        assert_eq!(
            super::startup_role(Some(&Mode::Login(LoginArgs::default()))),
            "login"
        );
        assert_eq!(super::startup_role(Some(&Mode::Logout)), "logout");
        assert_eq!(super::startup_role(Some(&Mode::Unlock)), "unlock");
        assert_eq!(
            super::startup_role(Some(&Mode::Usage { json: false })),
            "usage"
        );
        assert_eq!(
            super::startup_role(Some(&Mode::PythonCheck)),
            "python-check"
        );
        let home = std::path::PathBuf::from("/home/alice");
        let log_file = home.join(".local/share/maple-agent-prod/store-v1/logs/maple-agent.log");
        let desktop_line = super::format_startup_log(
            "0.0.33",
            "desktop",
            4242,
            "Linux Mint 22",
            &log_file,
            Some(&home),
        );
        let expected_prefix = if cfg!(windows) { "%USERPROFILE%" } else { "~" };
        let expected_log = format!(
            "{expected_prefix}{}.local/share/maple-agent-prod/store-v1/logs/maple-agent.log",
            std::path::MAIN_SEPARATOR
        );
        assert_eq!(
            desktop_line,
            format!(
                "maple-agent 0.0.33 (desktop, pid=4242) starting on Linux Mint 22; log file: {expected_log}"
            )
        );
        assert!(!desktop_line.contains("alice"));
        assert_eq!(
            super::format_startup_log(
                "0.0.33",
                "host",
                4243,
                "Linux Mint 22",
                &log_file,
                Some(&home),
            ),
            format!(
                "maple-agent 0.0.33 (host, pid=4243) starting on Linux Mint 22; log file: {expected_log}"
            )
        );
    }

    #[test]
    fn rustls_default_provider_prefers_post_quantum_key_exchange() {
        let provider = rustls::crypto::aws_lc_rs::default_provider();
        assert_eq!(
            provider.kx_groups.first().map(|group| group.name()),
            Some(rustls::NamedGroup::X25519MLKEM768)
        );
        assert!(
            provider
                .kx_groups
                .iter()
                .any(|group| group.name() == rustls::NamedGroup::X25519)
        );
    }
}
