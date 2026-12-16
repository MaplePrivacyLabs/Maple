#![cfg(feature = "cli")]

use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

const SYNTHETIC_API_KEY: &str = "sk-test-synthetic-api-key-do-not-leak";
const SYNTHETIC_CACHE_ROOT_VALID: &str = "QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUE=";
const SYNTHETIC_CACHE_ROOT_INVALID: &str = "synthetic-bad-cache-root-secret-value";
const SYNTHETIC_DOUBLE_DASH_SECRET: &str = "--00000000000000000000000000000000000000000";
const SYNTHETIC_SINGLE_DASH_SECRET: &str = "-00000000000000000000000000000000000000000";

static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        Self::new_in(&std::env::temp_dir(), std::process::id(), &TEMP_DIR_COUNTER)
    }

    fn new_in(base: &Path, pid: u32, counter: &AtomicU64) -> Self {
        loop {
            let id = counter.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!("maple-proxy-cli-secrets-test-{pid}-{id}"));
            match fs::create_dir(&path) {
                Ok(()) => return Self { path },
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!(
                    "temporary test directory '{}' should be created: {error}",
                    path.display()
                ),
            }
        }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn proxy_bin(workdir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_maple-proxy"));
    command
        .current_dir(workdir)
        .env_remove("MAPLE_API_KEY")
        .env_remove("MAPLE_CACHE_NAMESPACE_ROOT");
    command
}

#[test]
fn temp_dir_retries_on_collision_without_deleting_preexisting_directory() {
    let outer = TempDir::new();
    let colliding = outer.path().join("maple-proxy-cli-secrets-test-424242-0");
    fs::create_dir(&colliding).expect("colliding directory should be created");
    let sentinel = colliding.join("sentinel.txt");
    fs::write(&sentinel, "do-not-delete").expect("sentinel file should be written");

    let counter = AtomicU64::new(0);
    let created_path = {
        let created = TempDir::new_in(outer.path(), 424242, &counter);
        assert_ne!(created.path(), colliding.as_path());
        assert_eq!(
            created.path(),
            outer
                .path()
                .join("maple-proxy-cli-secrets-test-424242-1")
                .as_path()
        );
        created.path().to_path_buf()
    };

    assert!(
        !created_path.exists(),
        "owned TempDir should be removed on Drop"
    );
    assert!(
        colliding.exists() && sentinel.exists(),
        "pre-existing colliding directory must never be deleted"
    );
    assert_eq!(
        fs::read_to_string(&sentinel).expect("sentinel file should remain readable"),
        "do-not-delete"
    );
}

#[test]
fn help_hides_secret_env_values_while_documenting_env_var_names() {
    let workdir = TempDir::new();

    for flag in ["--help", "-h"] {
        let output = proxy_bin(workdir.path())
            .arg(flag)
            .env("MAPLE_API_KEY", SYNTHETIC_API_KEY)
            .env("MAPLE_CACHE_NAMESPACE_ROOT", SYNTHETIC_CACHE_ROOT_VALID)
            .output()
            .expect("maple-proxy binary should execute");

        assert!(
            output.status.success(),
            "expected {flag} to succeed, stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let combined = format!("{stdout}\n{stderr}");

        assert!(
            stdout.contains("[env: MAPLE_API_KEY]"),
            "{flag} output should still document MAPLE_API_KEY without printing its value:\n{stdout}"
        );
        assert!(
            stdout.contains("[env: MAPLE_CACHE_NAMESPACE_ROOT]"),
            "{flag} output should still document MAPLE_CACHE_NAMESPACE_ROOT without printing its value:\n{stdout}"
        );
        assert!(
            !combined.contains(SYNTHETIC_API_KEY),
            "{flag} output leaked MAPLE_API_KEY:\n{combined}"
        );
        assert!(
            !combined.contains(SYNTHETIC_CACHE_ROOT_VALID),
            "{flag} output leaked MAPLE_CACHE_NAMESPACE_ROOT:\n{combined}"
        );
    }
}

#[test]
fn invalid_cache_namespace_root_cli_flag_error_redacts_secret_value() {
    let workdir = TempDir::new();
    let inline_flag = format!("--cache-namespace-root={SYNTHETIC_CACHE_ROOT_INVALID}");

    for args in [
        vec!["--cache-namespace-root", SYNTHETIC_CACHE_ROOT_INVALID],
        vec![inline_flag.as_str()],
    ] {
        let output = proxy_bin(workdir.path())
            .args(&args)
            .output()
            .expect("maple-proxy binary should execute");

        assert!(
            !output.status.success(),
            "expected invalid cache namespace root to fail for args {args:?}"
        );

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let combined = format!("{stdout}\n{stderr}");

        assert!(
            stderr.contains("canonical padded base64 for exactly 32 bytes"),
            "expected helpful validation error in stderr, got:\n{stderr}"
        );
        assert!(
            !combined.contains(SYNTHETIC_CACHE_ROOT_INVALID),
            "validation error leaked rejected CLI cache namespace root:\n{combined}"
        );
    }
}

#[test]
fn dash_prefixed_cli_secrets_are_redacted_and_never_echoed() {
    let workdir = TempDir::new();

    for secret in [SYNTHETIC_DOUBLE_DASH_SECRET, SYNTHETIC_SINGLE_DASH_SECRET] {
        // Space-separated dash-prefixed cache namespace root must route into
        // the redacting parser instead of Clap's `unexpected argument` error.
        let cache_root_output = proxy_bin(workdir.path())
            .args(["--cache-namespace-root", secret])
            .output()
            .expect("maple-proxy binary should execute");

        assert!(
            !cache_root_output.status.success(),
            "expected invalid dash-prefixed cache namespace root to fail"
        );
        let cache_root_stderr = String::from_utf8_lossy(&cache_root_output.stderr);
        let cache_root_combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&cache_root_output.stdout),
            cache_root_stderr
        );
        assert!(
            cache_root_stderr.contains("canonical padded base64 for exactly 32 bytes"),
            "expected redacted validation error in stderr, got:\n{cache_root_stderr}"
        );
        assert!(
            !cache_root_combined.contains(secret),
            "dash-prefixed cache namespace root leaked in output:\n{cache_root_combined}"
        );

        // Space-separated dash-prefixed API key must never be rejected by Clap
        // with `unexpected argument '<secret>'` or echoed on stdout/stderr.
        // Force an immediate post-parse bind-address error so the binary exits
        // deterministically without starting a listener.
        let api_key_output = proxy_bin(workdir.path())
            .args(["--default-api-key", secret, "--host", "invalid-host"])
            .output()
            .expect("maple-proxy binary should execute");

        assert!(
            !api_key_output.status.success(),
            "expected invalid --host to exit non-zero after parsing dash-prefixed API key"
        );
        let api_key_stderr = String::from_utf8_lossy(&api_key_output.stderr);
        let api_key_combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&api_key_output.stdout),
            api_key_stderr
        );
        assert!(
            api_key_stderr.contains("Invalid socket address"),
            "expected CLI parsing to succeed and fail later on invalid host, got:\n{api_key_stderr}"
        );
        assert!(
            !api_key_combined.contains(secret),
            "dash-prefixed API key leaked in output:\n{api_key_combined}"
        );
    }
}

#[test]
fn secret_flags_preserve_help_and_missing_value_semantics() {
    let workdir = TempDir::new();

    for secret_flag in ["--cache-namespace-root", "--default-api-key"] {
        for help_flag in ["--help", "-h"] {
            let output = proxy_bin(workdir.path())
                .args([secret_flag, help_flag])
                .output()
                .expect("maple-proxy binary should execute");

            assert!(
                output.status.success(),
                "expected `{secret_flag} {help_flag}` to print help and exit 0, stderr: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                stdout.contains("Usage: maple-proxy"),
                "expected usage output for `{secret_flag} {help_flag}`, got:\n{stdout}"
            );
        }

        for args in [
            vec![secret_flag, "--port", "3000"],
            vec![secret_flag, "-p", "3000"],
            vec![secret_flag],
        ] {
            let output = proxy_bin(workdir.path())
                .args(&args)
                .output()
                .expect("maple-proxy binary should execute");

            assert!(
                !output.status.success(),
                "expected missing-value error for {args:?}"
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains("a value is required for") && stderr.contains(secret_flag),
                "expected Clap missing-value error for {args:?}, got:\n{stderr}"
            );
        }
    }
}

#[test]
fn invalid_cache_namespace_root_env_var_error_redacts_secret_value() {
    let workdir = TempDir::new();

    let output = proxy_bin(workdir.path())
        .env("MAPLE_CACHE_NAMESPACE_ROOT", SYNTHETIC_CACHE_ROOT_INVALID)
        .env("MAPLE_API_KEY", SYNTHETIC_API_KEY)
        .output()
        .expect("maple-proxy binary should execute");

    assert!(
        !output.status.success(),
        "expected invalid MAPLE_CACHE_NAMESPACE_ROOT env var to fail"
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{stdout}\n{stderr}");

    assert!(
        stderr.contains("canonical padded base64 for exactly 32 bytes"),
        "expected helpful validation error in stderr, got:\n{stderr}"
    );
    assert!(
        !combined.contains(SYNTHETIC_CACHE_ROOT_INVALID),
        "validation error leaked rejected MAPLE_CACHE_NAMESPACE_ROOT env value:\n{combined}"
    );
    assert!(
        !combined.contains(SYNTHETIC_API_KEY),
        "validation error leaked MAPLE_API_KEY env value:\n{combined}"
    );
}

#[test]
fn dotenv_loaded_secrets_are_redacted_in_help_and_validation_errors() {
    let workdir = TempDir::new();
    fs::write(
        workdir.path().join(".env"),
        format!(
            "MAPLE_API_KEY={SYNTHETIC_API_KEY}\nMAPLE_CACHE_NAMESPACE_ROOT={SYNTHETIC_CACHE_ROOT_INVALID}\n"
        ),
    )
    .expect(".env fixture should be written");

    let help_output = proxy_bin(workdir.path())
        .arg("--help")
        .output()
        .expect("maple-proxy binary should execute");
    assert!(help_output.status.success());
    let help_combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&help_output.stdout),
        String::from_utf8_lossy(&help_output.stderr)
    );
    assert!(!help_combined.contains(SYNTHETIC_API_KEY));
    assert!(!help_combined.contains(SYNTHETIC_CACHE_ROOT_INVALID));

    let error_output = proxy_bin(workdir.path())
        .output()
        .expect("maple-proxy binary should execute");
    assert!(!error_output.status.success());
    let error_stderr = String::from_utf8_lossy(&error_output.stderr);
    let error_combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&error_output.stdout),
        error_stderr
    );
    assert!(error_stderr.contains("canonical padded base64 for exactly 32 bytes"));
    assert!(!error_combined.contains(SYNTHETIC_API_KEY));
    assert!(!error_combined.contains(SYNTHETIC_CACHE_ROOT_INVALID));
}

#[cfg(unix)]
#[test]
fn non_utf8_secret_values_are_redacted_in_errors() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let workdir = TempDir::new();

    let mut invalid_api_key_bytes = b"sk-test-non-utf8-api-key-".to_vec();
    invalid_api_key_bytes.push(0xff);
    let invalid_api_key = OsString::from_vec(invalid_api_key_bytes);

    let mut invalid_cache_root_bytes = b"bad-non-utf8-cache-root-".to_vec();
    invalid_cache_root_bytes.push(0xff);
    let invalid_cache_root = OsString::from_vec(invalid_cache_root_bytes);

    let api_key_output = proxy_bin(workdir.path())
        .env("MAPLE_API_KEY", &invalid_api_key)
        .output()
        .expect("maple-proxy binary should execute");
    assert!(!api_key_output.status.success());
    let api_key_stderr = String::from_utf8_lossy(&api_key_output.stderr);
    let api_key_combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&api_key_output.stdout),
        api_key_stderr
    );
    assert!(
        api_key_stderr.contains("secret value must be valid UTF-8"),
        "expected UTF-8 validation error for MAPLE_API_KEY in stderr, got:\n{api_key_stderr}"
    );
    assert!(
        !api_key_combined.contains("sk-test-non-utf8-api-key-"),
        "non-UTF-8 MAPLE_API_KEY leaked in error output:\n{api_key_combined}"
    );

    let cache_root_output = proxy_bin(workdir.path())
        .env("MAPLE_CACHE_NAMESPACE_ROOT", &invalid_cache_root)
        .output()
        .expect("maple-proxy binary should execute");
    assert!(!cache_root_output.status.success());
    let cache_root_stderr = String::from_utf8_lossy(&cache_root_output.stderr);
    let cache_root_combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&cache_root_output.stdout),
        cache_root_stderr
    );
    assert!(
        cache_root_stderr.contains("canonical padded base64 for exactly 32 bytes"),
        "expected validation error for MAPLE_CACHE_NAMESPACE_ROOT in stderr, got:\n{cache_root_stderr}"
    );
    assert!(
        !cache_root_combined.contains("bad-non-utf8-cache-root-"),
        "non-UTF-8 MAPLE_CACHE_NAMESPACE_ROOT leaked in error output:\n{cache_root_combined}"
    );

    // Space-separated dash-prefixed non-UTF-8 secrets on CLI flags must also
    // route through the redacting parsers without leaking their readable prefix.
    for prefix in ["--non-utf8-secret-", "-non-utf8-secret-"] {
        let mut bytes = prefix.as_bytes().to_vec();
        bytes.push(0xff);
        let dash_non_utf8 = OsString::from_vec(bytes);

        let cli_api_key_output = proxy_bin(workdir.path())
            .arg("--default-api-key")
            .arg(&dash_non_utf8)
            .output()
            .expect("maple-proxy binary should execute");
        assert!(!cli_api_key_output.status.success());
        let cli_api_key_stderr = String::from_utf8_lossy(&cli_api_key_output.stderr);
        let cli_api_key_combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&cli_api_key_output.stdout),
            cli_api_key_stderr
        );
        assert!(
            cli_api_key_stderr.contains("secret value must be valid UTF-8"),
            "expected UTF-8 validation error for dash-prefixed --default-api-key, got:\n{cli_api_key_stderr}"
        );
        assert!(
            !cli_api_key_combined.contains(prefix),
            "dash-prefixed non-UTF-8 --default-api-key leaked prefix `{prefix}`:\n{cli_api_key_combined}"
        );

        let cli_cache_root_output = proxy_bin(workdir.path())
            .arg("--cache-namespace-root")
            .arg(&dash_non_utf8)
            .output()
            .expect("maple-proxy binary should execute");
        assert!(!cli_cache_root_output.status.success());
        let cli_cache_root_stderr = String::from_utf8_lossy(&cli_cache_root_output.stderr);
        let cli_cache_root_combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&cli_cache_root_output.stdout),
            cli_cache_root_stderr
        );
        assert!(
            cli_cache_root_stderr.contains("canonical padded base64 for exactly 32 bytes"),
            "expected validation error for dash-prefixed --cache-namespace-root, got:\n{cli_cache_root_stderr}"
        );
        assert!(
            !cli_cache_root_combined.contains(prefix),
            "dash-prefixed non-UTF-8 --cache-namespace-root leaked prefix `{prefix}`:\n{cli_cache_root_combined}"
        );
    }
}
