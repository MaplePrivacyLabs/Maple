#![cfg(feature = "cli")]

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

const SYNTHETIC_API_KEY: &str = "sk-test-synthetic-api-key-do-not-leak";
const SYNTHETIC_CACHE_ROOT_VALID: &str = "QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUE=";
const SYNTHETIC_CACHE_ROOT_INVALID: &str = "synthetic-bad-cache-root-secret-value";

static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let id = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "maple-proxy-cli-secrets-test-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("temporary test directory should be created");
        Self { path }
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
}
