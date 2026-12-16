#[cfg(feature = "cli")]
use clap::{builder::TypedValueParser, error::ErrorKind, Arg, Command, CommandFactory, Parser};
use maple_sdk::{ClientApp, Pcr0Environment, TransportV2CacheNamespaceRoot};
use serde::Serialize;
#[cfg(feature = "cli")]
use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
};
use std::{fmt, net::SocketAddr, time::Duration};

pub const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 300;
// Leave room for the backend's 300s provider-idle error to reach the client.
pub const DEFAULT_STREAM_IDLE_TIMEOUT_SECS: u64 = 360;

#[derive(Clone)]
#[cfg_attr(feature = "cli", derive(Parser))]
#[cfg_attr(feature = "cli", command(name = "maple-proxy"))]
#[cfg_attr(
    feature = "cli",
    command(about = "Lightweight OpenAI-compatible proxy server for Maple/OpenSecret")
)]
#[cfg_attr(feature = "cli", command(version))]
pub struct Config {
    /// Application attribution for encrypted inference requests.
    ///
    /// The standalone CLI identifies itself as Proxy. Library hosts should set
    /// their own application with `with_client_app`; `Config::new` leaves it
    /// unspecified rather than attributing every embedded relay to Proxy.
    #[cfg_attr(feature = "cli", arg(skip = Some(ClientApp::Proxy)))]
    pub client_app: Option<ClientApp>,

    /// Host to bind the server to
    #[cfg_attr(
        feature = "cli",
        arg(long, env = "MAPLE_HOST", default_value = "127.0.0.1")
    )]
    pub host: String,

    /// Port to bind the server to
    #[cfg_attr(
        feature = "cli",
        arg(short, long, env = "MAPLE_PORT", default_value = "8080")
    )]
    pub port: u16,

    /// OpenSecret/Maple backend URL
    #[cfg_attr(
        feature = "cli",
        arg(
            long,
            env = "MAPLE_BACKEND_URL",
            default_value = "https://enclave.trymaple.ai"
        )
    )]
    pub backend_url: String,

    /// PCR0 trust-root environment for backend attestation
    #[cfg_attr(
        feature = "cli",
        arg(
            long,
            env = "MAPLE_PCR0_ENVIRONMENT",
            default_value = "production",
            value_parser = parse_pcr0_environment
        )
    )]
    pub pcr0_environment: Pcr0Environment,

    /// Default API key for Maple/OpenSecret (can be overridden by client Authorization header)
    #[cfg_attr(
        feature = "cli",
        arg(
            long,
            env = "MAPLE_API_KEY",
            hide_env_values = true,
            value_parser = RedactedStringValueParser
        )
    )]
    pub default_api_key: Option<String>,

    /// Stable client secret used to namespace provider cache entries.
    ///
    /// This must be a canonical padded base64 encoding of exactly 32 bytes.
    /// When omitted, the proxy generates a process-lifetime value and cache
    /// continuity is lost when the process restarts.
    #[cfg_attr(
        feature = "cli",
        arg(
            long,
            env = "MAPLE_CACHE_NAMESPACE_ROOT",
            hide_env_values = true,
            value_parser = CacheNamespaceRootValueParser
        )
    )]
    pub cache_namespace_root: Option<TransportV2CacheNamespaceRoot>,

    /// Enable debug logging
    #[cfg_attr(feature = "cli", arg(short, long, env = "MAPLE_DEBUG"))]
    pub debug: bool,

    /// Enable CORS for all origins (useful for web clients)
    #[cfg_attr(feature = "cli", arg(long, env = "MAPLE_ENABLE_CORS"))]
    pub enable_cors: bool,

    /// Timeout for backend request setup and non-streaming responses, in seconds
    #[cfg_attr(
        feature = "cli",
        arg(
            long,
            env = "MAPLE_REQUEST_TIMEOUT_SECS",
            default_value_t = DEFAULT_REQUEST_TIMEOUT_SECS,
            value_parser = clap::value_parser!(u64).range(1..)
        )
    )]
    pub request_timeout_secs: u64,

    /// Maximum time to wait between streaming response chunks, in seconds
    #[cfg_attr(
        feature = "cli",
        arg(
            long,
            env = "MAPLE_STREAM_IDLE_TIMEOUT_SECS",
            default_value_t = DEFAULT_STREAM_IDLE_TIMEOUT_SECS,
            value_parser = clap::value_parser!(u64).range(1..)
        )
    )]
    pub stream_idle_timeout_secs: u64,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            client_app,
            host,
            port,
            backend_url,
            pcr0_environment,
            default_api_key,
            cache_namespace_root,
            debug,
            enable_cors,
            request_timeout_secs,
            stream_idle_timeout_secs,
        } = self;

        f.debug_struct("Config")
            .field("client_app", client_app)
            .field("host", host)
            .field("port", port)
            .field("backend_url", backend_url)
            .field("pcr0_environment", pcr0_environment)
            .field(
                "default_api_key",
                &default_api_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("cache_namespace_root", cache_namespace_root)
            .field("debug", debug)
            .field("enable_cors", enable_cors)
            .field("request_timeout_secs", request_timeout_secs)
            .field("stream_idle_timeout_secs", stream_idle_timeout_secs)
            .finish()
    }
}

impl Config {
    pub fn socket_addr(&self) -> anyhow::Result<SocketAddr> {
        let addr = format!("{}:{}", self.host, self.port);
        addr.parse()
            .map_err(|e| anyhow::anyhow!("Invalid socket address '{}': {}", addr, e))
    }

    #[cfg(feature = "cli")]
    pub fn load() -> Self {
        // Load from .env file if it exists
        let _ = dotenvy::dotenv();

        Self::parse_cli()
    }

    /// Parse CLI arguments while keeping option-looking secret values routed
    /// through the redacting value parsers instead of Clap's unexpected-arg
    /// diagnostics.
    #[cfg(feature = "cli")]
    pub fn parse_cli() -> Self {
        Self::try_parse_cli_from(std::env::args_os()).unwrap_or_else(|error| error.exit())
    }

    /// Fallible counterpart to [`Config::parse_cli`] for explicit argv slices.
    #[cfg(feature = "cli")]
    pub fn try_parse_cli_from<I, T>(args: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString>,
    {
        Self::try_parse_from(normalize_secret_cli_args(args))
    }

    /// Create a new Config programmatically (for library usage)
    pub fn new(host: String, port: u16, backend_url: String) -> Self {
        Self {
            client_app: None,
            host,
            port,
            backend_url,
            pcr0_environment: Pcr0Environment::Production,
            default_api_key: None,
            cache_namespace_root: None,
            debug: false,
            enable_cors: false,
            request_timeout_secs: DEFAULT_REQUEST_TIMEOUT_SECS,
            stream_idle_timeout_secs: DEFAULT_STREAM_IDLE_TIMEOUT_SECS,
        }
    }

    pub fn request_timeout(&self) -> Duration {
        Duration::from_secs(self.request_timeout_secs)
    }

    pub fn stream_idle_timeout(&self) -> Duration {
        Duration::from_secs(self.stream_idle_timeout_secs)
    }

    /// Attribute requests to the application embedding this relay.
    ///
    /// This metadata is independent of the per-request API key and does not
    /// affect authentication, model routing, or pricing.
    pub fn with_client_app(mut self, client_app: ClientApp) -> Self {
        self.client_app = Some(client_app);
        self
    }

    /// Builder-style method to select the backend PCR0 trust-root environment
    pub fn with_pcr0_environment(mut self, pcr0_environment: Pcr0Environment) -> Self {
        self.pcr0_environment = pcr0_environment;
        self
    }

    /// Builder-style method to set the API key
    pub fn with_api_key(mut self, api_key: String) -> Self {
        self.default_api_key = Some(api_key);
        self
    }

    /// Builder-style method to use a stable provider-cache namespace root.
    pub fn with_cache_namespace_root(
        mut self,
        cache_namespace_root: TransportV2CacheNamespaceRoot,
    ) -> Self {
        self.cache_namespace_root = Some(cache_namespace_root);
        self
    }

    /// Builder-style method to enable debug mode
    pub fn with_debug(mut self, debug: bool) -> Self {
        self.debug = debug;
        self
    }

    /// Builder-style method to enable CORS
    pub fn with_cors(mut self, enable_cors: bool) -> Self {
        self.enable_cors = enable_cors;
        self
    }

    /// Builder-style method to set the backend request timeout
    pub fn with_request_timeout_secs(mut self, request_timeout_secs: u64) -> Self {
        self.request_timeout_secs = request_timeout_secs;
        self
    }

    /// Builder-style method to set the streaming idle timeout
    pub fn with_stream_idle_timeout_secs(mut self, stream_idle_timeout_secs: u64) -> Self {
        self.stream_idle_timeout_secs = stream_idle_timeout_secs;
        self
    }
}

#[cfg(feature = "cli")]
fn parse_pcr0_environment(value: &str) -> Result<Pcr0Environment, String> {
    match value {
        "production" => Ok(Pcr0Environment::Production),
        "development" => Ok(Pcr0Environment::Development),
        _ => Err("PCR0 environment must be 'production' or 'development'".to_string()),
    }
}

#[cfg(feature = "cli")]
#[derive(Clone, Debug)]
struct RedactedStringValueParser;

#[cfg(feature = "cli")]
impl TypedValueParser for RedactedStringValueParser {
    type Value = String;

    fn parse_ref(
        &self,
        cmd: &Command,
        arg: Option<&Arg>,
        value: &OsStr,
    ) -> Result<Self::Value, clap::Error> {
        value.to_str().map(str::to_owned).ok_or_else(|| {
            redacted_secret_value_error(
                cmd,
                arg,
                ErrorKind::InvalidUtf8,
                "secret value must be valid UTF-8",
            )
        })
    }
}

#[cfg(feature = "cli")]
#[derive(Clone, Debug)]
struct CacheNamespaceRootValueParser;

#[cfg(feature = "cli")]
impl TypedValueParser for CacheNamespaceRootValueParser {
    type Value = TransportV2CacheNamespaceRoot;

    fn parse_ref(
        &self,
        cmd: &Command,
        arg: Option<&Arg>,
        value: &OsStr,
    ) -> Result<Self::Value, clap::Error> {
        let Some(value) = value.to_str() else {
            return Err(redacted_secret_value_error(
                cmd,
                arg,
                ErrorKind::InvalidUtf8,
                "cache namespace root must be canonical padded base64 for exactly 32 bytes",
            ));
        };

        TransportV2CacheNamespaceRoot::from_base64(value).map_err(|_| {
            redacted_secret_value_error(
                cmd,
                arg,
                ErrorKind::ValueValidation,
                "cache namespace root must be canonical padded base64 for exactly 32 bytes",
            )
        })
    }
}

#[cfg(feature = "cli")]
fn redacted_secret_value_error(
    cmd: &Command,
    arg: Option<&Arg>,
    kind: ErrorKind,
    reason: &str,
) -> clap::Error {
    let message = match arg {
        Some(arg) => format!("invalid value for '{arg}': {reason}"),
        None => reason.to_string(),
    };
    cmd.clone().error(kind, message)
}

#[cfg(feature = "cli")]
fn is_secret_cli_flag(arg: &OsStr) -> bool {
    arg == "--default-api-key" || arg == "--cache-namespace-root"
}

#[cfg(feature = "cli")]
fn should_fold_secret_value(
    next: &OsStr,
    known_longs: &HashSet<String>,
    known_shorts: &HashSet<char>,
) -> bool {
    let bytes = next.as_encoded_bytes();
    if !bytes.starts_with(b"-") || bytes == b"-" || bytes == b"--" {
        return false;
    }

    let Some(text) = next.to_str() else {
        // Non-UTF-8 token starting with `-`: fold into `--<flag>=<value>` so
        // Clap hands it to our redacting TypedValueParser instead of echoing
        // lossy bytes in an `unexpected argument` diagnostic.
        return true;
    };

    if let Some(rest) = text.strip_prefix("--") {
        let name = rest.split_once('=').map_or(rest, |(name, _)| name);
        return !known_longs.contains(name);
    }

    if let Some(rest) = text.strip_prefix('-') {
        // Preserve known short options (e.g. `-h`, `-V`, `-p`, `-d`, `-dp`).
        // Fold any other dash-prefixed token so Clap routes it to our
        // redacting parser instead of echoing it as an unexpected argument.
        return !rest.chars().all(|short| known_shorts.contains(&short));
    }

    false
}

#[cfg(feature = "cli")]
fn normalize_secret_cli_args<I, T>(args: I) -> Vec<OsString>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
{
    let mut cmd = <Config as CommandFactory>::command();
    cmd.build();

    let mut known_longs = HashSet::from(["help".to_string(), "version".to_string()]);
    let mut known_shorts = HashSet::from(['h', 'V']);
    for arg in cmd.get_arguments() {
        if let Some(long) = arg.get_long() {
            known_longs.insert(long.to_string());
        }
        if let Some(aliases) = arg.get_all_aliases() {
            known_longs.extend(aliases.into_iter().map(str::to_owned));
        }
        if let Some(short) = arg.get_short() {
            known_shorts.insert(short);
        }
        if let Some(short_aliases) = arg.get_all_short_aliases() {
            known_shorts.extend(short_aliases);
        }
    }

    let mut iter = args.into_iter().map(Into::into).peekable();
    let mut normalized = Vec::new();

    // Preserve argv[0] (program name) verbatim.
    if let Some(program) = iter.next() {
        normalized.push(program);
    }

    let mut end_of_options = false;
    while let Some(arg) = iter.next() {
        if end_of_options {
            normalized.push(arg);
            continue;
        }

        if arg == "--" {
            end_of_options = true;
            normalized.push(arg);
            continue;
        }

        if is_secret_cli_flag(&arg) {
            if let Some(next) = iter.peek() {
                if next == "--help" || next == "-h" {
                    let help_flag = iter.next().expect("peeked argument should exist");
                    return vec![normalized.swap_remove(0), help_flag];
                }
                if should_fold_secret_value(next, &known_longs, &known_shorts) {
                    let next = iter.next().expect("peeked argument should exist");
                    let mut combined = arg;
                    combined.push("=");
                    combined.push(next);
                    normalized.push(combined);
                    continue;
                }
            }
        }

        normalized.push(arg);
    }

    normalized
}

#[derive(Debug, Serialize)]
pub(crate) struct OpenAIError {
    error: OpenAIErrorDetails,
}

#[derive(Debug, Serialize)]
struct OpenAIErrorDetails {
    message: String,
    #[serde(rename = "type")]
    error_type: String,
    param: Option<String>,
    code: Option<String>,
}

impl OpenAIError {
    fn new(message: impl Into<String>, error_type: impl Into<String>) -> Self {
        Self {
            error: OpenAIErrorDetails {
                message: message.into(),
                error_type: error_type.into(),
                param: None,
                code: None,
            },
        }
    }

    pub(crate) fn authentication_error(message: impl Into<String>) -> Self {
        Self::new(message, "invalid_request_error")
    }

    pub(crate) fn server_error(message: impl Into<String>) -> Self {
        Self::new(message, "server_error")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "cli")]
    use clap::{error::ErrorKind, Parser};
    #[cfg(feature = "cli")]
    use std::sync::Mutex;

    #[cfg(feature = "cli")]
    static PCR0_ENVIRONMENT_LOCK: Mutex<()> = Mutex::new(());
    const CACHE_NAMESPACE_ROOT_BASE64: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

    #[cfg(feature = "cli")]
    fn with_pcr0_environment_env<T>(value: Option<&str>, run: impl FnOnce() -> T) -> T {
        let _guard = PCR0_ENVIRONMENT_LOCK.lock().unwrap();
        let previous = std::env::var_os("MAPLE_PCR0_ENVIRONMENT");

        match value {
            Some(value) => std::env::set_var("MAPLE_PCR0_ENVIRONMENT", value),
            None => std::env::remove_var("MAPLE_PCR0_ENVIRONMENT"),
        }

        let result = run();

        match previous {
            Some(previous) => std::env::set_var("MAPLE_PCR0_ENVIRONMENT", previous),
            None => std::env::remove_var("MAPLE_PCR0_ENVIRONMENT"),
        }

        result
    }

    #[test]
    fn config_new_uses_timeout_defaults() {
        let config = Config::new(
            "127.0.0.1".to_string(),
            8080,
            "https://enclave.trymaple.ai".to_string(),
        );

        assert_eq!(config.request_timeout_secs, DEFAULT_REQUEST_TIMEOUT_SECS);
        assert_eq!(config.pcr0_environment, Pcr0Environment::Production);
        assert!(config.cache_namespace_root.is_none());
        assert_eq!(config.client_app, None);
        assert_eq!(
            config.stream_idle_timeout_secs,
            DEFAULT_STREAM_IDLE_TIMEOUT_SECS
        );
        assert_eq!(
            config.request_timeout(),
            Duration::from_secs(DEFAULT_REQUEST_TIMEOUT_SECS)
        );
        assert_eq!(
            config.stream_idle_timeout(),
            Duration::from_secs(DEFAULT_STREAM_IDLE_TIMEOUT_SECS)
        );
    }

    #[test]
    fn library_hosts_can_select_their_app() {
        for host_app in [ClientApp::Chat, ClientApp::Work] {
            let embedded = Config::new("127.0.0.1".into(), 0, "http://localhost:3000".into())
                .with_client_app(host_app);
            assert_eq!(embedded.client_app, Some(host_app));
        }
    }

    #[cfg(feature = "cli")]
    #[test]
    fn standalone_cli_identifies_proxy() {
        let standalone = Config::try_parse_from(["maple-proxy"]).unwrap();
        assert_eq!(standalone.client_app, Some(ClientApp::Proxy));
    }

    #[cfg(feature = "cli")]
    #[test]
    fn pcr0_environment_defaults_to_production_for_cli() {
        let config =
            with_pcr0_environment_env(None, || Config::try_parse_from(["maple-proxy"]).unwrap());

        assert_eq!(config.pcr0_environment, Pcr0Environment::Production);
    }

    #[cfg(feature = "cli")]
    #[test]
    fn pcr0_environment_accepts_explicit_development_cli_value() {
        let config =
            Config::try_parse_from(["maple-proxy", "--pcr0-environment", "development"]).unwrap();

        assert_eq!(config.pcr0_environment, Pcr0Environment::Development);
    }

    #[test]
    fn pcr0_environment_builder_selects_development() {
        let config = Config::new(
            "127.0.0.1".to_string(),
            8080,
            "https://enclave.secretgpt.ai".to_string(),
        )
        .with_pcr0_environment(Pcr0Environment::Development);

        assert_eq!(config.pcr0_environment, Pcr0Environment::Development);
    }

    #[cfg(feature = "cli")]
    #[test]
    fn pcr0_environment_accepts_explicit_development_env_value() {
        let config = with_pcr0_environment_env(Some("development"), || {
            Config::try_parse_from(["maple-proxy"]).unwrap()
        });

        assert_eq!(config.pcr0_environment, Pcr0Environment::Development);
    }

    #[cfg(feature = "cli")]
    #[test]
    fn pcr0_environment_rejects_unknown_values() {
        let error =
            Config::try_parse_from(["maple-proxy", "--pcr0-environment", "staging"]).unwrap_err();

        assert_eq!(error.kind(), ErrorKind::ValueValidation);
    }

    #[cfg(feature = "cli")]
    #[test]
    fn cache_namespace_root_accepts_canonical_padded_base64() {
        let config = Config::try_parse_from([
            "maple-proxy",
            "--cache-namespace-root",
            CACHE_NAMESPACE_ROOT_BASE64,
        ])
        .unwrap();

        assert_eq!(
            config.cache_namespace_root.unwrap().to_base64(),
            CACHE_NAMESPACE_ROOT_BASE64
        );
    }

    #[cfg(feature = "cli")]
    #[test]
    fn cache_namespace_root_rejects_noncanonical_base64() {
        let unpadded = CACHE_NAMESPACE_ROOT_BASE64.trim_end_matches('=');
        let error = Config::try_parse_from(["maple-proxy", "--cache-namespace-root", unpadded])
            .unwrap_err();

        assert_eq!(error.kind(), ErrorKind::ValueValidation);
        assert!(
            !error.to_string().contains(unpadded),
            "validation error leaked rejected value: {error}"
        );
    }

    #[cfg(feature = "cli")]
    #[test]
    fn cache_namespace_root_validation_error_redacts_secret_value() {
        let secret = "synthetic-bad-cache-root-secret-value";
        let error =
            Config::try_parse_from(["maple-proxy", "--cache-namespace-root", secret]).unwrap_err();

        assert_eq!(error.kind(), ErrorKind::ValueValidation);
        let rendered = error.to_string();
        assert!(rendered.contains("canonical padded base64 for exactly 32 bytes"));
        assert!(!rendered.contains(secret));
    }

    #[cfg(feature = "cli")]
    #[test]
    fn try_parse_cli_from_handles_dash_prefixed_secrets_and_preserves_option_semantics() {
        for secret in [
            "--00000000000000000000000000000000000000000",
            "-00000000000000000000000000000000000000000",
            "-p-secret-value",
        ] {
            let error =
                Config::try_parse_cli_from(["maple-proxy", "--cache-namespace-root", secret])
                    .unwrap_err();
            assert_eq!(error.kind(), ErrorKind::ValueValidation);
            let rendered = error.to_string();
            assert!(rendered.contains("canonical padded base64 for exactly 32 bytes"));
            assert!(!rendered.contains(secret));

            let config =
                Config::try_parse_cli_from(["maple-proxy", "--default-api-key", secret]).unwrap();
            assert_eq!(config.default_api_key.as_deref(), Some(secret));
        }

        for flag in ["--cache-namespace-root", "--default-api-key"] {
            for help in ["--help", "-h"] {
                let error = Config::try_parse_cli_from(["maple-proxy", flag, help]).unwrap_err();
                assert_eq!(error.kind(), ErrorKind::DisplayHelp);
            }

            let missing_before_known =
                Config::try_parse_cli_from(["maple-proxy", flag, "--port", "3000"]).unwrap_err();
            assert_eq!(missing_before_known.kind(), ErrorKind::InvalidValue);

            let missing_at_end = Config::try_parse_cli_from(["maple-proxy", flag]).unwrap_err();
            assert_eq!(missing_at_end.kind(), ErrorKind::InvalidValue);
        }

        let after_double_dash =
            Config::try_parse_cli_from(["maple-proxy", "--", "--cache-namespace-root", "--0000"])
                .unwrap_err();
        assert_eq!(after_double_dash.kind(), ErrorKind::UnknownArgument);
    }

    #[test]
    fn cache_namespace_root_builder_preserves_the_root() {
        let root = TransportV2CacheNamespaceRoot::from_base64(CACHE_NAMESPACE_ROOT_BASE64).unwrap();
        let config = Config::new(
            "127.0.0.1".to_string(),
            8080,
            "https://enclave.trymaple.ai".to_string(),
        )
        .with_cache_namespace_root(root);

        assert_eq!(
            config.cache_namespace_root.unwrap().to_base64(),
            CACHE_NAMESPACE_ROOT_BASE64
        );
    }

    #[test]
    fn cache_namespace_root_is_redacted_from_config_debug_output() {
        let root = TransportV2CacheNamespaceRoot::from_base64(CACHE_NAMESPACE_ROOT_BASE64).unwrap();
        let config = Config::new(
            "127.0.0.1".to_string(),
            8080,
            "https://enclave.trymaple.ai".to_string(),
        )
        .with_cache_namespace_root(root);

        let debug = format!("{config:?}");
        assert!(!debug.contains(CACHE_NAMESPACE_ROOT_BASE64));
        assert!(debug.contains("[REDACTED]"));
    }

    #[test]
    fn default_api_key_is_redacted_from_config_debug_output() {
        let secret = "sk-test-synthetic-api-key-do-not-leak";
        let config = Config::new(
            "127.0.0.1".to_string(),
            8080,
            "https://enclave.trymaple.ai".to_string(),
        )
        .with_api_key(secret.to_string());

        let debug = format!("{config:?}");
        assert!(!debug.contains(secret));
        assert!(debug.contains("default_api_key: Some(\"[REDACTED]\")"));
    }

    #[test]
    fn timeout_builder_methods_override_defaults() {
        let config = Config::new(
            "127.0.0.1".to_string(),
            8080,
            "https://enclave.trymaple.ai".to_string(),
        )
        .with_request_timeout_secs(45)
        .with_stream_idle_timeout_secs(15);

        assert_eq!(config.request_timeout(), Duration::from_secs(45));
        assert_eq!(config.stream_idle_timeout(), Duration::from_secs(15));
    }

    #[cfg(feature = "cli")]
    #[test]
    fn timeout_cli_values_must_be_positive() {
        let request_timeout_error =
            Config::try_parse_from(["maple-proxy", "--request-timeout-secs", "0"]).unwrap_err();
        assert_eq!(request_timeout_error.kind(), ErrorKind::ValueValidation);

        let stream_idle_timeout_error =
            Config::try_parse_from(["maple-proxy", "--stream-idle-timeout-secs", "0"]).unwrap_err();
        assert_eq!(stream_idle_timeout_error.kind(), ErrorKind::ValueValidation);
    }
}
