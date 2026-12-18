//! Headless managed-host authorization (`maple-agent host authorize-managed`).
//!
//! Runs inside a cloud sandbox over the provider's request/response guest
//! execution channel:
//! 1. Opens (or initializes) a plain local store (`maple.db`), refusing
//!    password-locked stores cleanly.
//! 2. Ensures a durable Iroh Ed25519 identity keypair in `remote_identities`
//!    and sets the advertised computer name.
//! 3. Prepares a Transport V2 managed-host handoff (`prepare_managed_host_handoff`)
//!    with keys kept purely in RAM, and atomically writes `ready.json`.
//! 4. Waits up to 120 seconds for the single-use grant JWT on `grant.fifo`.
//! 5. Signs `maple.managed-host.redeem.v1` with the Iroh Ed25519 key, redeems
//!    the grant, persists the managed-host token pair with
//!    `CredentialAuthKind::ManagedWorkHost` in `maple.db`, and atomically
//!    writes `result.json`.

use clap::Args;
use maple_agent::maple_api::{account_scope, build_anonymous_client};
use maple_agent::open_secret_config::configured_pcr0_environment;
use maple_agent::store::records::{
    CredentialAuthKind, CredentialTokens, RemoteNamespace, SecretString,
};
use maple_agent::store::{Store, StoreError, StorePaths};
use maple_sdk::{
    Ed25519ManagedHostKey, ManagedHostHandoffGrant, ManagedHostPoPSigner, ReleaseVerifier,
};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use zeroize::Zeroizing;

const GRANT_WAIT_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_GRANT_FIFO_BYTES: u64 = 8192;

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct AuthorizeManagedArgs {
    /// Maple account ID this managed host is being authorized for.
    #[arg(long)]
    pub account_id: String,
    /// Advertised computer name for this managed host.
    #[arg(long)]
    pub name: String,
    /// Path where the JSON readiness metadata (`session_id`, `request_id`,
    /// `host_public_key`, `proof_algorithm`) is atomically written.
    #[arg(long)]
    pub ready_file: PathBuf,
    /// Path to the FIFO (or file) from which the single-use grant JWT is read.
    #[arg(long)]
    pub grant_fifo: PathBuf,
    /// Path where the JSON completion status (`ok`, `endpoint_id`, `session_id`,
    /// or `error`) is atomically written.
    #[arg(long)]
    pub result_file: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManagedAuthReady {
    pub session_id: String,
    pub request_id: String,
    pub host_public_key: String,
    pub proof_algorithm: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManagedAuthResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Entry point for `maple-agent host authorize-managed`.
pub fn run_authorize_managed(api_url: String, args: AuthorizeManagedArgs) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("Could not start async runtime: {error}"))?;
    let outcome = runtime.block_on(authorize_managed_inner(api_url, &args));
    match outcome {
        Ok(result) => {
            write_json_atomic(&args.result_file, &result)?;
            Ok(())
        }
        Err(error) => {
            let failure = ManagedAuthResult {
                ok: false,
                endpoint_id: None,
                session_id: None,
                error: Some(error.clone()),
            };
            let _ = write_json_atomic(&args.result_file, &failure);
            Err(error)
        }
    }
}

async fn authorize_managed_inner(
    api_url: String,
    args: &AuthorizeManagedArgs,
) -> Result<ManagedAuthResult, String> {
    let account_id = args.account_id.trim();
    if account_id.is_empty() {
        return Err("Account ID is required.".into());
    }
    let expected_scope = account_scope(account_id)?;
    let valid_name = crate::remote::validate_name(&args.name)?.to_owned();
    let api_url = maple_agent::maple_api::validate_api_url(&api_url)?;

    // Acquire the host profile ownership lock so we never race a running
    // `host serve` over `maple.db`.
    let endpoint = crate::host::ipc::Endpoint::new(&api_url)?;
    let owner_guard = endpoint.ownership_lock()?;
    acquire_ownership_lock(&owner_guard, Duration::from_secs(5)).await?;

    let paths = StorePaths::new(crate::backend::profile_data_root());
    let store = Store::open(paths).map_err(|error| match error {
        StoreError::Locked | StoreError::NeedsSetup => {
            "Managed cloud sandboxes require an unlocked plain store; password-protected local stores are not supported on managed sandboxes."
                .to_owned()
        }
        other => format!("Could not open local store: {other}"),
    })?;

    let now_ms = chrono::Utc::now().timestamp_millis();
    let account = store
        .upsert_account(account_id, now_ms)
        .map_err(|error| format!("Could not register account in local store: {error}"))?;
    let namespace = RemoteNamespace {
        api_url: api_url.clone(),
        client_id: crate::backend::local::configured_client_id().to_string(),
        profile: crate::profile::PROFILE.to_owned(),
    };
    let identity = store
        .remote_identity(account, &namespace)
        .map_err(|error| format!("Could not load or create remote identity: {error}"))?;
    store
        .set_remote_name(account, &namespace, &valid_name)
        .map_err(|error| format!("Could not set computer name: {error}"))?;

    let secret_bytes = *identity.secret.expose();
    let endpoint_id = iroh::SecretKey::from_bytes(&secret_bytes)
        .public()
        .to_string();
    let signer = Arc::new(
        Ed25519ManagedHostKey::from_seed(secret_bytes)
            .map_err(|error| format!("Could not build Ed25519 proof-of-possession key: {error}"))?,
    );
    let host_public_key = signer.host_public_key_hex();
    if endpoint_id != host_public_key {
        return Err("Iroh endpoint ID does not match Ed25519 proof-of-possession key.".into());
    }

    let pcr_env = configured_pcr0_environment()?;
    let release_verifier = ReleaseVerifier::new(pcr_env)
        .map_err(|error| format!("Could not initialize enclave release verifier: {error}"))?;
    let client = build_anonymous_client(&api_url, &release_verifier)?;

    let prepared = client
        .prepare_managed_host_handoff()
        .await
        .map_err(|error| format!("Could not prepare OpenSecret managed-host handoff: {error}"))?;

    let ready = ManagedAuthReady {
        session_id: prepared.session_id().to_owned(),
        request_id: prepared.request_id().to_owned(),
        host_public_key,
        proof_algorithm: signer.proof_algorithm().as_str().to_owned(),
    };
    write_json_atomic(&args.ready_file, &ready)?;

    let grant_raw = read_grant_with_timeout(&args.grant_fifo, GRANT_WAIT_TIMEOUT).await?;
    let grant = ManagedHostHandoffGrant::new(grant_raw.trim().to_owned())
        .map_err(|error| format!("Invalid managed-host handoff grant: {error}"))?;
    drop(grant_raw);

    let auth = client
        .redeem_managed_host_handoff(prepared, grant, signer)
        .await
        .map_err(|error| format!("Could not redeem managed-host handoff grant: {error}"))?;

    let actual_user_id = auth.id.to_string();
    if account_scope(&actual_user_id)? != expected_scope {
        return Err("Redeemed managed-host grant belongs to a different Maple account.".into());
    }

    let current = store
        .credential_owner_for_sign_in()
        .map_err(|error| format!("Could not inspect current credential slot: {error}"))?;
    let session_id = auth.session_id.to_string();
    let tokens = CredentialTokens {
        access_token: SecretString::new(auth.access_token.clone()),
        refresh_token: Some(SecretString::new(auth.refresh_token.clone())),
    };
    let persisted_ms = chrono::Utc::now().timestamp_millis();
    store
        .replace_credentials_with_kind(
            current.as_ref(),
            account,
            &api_url,
            CredentialAuthKind::ManagedWorkHost,
            &session_id,
            1,
            &tokens,
            persisted_ms,
        )
        .map_err(|error| format!("Could not save managed-host credentials: {error}"))?;

    Ok(ManagedAuthResult {
        ok: true,
        endpoint_id: Some(endpoint_id),
        session_id: Some(session_id),
        error: None,
    })
}

async fn acquire_ownership_lock(file: &std::fs::File, timeout: Duration) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(std::fs::TryLockError::WouldBlock) => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(
                        "Maple host is still running for this profile; stop it before authorizing."
                            .into(),
                    );
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(error) => return Err(format!("Cannot acquire Maple host ownership lock: {error}")),
        }
    }
}

async fn read_grant_with_timeout(
    path: &Path,
    timeout: Duration,
) -> Result<Zeroizing<String>, String> {
    let path = path.to_path_buf();
    let read_task = tokio::task::spawn_blocking(move || -> Result<Zeroizing<String>, String> {
        let file = std::fs::File::open(&path)
            .map_err(|error| format!("Could not open grant input: {error}"))?;
        let mut buf = Zeroizing::new(String::new());
        file.take(MAX_GRANT_FIFO_BYTES)
            .read_to_string(&mut buf)
            .map_err(|error| format!("Could not read grant input: {error}"))?;
        if buf.trim().is_empty() {
            return Err("Grant input was empty.".into());
        }
        Ok(buf)
    });
    tokio::time::timeout(timeout, read_task)
        .await
        .map_err(|_| "Timed out waiting for managed-host grant from controller.".to_owned())?
        .map_err(|error| format!("Grant reader task failed: {error}"))?
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec(value)
        .map_err(|error| format!("Could not serialize JSON payload: {error}"))?;
    let parent = path
        .parent()
        .ok_or_else(|| "Output path has no parent directory.".to_owned())?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "Output path has no valid file name.".to_owned())?;
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}", std::process::id()));
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&tmp_path)
            .map_err(|error| format!("Could not create temp output file: {error}"))?;
        file.write_all(&bytes)
            .map_err(|error| format!("Could not write temp output file: {error}"))?;
        file.sync_all()
            .map_err(|error| format!("Could not flush temp output file: {error}"))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&tmp_path, &bytes)
            .map_err(|error| format!("Could not write temp output file: {error}"))?;
    }
    std::fs::rename(&tmp_path, path)
        .map_err(|error| format!("Could not publish output file: {error}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iroh_endpoint_id_matches_ed25519_managed_host_public_key_hex() {
        let seed = [0x5a_u8; 32];
        let endpoint_id = iroh::SecretKey::from_bytes(&seed).public().to_string();
        let signer = Ed25519ManagedHostKey::from_seed(seed).unwrap();
        assert_eq!(endpoint_id, signer.host_public_key_hex());
        assert_eq!(endpoint_id.len(), 64);
    }

    #[tokio::test]
    async fn read_grant_with_timeout_reads_bounded_grant_and_rejects_empty() {
        let dir = tempfile::tempdir().unwrap();
        let grant_path = dir.path().join("grant.txt");
        std::fs::write(&grant_path, "  header.payload.sig \n").unwrap();
        let got = read_grant_with_timeout(&grant_path, Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(got.trim(), "header.payload.sig");

        let empty_path = dir.path().join("empty.txt");
        std::fs::write(&empty_path, "   \n").unwrap();
        assert!(
            read_grant_with_timeout(&empty_path, Duration::from_secs(2))
                .await
                .is_err()
        );
    }

    #[test]
    fn atomic_json_write_roundtrips_ready_and_result_payloads() {
        let dir = tempfile::tempdir().unwrap();
        let ready_path = dir.path().join("ready.json");
        let ready = ManagedAuthReady {
            session_id: "0123456789abcdef0123456789abcdef".into(),
            request_id: "fedcba9876543210fedcba9876543210".into(),
            host_public_key: "ab".repeat(32),
            proof_algorithm: "ed25519".into(),
        };
        write_json_atomic(&ready_path, &ready).unwrap();
        let parsed: ManagedAuthReady =
            serde_json::from_slice(&std::fs::read(&ready_path).unwrap()).unwrap();
        assert_eq!(parsed, ready);
    }

    #[tokio::test]
    async fn acquire_ownership_lock_rejects_held_lock_and_succeeds_after_release() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join("owner.lock");
        let holder = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        holder.try_lock().unwrap();

        let contender = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        let blocked = acquire_ownership_lock(&contender, Duration::from_millis(120)).await;
        assert!(blocked.is_err());

        drop(holder);
        acquire_ownership_lock(&contender, Duration::from_millis(500))
            .await
            .unwrap();
    }
}
