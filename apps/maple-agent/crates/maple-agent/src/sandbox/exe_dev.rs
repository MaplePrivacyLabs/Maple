//! `exe.dev` persistent Linux VM adapter over pure-HTTPS `POST https://exe.dev/exec`.
//!
//! Supports two onboarding modes persisted in host-only SQLite:
//! 1. **Primary (`exe0.` pubkey paste):** Maple Work generates an Ed25519 keypair
//!    locally, displays its OpenSSH public key for the user to paste into the
//!    `exe.dev` Security UI, and mints short-lived `--tag=maple-work` `exe0.`
//!    OpenSSH SSHSIG bearer tokens (`v0@exe.dev`, SHA-512) locally.
//! 2. **Fallback (`exe1.` scoped token paste):** User pastes a server-minted
//!    `exe1.` API key scoped to `--tag=maple-work`.

use super::{
    GuestExecOutput, PrivacyTier, ProviderCapabilities, ProviderPowerState,
    ProviderResourceSnapshot, ResumeOutcome, SandboxProvider, SandboxProviderKind,
};
use crate::store::records::SecretString;
use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as B64_STD, URL_SAFE_NO_PAD as B64_URL};
use maple_sdk::{Ed25519ManagedHostKey, ManagedHostPoPSigner};
use rand::RngCore;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};
use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

pub const DEFAULT_EXEC_URL: &str = "https://exe.dev/exec";
pub const SECURITY_SETTINGS_URL: &str = "https://exe.dev/settings";
pub const MAPLE_WORK_TAG: &str = "maple-work";
pub const DEFAULT_IMAGE: &str = "exeuntu";
/// Stay safely below `exe.dev`'s 64 KiB `/exec` HTTP request body limit (`HTTP 413`).
pub const MAX_EXEC_BODY_BYTES: usize = 48 * 1024;
/// Bound captured guest stdout/stderr to prevent memory exhaustion from noisy commands.
const MAX_CAPTURED_OUTPUT_BYTES: usize = 512 * 1024;
const EXE0_NAMESPACE: &str = "v0@exe.dev";
const EXE0_TOKEN_TTL_SECS: u64 = 300;
const EXE0_ALLOWED_CMDS: &[&str] = &[
    "new", "ls", "rm", "pause", "resume", "restart", "ssh", "share", "tag", "whoami",
];

pub const fn exe_dev_capabilities() -> ProviderCapabilities {
    ProviderCapabilities {
        supports_pause: true,
        supports_stop: false,
        supports_restart: true,
        supports_upgrade: true,
        requires_owner_unlock: false,
        privacy_tier: PrivacyTier::StandardCloud,
    }
}

/// Host-only credential payload stored inside `sandbox_provider_credentials.payload`.
/// Never serialized to IPC or logged.
#[derive(Clone, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ExeDevCredential {
    Exe0Key {
        /// 64-char hex Ed25519 private seed (32 bytes).
        private_key_hex: Zeroizing<String>,
        /// OpenSSH public key line (`ssh-ed25519 <base64> maple-work`).
        public_key_openssh: String,
        /// Becomes `true` only after `verify_credentials` succeeds against exe.dev.
        #[serde(default)]
        verified: bool,
        #[serde(default)]
        account_label: Option<String>,
    },
    Exe1Token {
        token: Zeroizing<String>,
        #[serde(default)]
        account_label: Option<String>,
    },
}

impl fmt::Debug for ExeDevCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exe0Key {
                public_key_openssh, ..
            } => f
                .debug_struct("ExeDevCredential::Exe0Key")
                .field("private_key_hex", &"[REDACTED]")
                .field("public_key_openssh", public_key_openssh)
                .finish(),
            Self::Exe1Token { .. } => f
                .debug_struct("ExeDevCredential::Exe1Token")
                .field("token", &"[REDACTED]")
                .finish(),
        }
    }
}

impl ExeDevCredential {
    /// Generate a fresh Ed25519 keypair for `exe0.` SSHSIG authentication.
    pub fn generate_exe0() -> Result<Self, String> {
        let mut seed = Zeroizing::new([0u8; 32]);
        rand::rngs::OsRng.fill_bytes(seed.as_mut());
        Self::from_exe0_seed(*seed)
    }

    pub fn from_exe0_seed(seed: [u8; 32]) -> Result<Self, String> {
        let signer = Ed25519ManagedHostKey::from_seed(seed)
            .map_err(|e| format!("Invalid Ed25519 key: {e}"))?;
        let pubkey_bytes = signer.public_key_bytes();
        let public_key_openssh = format_openssh_ed25519_pubkey(&pubkey_bytes, MAPLE_WORK_TAG);
        let private_key_hex = Zeroizing::new(hex_encode(&seed));
        Ok(Self::Exe0Key {
            private_key_hex,
            public_key_openssh,
            verified: false,
            account_label: None,
        })
    }

    /// Validate and wrap a pasted `exe1.` scoped token.
    pub fn from_exe1_token(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if !trimmed.starts_with("exe1.")
            || trimmed.len() < 16
            || trimmed.len() > 4096
            || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err("Enter a valid exe.dev API token starting with `exe1.`.".into());
        }
        Ok(Self::Exe1Token {
            token: Zeroizing::new(trimmed.to_owned()),
            account_label: None,
        })
    }

    pub fn is_verified(&self) -> bool {
        match self {
            Self::Exe0Key { verified, .. } => *verified,
            Self::Exe1Token { .. } => true,
        }
    }

    pub fn account_label(&self) -> Option<&str> {
        match self {
            Self::Exe0Key { account_label, .. } | Self::Exe1Token { account_label, .. } => {
                account_label.as_deref()
            }
        }
    }

    pub fn mark_verified(&mut self, label: Option<String>) {
        match self {
            Self::Exe0Key {
                verified,
                account_label,
                ..
            } => {
                *verified = true;
                if label.is_some() {
                    *account_label = label;
                }
            }
            Self::Exe1Token { account_label, .. } => {
                if label.is_some() {
                    *account_label = label;
                }
            }
        }
    }

    pub fn auth_mode(&self) -> &'static str {
        match self {
            Self::Exe0Key { .. } => "exe0_key",
            Self::Exe1Token { .. } => "exe1_token",
        }
    }

    pub fn public_key_openssh(&self) -> Option<&str> {
        match self {
            Self::Exe0Key {
                public_key_openssh, ..
            } => Some(public_key_openssh.as_str()),
            Self::Exe1Token { .. } => None,
        }
    }

    /// Serialize into a host-only `SecretString` for SQLite storage.
    pub fn to_secret_payload(&self) -> Result<SecretString, String> {
        let json = match self {
            Self::Exe0Key {
                private_key_hex,
                public_key_openssh,
                verified,
                account_label,
            } => serde_json::json!({
                "mode": "exe0_key",
                "private_key_hex": private_key_hex.as_str(),
                "public_key_openssh": public_key_openssh,
                "verified": verified,
                "account_label": account_label,
            }),
            Self::Exe1Token {
                token,
                account_label,
            } => serde_json::json!({
                "mode": "exe1_token",
                "token": token.as_str(),
                "account_label": account_label,
            }),
        };
        let encoded = serde_json::to_string(&json)
            .map_err(|_| "Could not encode exe.dev credential payload".to_string())?;
        Ok(SecretString::new(encoded))
    }

    pub fn from_secret_payload(secret: &SecretString) -> Result<Self, String> {
        serde_json::from_str(secret.expose())
            .map_err(|_| "Saved exe.dev credential is invalid; reconnect exe.dev.".to_string())
    }

    /// Produce a bearer token for one `POST /exec` call (`exe0.` minted fresh
    /// with a 5-minute expiry, or the stored `exe1.` token).
    pub fn bearer_token(&self, now_unix_secs: u64) -> Result<Zeroizing<String>, String> {
        match self {
            Self::Exe0Key {
                private_key_hex, ..
            } => {
                let seed = decode_32_hex(private_key_hex.as_str())?;
                mint_exe0_token(&seed, now_unix_secs + EXE0_TOKEN_TTL_SECS, MAPLE_WORK_TAG)
            }
            Self::Exe1Token { token, .. } => Ok(token.clone()),
        }
    }
}

/// Encode one SSH wire-format length-prefixed byte string (`u32_be || bytes`).
fn push_ssh_string(buf: &mut Vec<u8>, bytes: &[u8]) {
    let len = u32::try_from(bytes.len()).expect("SSH string exceeds u32");
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(bytes);
}

/// Build the OpenSSH wire-format public key blob for an Ed25519 key.
pub fn encode_openssh_ed25519_pubkey_blob(pubkey: &[u8; 32]) -> Vec<u8> {
    let mut blob = Vec::with_capacity(4 + 11 + 4 + 32);
    push_ssh_string(&mut blob, b"ssh-ed25519");
    push_ssh_string(&mut blob, pubkey);
    blob
}

/// Format an Ed25519 public key as `ssh-ed25519 <base64> <comment>`.
pub fn format_openssh_ed25519_pubkey(pubkey: &[u8; 32], comment: &str) -> String {
    let blob = encode_openssh_ed25519_pubkey_blob(pubkey);
    format!("ssh-ed25519 {} {}", B64_STD.encode(blob), comment)
}

#[derive(Serialize)]
struct Exe0Claims<'a> {
    cmds: &'a [&'a str],
    exp: u64,
    tag: &'a str,
}

/// Mint a compact, locally-signed `exe0.<payload>.<sshsig>` bearer token per
/// `exe.dev`'s `v0@exe.dev` OpenSSH SSHSIG (`HashAlg::Sha512`) specification.
pub fn mint_exe0_token(
    seed: &[u8; 32],
    exp_unix_secs: u64,
    tag: &str,
) -> Result<Zeroizing<String>, String> {
    let claims = Exe0Claims {
        cmds: EXE0_ALLOWED_CMDS,
        exp: exp_unix_secs,
        tag,
    };
    let payload =
        serde_json::to_vec(&claims).map_err(|_| "Could not encode exe0 claims".to_string())?;
    mint_exe0_token_for_payload(seed, &payload)
}

/// Low-level SSHSIG (`PROTOCOL.sshsig` v1, `v0@exe.dev`, `sha512`) signer over
/// arbitrary JSON claim bytes; exposed for deterministic test vectors and
/// `ssh-keygen -Y verify` interop tests.
pub fn mint_exe0_token_for_payload(
    seed: &[u8; 32],
    payload: &[u8],
) -> Result<Zeroizing<String>, String> {
    let signer =
        Ed25519ManagedHostKey::from_seed(*seed).map_err(|e| format!("Invalid Ed25519 key: {e}"))?;
    let pk_blob = encode_openssh_ed25519_pubkey_blob(&signer.public_key_bytes());
    let payload_hash = Sha512::digest(payload);

    // OpenSSH PROTOCOL.sshsig signed data:
    //   "SSHSIG" || string(namespace) || string(reserved="") || string("sha512") || string(H(message))
    let mut to_sign = Vec::with_capacity(6 + 64 + payload_hash.len());
    to_sign.extend_from_slice(b"SSHSIG");
    push_ssh_string(&mut to_sign, EXE0_NAMESPACE.as_bytes());
    push_ssh_string(&mut to_sign, b"");
    push_ssh_string(&mut to_sign, b"sha512");
    push_ssh_string(&mut to_sign, &payload_hash);

    let sig_hex = signer
        .sign_pop_hex(&to_sign)
        .map_err(|e| format!("Could not sign exe0 token: {e}"))?;
    let raw_sig = decode_64_hex(&sig_hex)?;

    let mut sig_inner = Vec::with_capacity(4 + 11 + 4 + 64);
    push_ssh_string(&mut sig_inner, b"ssh-ed25519");
    push_ssh_string(&mut sig_inner, &raw_sig);

    // OpenSSH PROTOCOL.sshsig blob (version 1):
    //   "SSHSIG" || uint32(1) || string(pk_blob) || string(namespace)
    //   || string(reserved="") || string("sha512") || string(sig_inner)
    let mut sshsig = Vec::with_capacity(6 + 4 + pk_blob.len() + sig_inner.len() + 64);
    sshsig.extend_from_slice(b"SSHSIG");
    sshsig.extend_from_slice(&1u32.to_be_bytes());
    push_ssh_string(&mut sshsig, &pk_blob);
    push_ssh_string(&mut sshsig, EXE0_NAMESPACE.as_bytes());
    push_ssh_string(&mut sshsig, b"");
    push_ssh_string(&mut sshsig, b"sha512");
    push_ssh_string(&mut sshsig, &sig_inner);

    let token = format!(
        "exe0.{}.{}",
        B64_URL.encode(payload),
        B64_URL.encode(&sshsig)
    );
    Ok(Zeroizing::new(token))
}

/// Validate a VM name before embedding it in an `/exec` command line.
pub fn validate_vm_name(name: &str) -> Result<&str, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 63 {
        return Err("VM name must be between 1 and 63 characters.".into());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        || trimmed.starts_with('-')
        || trimmed.ends_with('-')
    {
        return Err(
            "VM name may contain only lowercase letters, digits, and hyphens, and cannot start or end with a hyphen."
                .into(),
        );
    }
    Ok(trimmed)
}

/// Build the canonical resource key (`"<pool_id>:<vm_name>"` when `pool_id` is
/// known, or `"default:<vm_name>"`) and extract `vm_name` back safely.
pub fn format_resource_key(pool_id: Option<&str>, vm_name: &str) -> String {
    let pool = pool_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default");
    format!("{pool}:{vm_name}")
}

pub fn vm_name_from_resource_key(resource_key: &str) -> Result<&str, String> {
    let vm = resource_key
        .rsplit_once(':')
        .map_or(resource_key, |(_, vm)| vm);
    validate_vm_name(vm)
}

/// Pure-HTTPS `exe.dev` adapter (`POST https://exe.dev/exec`).
pub struct ExeDevProvider {
    client: Client,
    exec_url: String,
    credential: ExeDevCredential,
}

impl ExeDevProvider {
    pub fn new(credential: ExeDevCredential) -> Result<Self, String> {
        Self::with_url(credential, DEFAULT_EXEC_URL.to_owned())
    }

    pub fn with_url(credential: ExeDevCredential, exec_url: String) -> Result<Self, String> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| format!("Could not initialize HTTP client: {e}"))?;
        Ok(Self {
            client,
            exec_url,
            credential,
        })
    }

    async fn exec_raw(&self, command: &str, timeout: Duration) -> Result<ExecResponse, String> {
        if command.len() > MAX_EXEC_BODY_BYTES {
            return Err(format!(
                "Command exceeds exe.dev safe request body limit ({} > {} bytes).",
                command.len(),
                MAX_EXEC_BODY_BYTES
            ));
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "System clock is before Unix epoch".to_string())?
            .as_secs();
        let token = self.credential.bearer_token(now)?;

        let response = self
            .client
            .post(&self.exec_url)
            .header(
                reqwest::header::AUTHORIZATION,
                format!("Bearer {}", token.as_str()),
            )
            .header(reqwest::header::ACCEPT, "application/x-ndjson")
            .header(reqwest::header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .timeout(timeout)
            .body(command.to_owned())
            .send()
            .await
            .map_err(|e| format!("Could not reach exe.dev: {e}"))?;

        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let header_exit = response
            .headers()
            .get("x-exe-exit")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<i32>().ok());

        let raw_bytes = response
            .bytes()
            .await
            .map_err(|e| format!("Failed reading exe.dev response: {e}"))?;
        let raw_text = String::from_utf8_lossy(&raw_bytes);
        Ok(parse_exec_response(
            status,
            &content_type,
            header_exit,
            &raw_text,
        ))
    }

    async fn ensure_vm_private(&self, vm_name: &str) {
        let cmd = format!("share set-private {vm_name} --json");
        if let Err(err) = self.exec_raw(&cmd, Duration::from_secs(20)).await {
            log::warn!("Could not enforce private share on exe.dev VM {vm_name}: {err}");
        }
    }

    /// Run a quick defensive clock sync after resume (`~0.06s` on `exeuntu`).
    pub async fn sync_guest_clock(&self, resource_key: &str) -> Result<(), String> {
        let out = self
            .exec_guest(
                resource_key,
                "sudo systemctl restart systemd-timesyncd || true",
                Duration::from_secs(20),
            )
            .await?;
        if out.exit_code != 0 {
            log::warn!(
                "Guest clock sync returned exit {} on {}: {}",
                out.exit_code,
                resource_key,
                out.stderr.trim()
            );
        }
        Ok(())
    }

    async fn ensure_managed_vm_for_exe1(&self, resource_key: &str) -> Result<(), String> {
        if !matches!(self.credential, ExeDevCredential::Exe1Token { .. }) {
            return Ok(());
        }
        let vm_name = vm_name_from_resource_key(resource_key)?;
        let expected_pool = resource_key.split_once(':').map(|(pool, _)| pool);
        let listed = self.list_resources().await?;
        let matched = listed.iter().any(|snap| {
            snap.vm_name == vm_name
                && snap.tags.iter().any(|t| t == MAPLE_WORK_TAG)
                && match expected_pool {
                    Some(pool) => snap.pool_id.as_deref() == Some(pool),
                    None => true,
                }
        });
        if !matched {
            return Err(format!(
                "Refusing to mutate `{vm_name}`: VM is not a Maple-managed (`{MAPLE_WORK_TAG}`) VM in the expected pool."
            ));
        }
        Ok(())
    }

    /// Poll `ssh <vm> "echo ready"` until the VM responds or `max_wait` elapses.
    pub async fn wait_for_ssh_ready(
        &self,
        resource_key: &str,
        max_wait: Duration,
    ) -> Result<(), String> {
        let vm_name = vm_name_from_resource_key(resource_key)?;
        let deadline = tokio::time::Instant::now() + max_wait;
        let mut last_err = String::new();
        while tokio::time::Instant::now() < deadline {
            let cmd = format!("ssh {vm_name} \"echo ready\"");
            match self.exec_raw(&cmd, Duration::from_secs(15)).await {
                Ok(resp)
                    if resp.http_status == 200
                        && resp.exit_code == 0
                        && resp.stdout.contains("ready") =>
                {
                    return Ok(());
                }
                Ok(resp) => {
                    last_err = format!(
                        "HTTP {} exit {} ({})",
                        resp.http_status,
                        resp.exit_code,
                        resp.error_summary()
                    );
                }
                Err(err) => {
                    last_err = err;
                }
            }
            tokio::time::sleep(Duration::from_millis(600)).await;
        }
        Err(format!(
            "Timed out waiting for exe.dev VM `{vm_name}` to become ready: {last_err}"
        ))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecResponse {
    pub http_status: u16,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub stream_error: Option<String>,
}

impl ExecResponse {
    pub fn error_summary(&self) -> String {
        if let Some(err) = &self.stream_error {
            return err.clone();
        }
        let stderr = self.stderr.trim();
        if !stderr.is_empty() {
            return stderr.chars().take(240).collect();
        }
        let stdout = self.stdout.trim();
        if !stdout.is_empty() {
            return stdout.chars().take(240).collect();
        }
        format!("HTTP {}", self.http_status)
    }

    fn require_ok(&self, action: &str) -> Result<(), String> {
        if self.http_status == 401 || self.http_status == 403 {
            return Err(format!(
                "exe.dev rejected credentials during {action} (HTTP {}). Check your key or API token in exe.dev Security settings.",
                self.http_status
            ));
        }
        if self.http_status != 200 || self.exit_code != 0 || self.stream_error.is_some() {
            return Err(format!(
                "exe.dev {action} failed (HTTP {}, exit {}): {}",
                self.http_status,
                self.exit_code,
                self.error_summary()
            ));
        }
        Ok(())
    }
}

/// Parse both direct `application/json` management responses and
/// `application/x-ndjson` streaming `ssh` responses from `POST https://exe.dev/exec`.
pub fn parse_exec_response(
    http_status: u16,
    content_type: &str,
    header_exit: Option<i32>,
    raw_text: &str,
) -> ExecResponse {
    let is_ndjson = content_type.to_ascii_lowercase().contains("ndjson");
    let mut stdout_bytes: Vec<u8> = Vec::new();
    let mut stderr_bytes: Vec<u8> = Vec::new();
    let mut exit_code = header_exit;
    let mut stream_error: Option<String> = None;
    let mut non_empty_lines: Vec<&str> = Vec::new();

    for line in raw_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        non_empty_lines.push(trimmed);
        if is_ndjson
            && let Ok(serde_json::Value::Object(map)) =
                serde_json::from_str::<serde_json::Value>(trimmed)
        {
            if let Some(b64) = map.get("stdout").and_then(|v| v.as_str())
                && let Ok(decoded) = B64_STD.decode(b64)
            {
                append_bounded(&mut stdout_bytes, &decoded, MAX_CAPTURED_OUTPUT_BYTES);
            }
            if let Some(b64) = map.get("stderr").and_then(|v| v.as_str())
                && let Ok(decoded) = B64_STD.decode(b64)
            {
                append_bounded(&mut stderr_bytes, &decoded, MAX_CAPTURED_OUTPUT_BYTES);
            }
            if let Some(code) = map.get("exit_code").and_then(|v| v.as_i64()) {
                exit_code = Some(code as i32);
            }
            if let Some(err) = map.get("error").and_then(|v| v.as_str()) {
                stream_error = Some(err.to_owned());
            }
        }
    }

    let (stdout, stderr) = if !stdout_bytes.is_empty() || !stderr_bytes.is_empty() || is_ndjson {
        (
            String::from_utf8_lossy(&stdout_bytes).into_owned(),
            String::from_utf8_lossy(&stderr_bytes).into_owned(),
        )
    } else {
        let joined = non_empty_lines.join("\n");
        if let Ok(serde_json::Value::Object(map)) =
            serde_json::from_str::<serde_json::Value>(&joined)
            && let Some(err) = map.get("error").and_then(|v| v.as_str())
            && map.len() <= 2
        {
            stream_error = Some(err.to_owned());
        }
        (joined, String::new())
    };

    let final_exit = match exit_code {
        Some(code) => code,
        None if http_status == 200 && stream_error.is_none() => 0,
        None => 1,
    };

    ExecResponse {
        http_status,
        exit_code: final_exit,
        stdout,
        stderr,
        stream_error,
    }
}

fn append_bounded(dest: &mut Vec<u8>, chunk: &[u8], cap: usize) {
    let remaining = cap.saturating_sub(dest.len());
    if remaining == 0 {
        return;
    }
    let take = chunk.len().min(remaining);
    dest.extend_from_slice(&chunk[..take]);
}

/// Parse `ls --json` output and filter client-side for `maple-work`-tagged VMs
/// (`exe.dev`'s `ls` rejects `--tag` with HTTP 422).
pub fn parse_ls_json(
    stdout: &str,
    filter_tag: Option<&str>,
) -> Result<Vec<ProviderResourceSnapshot>, String> {
    let value: serde_json::Value = serde_json::from_str(stdout.trim())
        .map_err(|_| "Could not parse exe.dev `ls --json` response".to_string())?;
    let vms = value
        .get("vms")
        .and_then(|v| v.as_array())
        .or_else(|| value.as_array())
        .ok_or_else(|| "exe.dev `ls --json` did not contain a VM list".to_string())?;

    let mut out = Vec::new();
    for entry in vms {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let Some(vm_name) = obj.get("vm_name").and_then(|v| v.as_str()) else {
            continue;
        };
        let tags: Vec<String> = obj
            .get("tags")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|t| t.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(required) = filter_tag
            && !tags.iter().any(|t| t == required)
        {
            continue;
        }
        let pool_id = obj
            .get("pool_id")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let region = obj
            .get("region")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let region_display = obj
            .get("region_display")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let status = obj.get("status").and_then(|v| v.as_str()).unwrap_or("");
        let power_state = map_exe_status(status);
        let resource_key = format_resource_key(pool_id.as_deref(), vm_name);
        out.push(ProviderResourceSnapshot {
            provider_kind: SandboxProviderKind::ExeDev,
            resource_key,
            vm_name: vm_name.to_owned(),
            pool_id,
            region,
            region_display,
            power_state,
            tags,
        });
    }
    Ok(out)
}

fn map_exe_status(status: &str) -> ProviderPowerState {
    match status.trim().to_ascii_lowercase().as_str() {
        "running" | "started" | "active" => ProviderPowerState::Running,
        "paused" | "suspended" => ProviderPowerState::Paused,
        "stopped" | "halted" => ProviderPowerState::Stopped,
        "creating" | "provisioning" | "starting" | "booting" | "deploying" => {
            ProviderPowerState::Provisioning
        }
        "error" | "failed" => ProviderPowerState::Error,
        _ => ProviderPowerState::Unknown,
    }
}

/// Repeated `rm <vm> --json` can return HTTP 200 with 2 JSON lines carrying
/// `not_found`; treat that idempotently as already deleted.
pub fn is_rm_not_found(resp: &ExecResponse) -> bool {
    let combined = format!("{}\n{}", resp.stdout, resp.stderr).to_ascii_lowercase();
    combined.contains("not_found") || combined.contains("not found")
}

/// Parse `resume <vm> --json` output for `cold_booted`.
pub fn parse_resume_outcome(stdout: &str) -> ResumeOutcome {
    let cold_booted = serde_json::from_str::<serde_json::Value>(stdout.trim())
        .ok()
        .and_then(|v| {
            v.get("cold_booted").and_then(|f| match f {
                serde_json::Value::Bool(b) => Some(*b),
                serde_json::Value::String(s) => Some(s.eq_ignore_ascii_case("true")),
                _ => None,
            })
        })
        .unwrap_or(false);
    ResumeOutcome { cold_booted }
}

#[async_trait]
impl SandboxProvider for ExeDevProvider {
    fn kind(&self) -> SandboxProviderKind {
        SandboxProviderKind::ExeDev
    }

    fn capabilities(&self) -> ProviderCapabilities {
        exe_dev_capabilities()
    }

    async fn verify_credentials(&self) -> Result<String, String> {
        let resp = self
            .exec_raw("whoami --json", Duration::from_secs(20))
            .await?;
        resp.require_ok("whoami")?;
        let label = serde_json::from_str::<serde_json::Value>(resp.stdout.trim())
            .ok()
            .and_then(|v| {
                let email = v
                    .get("email")
                    .and_then(|e| e.as_str())
                    .or_else(|| v.get("user").and_then(|e| e.as_str()))
                    .or_else(|| v.get("name").and_then(|e| e.as_str()));
                let region = v
                    .get("default_region")
                    .and_then(|r| r.as_str())
                    .or_else(|| v.get("region").and_then(|r| r.as_str()));
                match (email, region) {
                    (Some(e), Some(r)) => Some(format!("{e} ({r})")),
                    (Some(e), None) => Some(e.to_owned()),
                    (None, Some(r)) => Some(format!("Connected ({r})")),
                    (None, None) => None,
                }
            })
            .unwrap_or_else(|| "Connected".to_owned());
        Ok(label)
    }

    async fn list_resources(&self) -> Result<Vec<ProviderResourceSnapshot>, String> {
        let resp = self.exec_raw("ls --json", Duration::from_secs(20)).await?;
        resp.require_ok("ls")?;
        parse_ls_json(&resp.stdout, Some(MAPLE_WORK_TAG))
    }

    async fn create_resource(
        &self,
        requested_name: Option<&str>,
    ) -> Result<ProviderResourceSnapshot, String> {
        let mut cmd = format!("new --json --image={DEFAULT_IMAGE} --tag={MAPLE_WORK_TAG}");
        if let Some(name) = requested_name.map(str::trim).filter(|s| !s.is_empty()) {
            let valid = validate_vm_name(name)?;
            cmd.push_str(&format!(" --name={valid}"));
        }
        let resp = self.exec_raw(&cmd, Duration::from_secs(90)).await?;
        resp.require_ok("new")?;

        let created: serde_json::Value = serde_json::from_str(resp.stdout.trim())
            .map_err(|_| "Could not parse exe.dev `new --json` response".to_string())?;
        let vm_name = created
            .get("vm_name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "exe.dev `new --json` response did not include `vm_name`".to_string())?
            .to_owned();

        // Keep `<vm>.exe.xyz` strictly private.
        self.ensure_vm_private(&vm_name).await;

        // Fetch `ls --json` to pick up the authoritative `pool_id`, `region`,
        // and `region_display` inherited from the Personal Pool.
        if let Ok(all) = self.list_resources().await
            && let Some(found) = all.into_iter().find(|r| r.vm_name == vm_name)
        {
            return Ok(found);
        }

        let pool_id = created
            .get("pool_id")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let region = created
            .get("region")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let region_display = created
            .get("region_display")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        Ok(ProviderResourceSnapshot {
            provider_kind: SandboxProviderKind::ExeDev,
            resource_key: format_resource_key(pool_id.as_deref(), &vm_name),
            vm_name,
            pool_id,
            region,
            region_display,
            power_state: ProviderPowerState::Running,
            tags: vec![MAPLE_WORK_TAG.to_owned()],
        })
    }

    async fn pause_resource(&self, resource_key: &str) -> Result<(), String> {
        self.ensure_managed_vm_for_exe1(resource_key).await?;
        let vm_name = vm_name_from_resource_key(resource_key)?;
        let resp = self
            .exec_raw(&format!("pause {vm_name} --json"), Duration::from_secs(60))
            .await?;
        resp.require_ok("pause")
    }

    async fn resume_resource(&self, resource_key: &str) -> Result<ResumeOutcome, String> {
        self.ensure_managed_vm_for_exe1(resource_key).await?;
        let vm_name = vm_name_from_resource_key(resource_key)?;
        let resp = self
            .exec_raw(&format!("resume {vm_name} --json"), Duration::from_secs(60))
            .await?;
        resp.require_ok("resume")?;
        let outcome = parse_resume_outcome(&resp.stdout);
        self.wait_for_ssh_ready(resource_key, Duration::from_secs(90))
            .await?;
        let _ = self.sync_guest_clock(resource_key).await;
        Ok(outcome)
    }

    async fn start_resource(&self, _resource_key: &str) -> Result<(), String> {
        Err("exe.dev does not support Start; use Resume instead.".into())
    }

    async fn stop_resource(&self, _resource_key: &str) -> Result<(), String> {
        Err("exe.dev does not support Stop; use Pause instead.".into())
    }

    async fn restart_resource(&self, resource_key: &str) -> Result<(), String> {
        self.ensure_managed_vm_for_exe1(resource_key).await?;
        let vm_name = vm_name_from_resource_key(resource_key)?;
        let resp = self
            .exec_raw(
                &format!("restart {vm_name} --json"),
                Duration::from_secs(60),
            )
            .await?;
        resp.require_ok("restart")?;
        self.wait_for_ssh_ready(resource_key, Duration::from_secs(90))
            .await?;
        Ok(())
    }

    async fn delete_resource(&self, resource_key: &str) -> Result<(), String> {
        let vm_name = vm_name_from_resource_key(resource_key)?;
        if matches!(self.credential, ExeDevCredential::Exe1Token { .. }) {
            let expected_pool = resource_key.split_once(':').map(|(pool, _)| pool);
            let resp = self.exec_raw("ls --json", Duration::from_secs(20)).await?;
            resp.require_ok("ls")?;
            let all = parse_ls_json(&resp.stdout, None)?;
            match all.iter().find(|snap| snap.vm_name == vm_name) {
                Some(found) => {
                    let is_maple = found.tags.iter().any(|t| t == MAPLE_WORK_TAG);
                    let pool_ok = expected_pool.is_none_or(|p| found.pool_id.as_deref() == Some(p));
                    if !is_maple || !pool_ok {
                        return Err(format!(
                            "Refusing to delete `{vm_name}`: VM is not a Maple-managed (`{MAPLE_WORK_TAG}`) VM in the expected pool."
                        ));
                    }
                }
                None => {
                    // Do not issue an unverified `rm` under an `exe1.` token when
                    // `ls --json` does not confirm the VM; returning `Ok(())` lets
                    // callers clean up stale local rows for VMs deleted out of band.
                    return Ok(());
                }
            }
        }
        let resp = self
            .exec_raw(&format!("rm {vm_name} --json"), Duration::from_secs(60))
            .await?;
        if resp.http_status == 401 || resp.http_status == 403 {
            return resp.require_ok("rm");
        }
        if resp.http_status == 200 && is_rm_not_found(&resp) {
            return Ok(());
        }
        resp.require_ok("rm")
    }

    async fn exec_guest(
        &self,
        resource_key: &str,
        script: &str,
        timeout: Duration,
    ) -> Result<GuestExecOutput, String> {
        self.ensure_managed_vm_for_exe1(resource_key).await?;
        let vm_name = vm_name_from_resource_key(resource_key)?;
        let encoded = B64_STD.encode(script.as_bytes());
        let cmd = format!("ssh {vm_name} \"echo {encoded} | base64 -d | bash\"");
        let resp = self.exec_raw(&cmd, timeout).await?;
        if resp.http_status == 401 || resp.http_status == 403 {
            return Err(format!(
                "exe.dev rejected credentials while running command on `{vm_name}` (HTTP {}).",
                resp.http_status
            ));
        }
        if resp.http_status != 200 {
            return Err(format!(
                "exe.dev guest exec failed on `{vm_name}` (HTTP {}): {}",
                resp.http_status,
                resp.error_summary()
            ));
        }
        Ok(GuestExecOutput {
            exit_code: resp.exit_code,
            stdout: resp.stdout,
            stderr: resp.stderr,
        })
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn decode_hex_bytes(hex: &str, expected_len: usize) -> Result<Vec<u8>, String> {
    if hex.len() != expected_len * 2 {
        return Err("Invalid hex length".into());
    }
    let mut out = Vec::with_capacity(expected_len);
    for chunk in hex.as_bytes().as_chunks::<2>().0 {
        let pair = std::str::from_utf8(chunk).map_err(|_| "Invalid hex".to_string())?;
        let byte = u8::from_str_radix(pair, 16).map_err(|_| "Invalid hex".to_string())?;
        out.push(byte);
    }
    Ok(out)
}

fn decode_32_hex(hex: &str) -> Result<[u8; 32], String> {
    let bytes = decode_hex_bytes(hex, 32)?;
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&bytes);
    Ok(arr)
}

fn decode_64_hex(hex: &str) -> Result<[u8; 64], String> {
    let bytes = decode_hex_bytes(hex, 64)?;
    let mut arr = [0u8; 64];
    arr.copy_from_slice(&bytes);
    Ok(arr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exe0_sshsig_token_structure_and_openssh_verification() {
        let seed = [7u8; 32];
        let cred = ExeDevCredential::from_exe0_seed(seed).unwrap();
        let pubkey = cred.public_key_openssh().unwrap();
        assert!(pubkey.starts_with("ssh-ed25519 "));
        assert!(pubkey.ends_with(" maple-work"));
        assert!(!format!("{cred:?}").contains("070707"));

        let token = mint_exe0_token(&seed, 1_800_000_000, MAPLE_WORK_TAG).unwrap();
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0], "exe0");

        let payload_bytes = B64_URL.decode(parts[1]).unwrap();
        let claims: serde_json::Value = serde_json::from_slice(&payload_bytes).unwrap();
        assert_eq!(claims["tag"], "maple-work");
        assert_eq!(claims["exp"], 1_800_000_000);
        assert!(
            claims["cmds"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("new"))
        );

        let sshsig_bytes = B64_URL.decode(parts[2]).unwrap();
        assert_eq!(&sshsig_bytes[0..6], b"SSHSIG");
        assert_eq!(
            u32::from_be_bytes(sshsig_bytes[6..10].try_into().unwrap()),
            1
        );

        // If `ssh-keygen` is installed on the host, verify our pure-Rust SSHSIG
        // blob directly with OpenSSH `ssh-keygen -Y verify`!
        if let Ok(output) = std::process::Command::new("ssh-keygen").arg("-V").output()
            && (output.status.success() || !output.stderr.is_empty())
        {
            let dir = tempfile::TempDir::new().unwrap();
            let allowed_signers = dir.path().join("allowed_signers");
            let sig_path = dir.path().join("sig.sshsig");
            std::fs::write(&allowed_signers, format!("maple@local {pubkey}\n")).unwrap();
            let pem = format!(
                "-----BEGIN SSH SIGNATURE-----\n{}\n-----END SSH SIGNATURE-----\n",
                B64_STD.encode(&sshsig_bytes)
            );
            std::fs::write(&sig_path, pem).unwrap();

            let mut child = std::process::Command::new("ssh-keygen")
                .args([
                    "-Y",
                    "verify",
                    "-f",
                    allowed_signers.to_str().unwrap(),
                    "-I",
                    "maple@local",
                    "-n",
                    EXE0_NAMESPACE,
                    "-s",
                    sig_path.to_str().unwrap(),
                ])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            use std::io::Write;
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(&payload_bytes)
                .unwrap();
            let verify = child.wait_with_output().unwrap();
            assert!(
                verify.status.success(),
                "OpenSSH ssh-keygen -Y verify failed: stdout={} stderr={}",
                String::from_utf8_lossy(&verify.stdout),
                String::from_utf8_lossy(&verify.stderr),
            );
        }
    }

    #[test]
    fn exe1_token_validation_and_redaction() {
        assert!(ExeDevCredential::from_exe1_token("bad-token").is_err());
        assert!(ExeDevCredential::from_exe1_token("exe1.short").is_err());
        let cred = ExeDevCredential::from_exe1_token("  exe1.abcdef0123456789xyz  ").unwrap();
        assert_eq!(cred.auth_mode(), "exe1_token");
        assert!(!format!("{cred:?}").contains("abcdef0123456789xyz"));
        assert_eq!(
            cred.bearer_token(100).unwrap().as_str(),
            "exe1.abcdef0123456789xyz"
        );
    }

    #[test]
    fn parse_ndjson_and_json_exec_responses_and_repeated_rm() {
        let ndjson = format!(
            "{{\"stdout\":\"{}\"}}\n{{\"stderr\":\"{}\"}}\n{{\"exit_code\":0}}\n",
            B64_STD.encode("hello world\n"),
            B64_STD.encode("warn\n")
        );
        let parsed = parse_exec_response(200, "application/x-ndjson", None, &ndjson);
        assert_eq!(parsed.exit_code, 0);
        assert_eq!(parsed.stdout, "hello world\n");
        assert_eq!(parsed.stderr, "warn\n");

        let repeated_rm =
            "{\"vm_name\":\"maple-1\",\"status\":\"not_found\"}\n{\"error\":\"vm not_found\"}\n";
        let rm_resp = parse_exec_response(200, "application/json", Some(1), repeated_rm);
        assert!(is_rm_not_found(&rm_resp));
    }

    #[test]
    fn parse_ls_json_filters_maple_work_tag_and_keys_on_pool_and_vm() {
        let raw = r#"{
          "vms": [
            {
              "vm_name": "maple-dev-1",
              "pool_id": "pool-dal-1",
              "region": "dal",
              "region_display": "Dallas",
              "status": "paused",
              "tags": ["maple-work", "dev"]
            },
            {
              "vm_name": "unrelated-box",
              "pool_id": "pool-dal-1",
              "region": "dal",
              "region_display": "Dallas",
              "status": "running",
              "tags": ["other"]
            }
          ]
        }"#;
        let filtered = parse_ls_json(raw, Some(MAPLE_WORK_TAG)).unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].resource_key, "pool-dal-1:maple-dev-1");
        assert_eq!(filtered[0].region_display.as_deref(), Some("Dallas"));
        assert_eq!(filtered[0].power_state, ProviderPowerState::Paused);
        assert_eq!(
            vm_name_from_resource_key(&filtered[0].resource_key).unwrap(),
            "maple-dev-1"
        );
    }

    #[test]
    fn parse_resume_outcome_handles_string_and_bool_cold_booted() {
        assert!(!parse_resume_outcome(r#"{"cold_booted":"false"}"#).cold_booted);
        assert!(parse_resume_outcome(r#"{"cold_booted":"true"}"#).cold_booted);
        assert!(parse_resume_outcome(r#"{"cold_booted":true}"#).cold_booted);
    }

    #[test]
    fn validate_vm_name_rejects_shell_metacharacters() {
        assert!(validate_vm_name("maple-box-1").is_ok());
        assert!(validate_vm_name("bad;rm -rf /").is_err());
        assert!(validate_vm_name("-leading").is_err());
        assert!(validate_vm_name("UPPER").is_err());
    }

    #[test]
    fn exe0_credential_starts_unverified_and_tracks_verification_and_label() {
        let mut cred = ExeDevCredential::generate_exe0().unwrap();
        assert!(!cred.is_verified());
        assert_eq!(cred.account_label(), None);
        cred.mark_verified(Some("dev@maple.ai".into()));
        assert!(cred.is_verified());
        assert_eq!(cred.account_label(), Some("dev@maple.ai"));
        let roundtrip =
            ExeDevCredential::from_secret_payload(&cred.to_secret_payload().unwrap()).unwrap();
        assert!(roundtrip.is_verified());
        assert_eq!(roundtrip.account_label(), Some("dev@maple.ai"));
    }

    #[tokio::test]
    async fn exe1_delete_does_not_issue_rm_when_vm_missing_from_ls() {
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_cmds: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = Arc::clone(&seen_cmds);

        let server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if let Some((_, body)) = req.split_once("\r\n\r\n") {
                    seen_clone.lock().unwrap().push(body.trim().to_owned());
                }
                let body = r#"{"vms":[]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        let cred = ExeDevCredential::from_exe1_token("exe1.abcdef0123456789xyz").unwrap();
        let provider = ExeDevProvider::with_url(cred, format!("http://{addr}/exec")).unwrap();
        provider.delete_resource("pool-1:missing-vm").await.unwrap();

        server.abort();
        let cmds = seen_cmds.lock().unwrap().clone();
        assert_eq!(cmds, vec!["ls --json".to_owned()]);
    }
}
