//! Caller-owned identities for Maple's dedicated attested inference endpoint.
//!
//! Changing a node's measured release requires reviewing these pins before the
//! node update. DNS, the API credential, or a server-supplied release reference
//! never authorizes a new measurement. This is ordinary attested HTTPS using
//! Tinfoil's direct V3 path; it does not use shared-router discovery.
//!
//! Tinfoil's verifier authenticates the hardware evidence and proves that the
//! guest runs a signed release of the pinned repository. [`MaplePolicy`] then
//! narrows that to the exact releases approved here.

use crate::inference::{InferenceSurface, WorkloadClass};
use crate::provider_registry::MapleInstanceId;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::fmt;
use tinfoil::verifier::{Measurement, ReferenceSource, Register, VerifiedFacts};
use tinfoil::Trust;
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

/// Message-level domain separation label for intra-node data-parallel rank
/// affinity on dedicated Maple DEP deployments (e.g. DEP4 on i03/i04).
const MAPLE_DP_RANK_V1_LABEL: &[u8] = b"opensecret/maple-dp-rank/v1";

/// HKDF-SHA256 info label used to derive the 32-byte enclave-keyed HMAC key
/// for intra-node data-parallel rank affinity. Deterministic across all Nitro
/// Enclave replicas sharing `enclave_key`, while unpredictable to clients.
pub(crate) const MAPLE_DP_RANK_HMAC_KEY_INFO: &[u8] = b"opensecret/maple-dp-rank-hmac/v1";

/// Derives the 32-byte deterministic HMAC key for DP-rank affinity from the
/// shared enclave key via HKDF-SHA256.
pub(crate) fn derive_dp_rank_hmac_key(
    enclave_key: &[u8],
) -> Result<[u8; 32], crate::encrypt::EncryptError> {
    crate::encrypt::derive_key(enclave_key, MAPLE_DP_RANK_HMAC_KEY_INFO)
}

/// Maximum bytes hashed from each leading message when deriving a stateless
/// chat-completions prefix affinity key. Keeps CPU overhead bounded to a few
/// microseconds even on 1M-context agentic prompts.
const MAX_DP_PREFIX_HASH_BYTES_PER_MESSAGE: usize = 8192;

/// Upper bound on `max_tokens` / `max_completion_tokens` for explicit
/// thinking-off (`reasoning_effort: "none"`) stateless helper calls (e.g.
/// title/summary generation) left unpinned so vLLM's least-loaded DP balancer
/// spreads them across idle ranks.
const STATELESS_TINY_HELPER_MAX_TOKENS: u64 = 256;
const STATELESS_TINY_HELPER_MAX_MESSAGES: usize = 2;
const STATELESS_TINY_HELPER_MAX_MESSAGES_BYTES: usize = 8 * 1024;

/// Backend-owned identity, address, and approved release set for one guest.
/// Each guest has an independent verifier/client even when its release pins are
/// identical to a replica's. Neither DNS nor request metadata selects this set.
pub(crate) struct MapleEndpoint {
    pub(crate) instance: MapleInstanceId,
    pub(crate) host: &'static str,
    pub(crate) base_url: &'static str,
    /// Intra-node data-parallel rank count for sticky `X-data-parallel-rank`
    /// routing on DEP deployments (`Some(4)` for DEP4), or `None` for TP-only
    /// deployments where all GPUs share one KV cache.
    pub(crate) dp_ranks: Option<u8>,
    current_release: Option<&'static ReleasePin>,
    staged_releases: &'static [ReleasePin],
}

// i01 is a dedicated hardened Gen-2 single-use 4x B300 TP4 guest serving
// `inkling-2-small-uncensored` (`cvm-version: 0.15.9+gpu`, FORMAT_V3
// `Trust::EmbeddedConfig`). `dp_ranks` is `None` because TP4 shares a single
// KV cache across all 4 GPUs.
const I01_ENDPOINT: MapleEndpoint = MapleEndpoint {
    instance: MapleInstanceId::I01,
    host: "i01.tfinf.maple.ai",
    base_url: "https://i01.tfinf.maple.ai",
    dp_ranks: None,
    current_release: Some(&I01_CURRENT_RELEASE),
    staged_releases: &[],
};
// i02 is a dedicated hardened Gen-2 single-use 4x B300 DEP4 (`TP1+DP4+EP4`)
// guest on `titanium-7` serving stock `deepseek-v4-1-flash-1214`
// (`MaplePrivacyLabs/inference-deepseek@v0.3.0`, `cvm-version: 0.15.9+gpu`,
// FORMAT_V3 `Trust::EmbeddedConfig`).
const I02_ENDPOINT: MapleEndpoint = MapleEndpoint {
    instance: MapleInstanceId::I02,
    host: "i02.tfinf.maple.ai",
    base_url: "https://i02.tfinf.maple.ai",
    dp_ranks: Some(4),
    current_release: Some(&I02_CURRENT_RELEASE),
    staged_releases: &[],
};
// i03 (`titanium-5`) and i04 (`titanium-5`) are dedicated hardened Gen-2
// single-use 4x B300 DEP4 (`TP1+DP4+EP4`) guests using `cvm-version: 0.15.9+gpu`
// and FORMAT_V3 `Trust::EmbeddedConfig`. i03 serves stock
// `deepseek-v4-1-flash-1214` in 50/50 cross-host HA with i02 (`titanium-7`),
// and i04 serves `deepseek-v4-1-flash-1214-uncensored` (staging `v0.1.1` for
// Stage D in-place update without an extra EIF cycle).
const I03_ENDPOINT: MapleEndpoint = MapleEndpoint {
    instance: MapleInstanceId::I03,
    host: "i03.tfinf.maple.ai",
    base_url: "https://i03.tfinf.maple.ai",
    dp_ranks: Some(4),
    current_release: Some(&I03_CURRENT_RELEASE),
    staged_releases: &[],
};
const I04_ENDPOINT: MapleEndpoint = MapleEndpoint {
    instance: MapleInstanceId::I04,
    host: "i04.tfinf.maple.ai",
    base_url: "https://i04.tfinf.maple.ai",
    dp_ranks: Some(4),
    current_release: Some(&I04_CURRENT_RELEASE),
    staged_releases: &[I04_STAGED_V0_1_1_RELEASE],
};

pub(crate) const fn endpoint(instance: MapleInstanceId) -> &'static MapleEndpoint {
    match instance {
        MapleInstanceId::I01 => &I01_ENDPOINT,
        MapleInstanceId::I02 => &I02_ENDPOINT,
        MapleInstanceId::I03 => &I03_ENDPOINT,
        MapleInstanceId::I04 => &I04_ENDPOINT,
    }
}

/// Every compiled guest, in instance order.
pub(crate) fn endpoints() -> [&'static MapleEndpoint; 4] {
    MapleInstanceId::ALL.map(endpoint)
}

/// Remove caller-controlled engine policy from Maple's direct vLLM requests.
///
/// `priority` orders the node's scheduler. `mm_processor_kwargs` and
/// `media_io_kwargs` set how the node loads and preprocesses media. vLLM
/// honors those two per request only under `--trust-request-mm-kwargs`, whose
/// help text warns that they change multimodal preprocessing resource usage
/// and that the flag is for trusted API clients only
/// (`vllm/entrypoints/common/cli_args.py`). A dedicated node may enable it
/// because this backend is its only client, so a caller's values must never
/// pass through. Each is a top-level request field: the same names inside
/// messages, content parts, tools or template arguments are caller data.
///
/// vLLM reads media cache identifiers from the content part's own `uuid`,
/// independently of the backend-owned KV cache salt. Do not recursively remove
/// UUIDs: tool arguments, schemas, text, and nested application data belong to
/// the caller. This follows the media parser in vLLM db9527a4, including its
/// shorthand media fields without `type` and media fields paired with a UUID
/// under another type.
pub(crate) fn sanitize_completion_request(body: &mut serde_json::Value) {
    let Some(body) = body.as_object_mut() else {
        return;
    };
    body.remove("priority");
    body.remove("mm_processor_kwargs");
    body.remove("media_io_kwargs");

    let Some(messages) = body
        .get_mut("messages")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return;
    };
    for message in messages {
        let Some(parts) = message
            .get_mut("content")
            .and_then(serde_json::Value::as_array_mut)
        else {
            continue;
        };
        for part in parts {
            let Some(part) = part.as_object_mut() else {
                continue;
            };
            let is_media = matches!(
                part.get("type").and_then(serde_json::Value::as_str),
                Some(
                    "image_url"
                        | "input_image"
                        | "image_pil"
                        | "image_embeds"
                        | "audio_url"
                        | "input_audio"
                        | "audio_embeds"
                        | "video_url"
                        | "video_embeds"
                )
            ) || [
                "image_url",
                "image_pil",
                "image_embeds",
                "audio_url",
                "input_audio",
                "audio_embeds",
                "video_url",
                "video_embeds",
            ]
            .iter()
            .any(|field| part.contains_key(*field));
            if is_media {
                part.remove("uuid");
            }
        }
    }
}

/// Source key used to compute a tenant-salted sticky `X-data-parallel-rank`
/// header for dedicated Maple DEP guests.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DpRoutingKey<'a> {
    ConversationId(Uuid),
    PromptCacheKey(&'a str),
    PrefixHash([u8; 32]),
    AccountOnly,
}

/// Computes the server-owned `X-data-parallel-rank` (`0..dp_ranks`) for a
/// dedicated Maple DEP guest, or `None` when the request should stay unpinned
/// (letting vLLM's least-loaded `DPLBAsyncMPClient` pick the least-busy rank).
///
/// Unpinned (`None`) cases:
/// - Non-DP guests (`dp_ranks` is `None` or `<= 1`, e.g. TP-only `i01`/`i02`).
/// - Background/internal helpers (`auto:utility`, `auto:vision`, title/summary,
///   compaction, image description) so stateless helpers never queue behind a
///   busy session rank.
/// - Explicit thinking-off tiny helpers (`reasoning_effort == "none"` with
///   `max_tokens` or `max_completion_tokens <= 256`).
///
/// Sticky affinity hierarchy (ALWAYS salted with `account_uuid` via
/// HMAC-SHA256 keyed with the enclave-derived DP rank key so clients cannot
/// predict or correlate another tenant's rank; separate provider cache salts
/// remain the cross-tenant KV isolation boundary when accounts share a rank):
/// 1. Responses API `conversation_id`
/// 2. Non-empty request `prompt_cache_key`
/// 3. SHA-256 of the leading conversation prefix (first system/developer
///    message + first non-system message, bounded to 8 KiB each) so Turn 1 and
///    Turn 2..N of the same Chat Completions session hit the same rank while
///    concurrent sessions of the same account spread across ranks
/// 4. Account UUID fallback
pub(crate) fn select_data_parallel_rank(
    instance: MapleInstanceId,
    dp_rank_hmac_key: &[u8; 32],
    account_uuid: Uuid,
    surface: InferenceSurface,
    workload_class: WorkloadClass,
    conversation_id: Option<Uuid>,
    request_body: &serde_json::Value,
) -> Option<u8> {
    let dp_ranks = endpoint(instance).dp_ranks.filter(|&ranks| ranks > 1)?;
    if workload_class == WorkloadClass::Background || surface == InferenceSurface::Internal {
        return None;
    }
    let body_obj = request_body.as_object();
    let key = if let Some(conversation_id) = conversation_id {
        DpRoutingKey::ConversationId(conversation_id)
    } else if let Some(cache_key) = body_obj
        .and_then(|obj| obj.get("prompt_cache_key"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        DpRoutingKey::PromptCacheKey(cache_key)
    } else if body_obj.is_some_and(is_stateless_tiny_helper) {
        return None;
    } else if let Some(prefix_hash) = body_obj.and_then(leading_messages_prefix_hash) {
        DpRoutingKey::PrefixHash(prefix_hash)
    } else {
        DpRoutingKey::AccountOnly
    };

    Some(derive_dp_rank(
        dp_rank_hmac_key,
        account_uuid,
        &key,
        dp_ranks,
    ))
}

fn is_stateless_tiny_helper(body: &serde_json::Map<String, serde_json::Value>) -> bool {
    let thinking_off = body
        .get("reasoning_effort")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|effort| effort.eq_ignore_ascii_case("none"));
    if !thinking_off {
        return false;
    }
    let token_cap = body
        .get("max_completion_tokens")
        .or_else(|| body.get("max_tokens"))
        .and_then(serde_json::Value::as_u64);
    if token_cap.is_none_or(|cap| cap > STATELESS_TINY_HELPER_MAX_TOKENS) {
        return false;
    }
    if let Some(messages) = body.get("messages").and_then(serde_json::Value::as_array) {
        if messages.len() > STATELESS_TINY_HELPER_MAX_MESSAGES {
            return false;
        }
        let mut total_bytes = 0usize;
        if !value_bytes_within_budget(
            body.get("messages").unwrap(),
            STATELESS_TINY_HELPER_MAX_MESSAGES_BYTES,
            &mut total_bytes,
        ) {
            return false;
        }
    }
    true
}

fn value_bytes_within_budget(value: &serde_json::Value, budget: usize, used: &mut usize) -> bool {
    let add = match value {
        serde_json::Value::Null => 4,
        serde_json::Value::Bool(b) => {
            if *b {
                4
            } else {
                5
            }
        }
        serde_json::Value::Number(_) => 8,
        serde_json::Value::String(s) => s.len().saturating_add(2),
        serde_json::Value::Array(items) => {
            *used = used.saturating_add(2);
            if *used > budget {
                return false;
            }
            for item in items {
                if !value_bytes_within_budget(item, budget, used) {
                    return false;
                }
            }
            return true;
        }
        serde_json::Value::Object(map) => {
            *used = used.saturating_add(2);
            if *used > budget {
                return false;
            }
            for (k, v) in map {
                *used = used.saturating_add(k.len().saturating_add(3));
                if *used > budget {
                    return false;
                }
                if !value_bytes_within_budget(v, budget, used) {
                    return false;
                }
            }
            return true;
        }
    };
    *used = used.saturating_add(add);
    *used <= budget
}

fn leading_messages_prefix_hash(
    body: &serde_json::Map<String, serde_json::Value>,
) -> Option<[u8; 32]> {
    let messages = body.get("messages")?.as_array()?;
    let mut first_system: Option<&serde_json::Map<String, serde_json::Value>> = None;
    let mut first_non_system: Option<&serde_json::Map<String, serde_json::Value>> = None;

    for message in messages {
        let Some(obj) = message.as_object() else {
            continue;
        };
        let role = obj
            .get("role")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        if matches!(role, "system" | "developer") {
            if first_system.is_none() && first_non_system.is_none() {
                first_system = Some(obj);
            }
        } else {
            first_non_system = Some(obj);
            break;
        }
    }

    // Require at least one non-system message so different chats sharing the
    // same app system prompt spread across ranks; fall back to account-only
    // if the payload has no non-system turn yet.
    let first_non_system = first_non_system?;
    let mut hasher = Sha256::new();
    for msg in first_system
        .into_iter()
        .chain(std::iter::once(first_non_system))
    {
        let role = msg
            .get("role")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        hasher.update(role.as_bytes());
        hasher.update([0]);
        let mut remaining = MAX_DP_PREFIX_HASH_BYTES_PER_MESSAGE;
        if let Some(content) = msg.get("content") {
            hash_content_bounded(&mut hasher, content, &mut remaining);
        }
        hasher.update([0xff]);
    }
    Some(hasher.finalize().into())
}

fn hash_content_bounded(hasher: &mut Sha256, content: &serde_json::Value, remaining: &mut usize) {
    if *remaining == 0 {
        return;
    }
    match content {
        serde_json::Value::String(text) => {
            let take = text.len().min(*remaining);
            hasher.update(&text.as_bytes()[..take]);
            *remaining -= take;
        }
        serde_json::Value::Array(parts) => {
            for part in parts {
                if *remaining == 0 {
                    break;
                }
                if let Some(obj) = part.as_object() {
                    if let Some(text) = obj.get("text").and_then(serde_json::Value::as_str) {
                        let take = text.len().min(*remaining);
                        hasher.update(&text.as_bytes()[..take]);
                        *remaining -= take;
                    } else if let Some(part_type) =
                        obj.get("type").and_then(serde_json::Value::as_str)
                    {
                        let take = part_type.len().min(*remaining);
                        hasher.update(&part_type.as_bytes()[..take]);
                        *remaining -= take;
                    }
                } else if let Some(text) = part.as_str() {
                    let take = text.len().min(*remaining);
                    hasher.update(&text.as_bytes()[..take]);
                    *remaining -= take;
                }
                hasher.update([0x1f]);
            }
        }
        _ => {}
    }
}

fn derive_dp_rank(
    dp_rank_hmac_key: &[u8; 32],
    account_uuid: Uuid,
    key: &DpRoutingKey<'_>,
    dp_ranks: u8,
) -> u8 {
    let mut hmac =
        HmacSha256::new_from_slice(dp_rank_hmac_key).expect("HMAC-SHA256 accepts 32-byte keys");
    hmac.update(MAPLE_DP_RANK_V1_LABEL);
    hmac.update(&[0]);
    hmac.update(account_uuid.as_bytes());
    hmac.update(&[0]);
    match key {
        DpRoutingKey::ConversationId(id) => {
            hmac.update(b"conv\0");
            hmac.update(id.as_bytes());
        }
        DpRoutingKey::PromptCacheKey(cache_key) => {
            hmac.update(b"cache_key\0");
            hmac.update(cache_key.as_bytes());
        }
        DpRoutingKey::PrefixHash(hash) => {
            hmac.update(b"prefix\0");
            hmac.update(hash);
        }
        DpRoutingKey::AccountOnly => {
            hmac.update(b"account\0");
        }
    }
    let digest = hmac.finalize().into_bytes();
    let sample = u64::from_be_bytes(digest[..8].try_into().expect("SHA-256 digest is 32 bytes"));
    (sample % u64::from(dp_ranks)) as u8
}

enum ReleasePin {
    /// Legacy `attestation-collaterals/v2` GitHub release pin (retained for
    /// policy unit tests after all four production guests moved to V3).
    #[allow(dead_code)]
    LegacyV2 {
        repo: &'static str,
        tag: &'static str,
        digest: &'static str,
        /// The AMD SEV-SNP launch measurement of the release. Every guest is an
        /// AMD host; a TDX guest is never approved, so no TDX registers are pinned.
        snp_launch: &'static str,
    },
    /// `attestation-collaterals/v3` embedded canonical config pin (0.15.9+gpu
    /// deployments such as i03/i04). The verifier binds `HOST_DATA` to
    /// `canonical_config`, verifies the CVM runtime manifest, and authenticates
    /// every container image's GHCR Sigstore provenance from the config itself.
    EmbeddedConfigV3 {
        /// Versioned config identity in `/org/project/revision` form.
        name: &'static str,
        /// Exact canonical JSON bytes of the deployed `tinfoil-config.json`.
        canonical_config: &'static [u8],
        /// Lowercase SHA-256 hex digest of `canonical_config` (`HOST_DATA`).
        config_digest: &'static str,
        /// Pinned Tinfoil CVM runtime repository (`tinfoilsh/cvmimage`).
        runtime_repo: &'static str,
        /// Pinned Tinfoil CVM runtime tag (e.g. `v0.15.9`).
        runtime_tag: &'static str,
        /// Lowercase SHA-256 hex digest of the runtime manifest.
        runtime_digest: &'static str,
        /// The AMD SEV-SNP launch measurement of the release. TDX is never approved.
        snp_launch: &'static str,
    },
}

// Keep each guest's release pins independent, even while replicas run the same
// artifact. A staged i02 update must never broaden i01's attestation policy.
// These identify the published artifact and its launch measurement, not a
// cached live quote. Remove retired entries after rollout completes.
//
// Hardened Gen-2 single-use 4x B300 TP4 release serving Ben v4 Inkling 2 Small
// Uncensored (`benthecarman/Inkling-2-Small-uncensored@71d34fec...`) as
// `inkling-2-small-uncensored`
// (`MaplePrivacyLabs/inference-inkling-2-small-uncensored@v0.14.0`,
// `cvm-version: 0.15.9+gpu`).
const I01_CURRENT_RELEASE: ReleasePin = ReleasePin::EmbeddedConfigV3 {
    name: "/mapleprivacylabs/inference-inkling-2-small-uncensored/v0.14.0",
    canonical_config: include_bytes!(
        "maple_inference_configs/inference-inkling-2-small-uncensored-v0.14.0.canonical.json"
    ),
    config_digest: "4d47b86c2632c16204a0ef29f50a0654646dd519fd7974a5a6cb8160fbcc7f3a",
    runtime_repo: "tinfoilsh/cvmimage",
    runtime_tag: "v0.15.9",
    runtime_digest: "f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c",
    snp_launch: "12d98a61423b818fe31df99ebc4b952a235e087e0c0d8bf3febb7a0aaa9b37b722589f7ac060b9d140236963553680a4",
};

// Hardened Gen-2 single-use 4x B300 DEP4 (`TP1+DP4+EP4`) release serving
// `deepseek-ai/DeepSeek-V4.1-Flash-1214` as `deepseek-v4-1-flash-1214`
// (`MaplePrivacyLabs/inference-deepseek@v0.3.0`, `cvm-version: 0.15.9+gpu`).
const I02_CURRENT_RELEASE: ReleasePin = ReleasePin::EmbeddedConfigV3 {
    name: "/mapleprivacylabs/inference-deepseek/v0.3.0",
    canonical_config: include_bytes!(
        "maple_inference_configs/inference-deepseek-v0.3.0.canonical.json"
    ),
    config_digest: "238c671f3ec59191e58d90254b0aaff073fe8a0fe0631ee642eade74718482e2",
    runtime_repo: "tinfoilsh/cvmimage",
    runtime_tag: "v0.15.9",
    runtime_digest: "f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c",
    snp_launch: "12d98a61423b818fe31df99ebc4b952a235e087e0c0d8bf3febb7a0aaa9b37b722589f7ac060b9d140236963553680a4",
};

// Hardened Gen-2 single-use 4x B300 DEP4 (`TP1+DP4+EP4`) release on i03
// (`titanium-5`), matching i02 (`titanium-7`) for 50/50 cross-host HA serving
// `deepseek-ai/DeepSeek-V4.1-Flash-1214` as `deepseek-v4-1-flash-1214`
// (`MaplePrivacyLabs/inference-deepseek@v0.3.0`, `cvm-version: 0.15.9+gpu`).
const I03_CURRENT_RELEASE: ReleasePin = ReleasePin::EmbeddedConfigV3 {
    name: "/mapleprivacylabs/inference-deepseek/v0.3.0",
    canonical_config: include_bytes!(
        "maple_inference_configs/inference-deepseek-v0.3.0.canonical.json"
    ),
    config_digest: "238c671f3ec59191e58d90254b0aaff073fe8a0fe0631ee642eade74718482e2",
    runtime_repo: "tinfoilsh/cvmimage",
    runtime_tag: "v0.15.9",
    runtime_digest: "f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c",
    snp_launch: "12d98a61423b818fe31df99ebc4b952a235e087e0c0d8bf3febb7a0aaa9b37b722589f7ac060b9d140236963553680a4",
};

// Hardened Gen-2 single-use 4x B300 DEP4 (`TP1+DP4+EP4`, BF16 attention)
// release serving Ben's `benthecarman/DeepSeek-V4.1-Flash-1214-uncensored@3f350fa8`
// as `deepseek-v4-1-flash-1214-uncensored`
// (`MaplePrivacyLabs/inference-deepseek-1214-uncensored@v0.1.0`,
// `cvm-version: 0.15.9+gpu`).
const I04_CURRENT_RELEASE: ReleasePin = ReleasePin::EmbeddedConfigV3 {
    name: "/mapleprivacylabs/inference-deepseek-1214-uncensored/v0.1.0",
    canonical_config: include_bytes!(
        "maple_inference_configs/inference-deepseek-1214-uncensored-v0.1.0.canonical.json"
    ),
    config_digest: "2c0e5be7128f29c4d3a815e9f934e74a80e6e231c6f03a9af5da114862848255",
    runtime_repo: "tinfoilsh/cvmimage",
    runtime_tag: "v0.15.9",
    runtime_digest: "f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c",
    snp_launch: "12d98a61423b818fe31df99ebc4b952a235e087e0c0d8bf3febb7a0aaa9b37b722589f7ac060b9d140236963553680a4",
};

// Staged Stage D update for i04 (`MaplePrivacyLabs/inference-deepseek-1214-uncensored@v0.1.1`)
// adding Phase 6 security & correctness patches (0107 CVE-2026-154355 ReDoS, 0063/0067, 0108/0109).
const I04_STAGED_V0_1_1_RELEASE: ReleasePin = ReleasePin::EmbeddedConfigV3 {
    name: "/mapleprivacylabs/inference-deepseek-1214-uncensored/v0.1.1",
    canonical_config: include_bytes!(
        "maple_inference_configs/inference-deepseek-1214-uncensored-v0.1.1.canonical.json"
    ),
    config_digest: "e75f0010f8f365fd3402a28d2d21377bcdaf06d55805fa829634beff3b8fe65f",
    runtime_repo: "tinfoilsh/cvmimage",
    runtime_tag: "v0.15.9",
    runtime_digest: "f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c",
    snp_launch: "12d98a61423b818fe31df99ebc4b952a235e087e0c0d8bf3febb7a0aaa9b37b722589f7ac060b9d140236963553680a4",
};

/// One release a guest may run: either a legacy V2 GitHub release or a V3
/// embedded canonical config, together with the launch measurement the hardware
/// must report.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum ApprovedRelease {
    LegacyV2 {
        repo: &'static str,
        tag: &'static str,
        digest: &'static str,
        snp_launch: Register,
    },
    EmbeddedConfigV3 {
        name: &'static str,
        canonical_config: &'static [u8],
        config_digest: &'static str,
        runtime_repo: &'static str,
        runtime_tag: &'static str,
        runtime_digest: &'static str,
        snp_launch: Register,
    },
}

impl fmt::Debug for ApprovedRelease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LegacyV2 {
                repo,
                tag,
                digest,
                snp_launch,
            } => f
                .debug_struct("LegacyV2")
                .field("repo", repo)
                .field("tag", tag)
                .field("digest", digest)
                .field("snp_launch", snp_launch)
                .finish(),
            Self::EmbeddedConfigV3 {
                name,
                canonical_config,
                config_digest,
                runtime_repo,
                runtime_tag,
                runtime_digest,
                snp_launch,
            } => f
                .debug_struct("EmbeddedConfigV3")
                .field("name", name)
                .field(
                    "canonical_config",
                    &format_args!("[{} bytes]", canonical_config.len()),
                )
                .field("config_digest", config_digest)
                .field("runtime_repo", runtime_repo)
                .field("runtime_tag", runtime_tag)
                .field("runtime_digest", runtime_digest)
                .field("snp_launch", snp_launch)
                .finish(),
        }
    }
}

/// The complete set of releases one guest may run. It is built once from the
/// compiled pins and never changes, so initialization, recovery and renewal
/// all verify against the same list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MaplePolicy {
    approved: Vec<ApprovedRelease>,
}

/// A compiled pin that is not a usable release identity.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct InvalidMaplePolicy;

/// The guest verified, but as a release this policy does not approve.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("verified release is not approved for this guest")]
pub(crate) struct ReleaseNotApproved;

fn is_lower_hex_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_versioned_config_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix('/') else {
        return false;
    };
    let mut parts = rest.split('/');
    let (Some(org), Some(project), Some(rev), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let is_slug = |part: &str| {
        !part.is_empty()
            && part.len() <= 63
            && part.split('-').all(|group| {
                !group.is_empty()
                    && group
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            })
    };
    let is_revision = !rev.is_empty()
        && rev.len() <= 128
        && rev
            .bytes()
            .next()
            .is_some_and(|first| first.is_ascii_alphanumeric())
        && rev
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    is_slug(org) && is_slug(project) && is_revision
}

impl MaplePolicy {
    fn new(
        pins: impl IntoIterator<Item = &'static ReleasePin>,
    ) -> Result<Self, InvalidMaplePolicy> {
        let approved = pins
            .into_iter()
            .map(|pin| match pin {
                ReleasePin::LegacyV2 {
                    repo,
                    tag,
                    digest,
                    snp_launch,
                } => {
                    let well_formed =
                        !repo.is_empty() && !tag.is_empty() && is_lower_hex_sha256(digest);
                    let snp_launch = snp_launch.parse::<Register>();
                    match (well_formed, snp_launch) {
                        (true, Ok(snp_launch)) => Ok(ApprovedRelease::LegacyV2 {
                            repo,
                            tag,
                            digest,
                            snp_launch,
                        }),
                        _ => Err(InvalidMaplePolicy),
                    }
                }
                ReleasePin::EmbeddedConfigV3 {
                    name,
                    canonical_config,
                    config_digest,
                    runtime_repo,
                    runtime_tag,
                    runtime_digest,
                    snp_launch,
                } => {
                    let digest_matches_bytes = !canonical_config.is_empty()
                        && is_lower_hex_sha256(config_digest)
                        && hex::encode(Sha256::digest(canonical_config)) == *config_digest;
                    let well_formed = is_versioned_config_name(name)
                        && digest_matches_bytes
                        && !runtime_repo.is_empty()
                        && !runtime_tag.is_empty()
                        && is_lower_hex_sha256(runtime_digest);
                    let snp_launch = snp_launch.parse::<Register>();
                    match (well_formed, snp_launch) {
                        (true, Ok(snp_launch)) => Ok(ApprovedRelease::EmbeddedConfigV3 {
                            name,
                            canonical_config,
                            config_digest,
                            runtime_repo,
                            runtime_tag,
                            runtime_digest,
                            snp_launch,
                        }),
                        _ => Err(InvalidMaplePolicy),
                    }
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { approved })
    }

    /// Trust configurations to attempt when verifying this guest, in approval
    /// order and without duplicates. Legacy V2 releases use `Trust::repo`; V3
    /// embedded-config releases use `Trust::EmbeddedConfig`.
    pub(crate) fn trust_modes(&self) -> Vec<Trust> {
        let mut seen_repos: Vec<&'static str> = Vec::new();
        let mut seen_configs: Vec<(&'static str, &'static str)> = Vec::new();
        let mut modes = Vec::new();
        for release in &self.approved {
            match release {
                ApprovedRelease::LegacyV2 { repo, .. } => {
                    if !seen_repos.contains(repo) {
                        seen_repos.push(*repo);
                        modes.push(Trust::repo(*repo));
                    }
                }
                ApprovedRelease::EmbeddedConfigV3 {
                    name,
                    canonical_config,
                    config_digest,
                    ..
                } => {
                    let key = (*name, *config_digest);
                    if !seen_configs.contains(&key) {
                        seen_configs.push(key);
                        modes.push(Trust::EmbeddedConfig {
                            name: Some((*name).to_owned()),
                            bytes: canonical_config.to_vec(),
                        });
                    }
                }
            }
        }
        modes
    }

    /// Legacy V2 repositories in approval order, without duplicates.
    #[cfg(test)]
    pub(crate) fn repos(&self) -> Vec<&'static str> {
        let mut repos = Vec::new();
        for release in &self.approved {
            if let ApprovedRelease::LegacyV2 { repo, .. } = release {
                if !repos.contains(repo) {
                    repos.push(*repo);
                }
            }
        }
        repos
    }

    /// Accept a verification only when the complete identity tuple and the
    /// SEV-SNP launch measurement the hardware signed all belong to one
    /// approved release. Fields of two different releases never combine, and
    /// V2 and V3 documents never cross-match.
    pub(crate) fn check(&self, verified: &VerifiedFacts) -> Result<(), ReleaseNotApproved> {
        let Measurement::SevSnp { launch } = verified.enclave_measurement() else {
            return Err(ReleaseNotApproved);
        };
        if let Some(config) = verified.config() {
            let Some(runtime) = verified.runtime() else {
                return Err(ReleaseNotApproved);
            };
            self.check_embedded_v3_identity(
                config.source,
                config.name.as_deref(),
                &config.digest,
                runtime.repo.as_deref(),
                runtime.tag.as_deref(),
                &runtime.digest,
                verified.config_repo(),
                verified.code_tag(),
                verified.code_digest(),
                launch,
            )
        } else {
            self.check_identity(
                verified.config_repo(),
                verified.code_tag(),
                verified.code_digest(),
                launch,
            )
        }
    }

    fn check_identity(
        &self,
        repo: &str,
        tag: &str,
        digest: &str,
        snp_launch: &Register,
    ) -> Result<(), ReleaseNotApproved> {
        let digest = digest.strip_prefix("sha256:").unwrap_or(digest);
        self.approved
            .iter()
            .any(|release| match release {
                ApprovedRelease::LegacyV2 {
                    repo: approved_repo,
                    tag: approved_tag,
                    digest: approved_digest,
                    snp_launch: approved_launch,
                } => {
                    *approved_repo == repo
                        && *approved_tag == tag
                        && *approved_digest == digest
                        && approved_launch == snp_launch
                }
                ApprovedRelease::EmbeddedConfigV3 { .. } => false,
            })
            .then_some(())
            .ok_or(ReleaseNotApproved)
    }

    #[allow(clippy::too_many_arguments)]
    fn check_embedded_v3_identity(
        &self,
        config_source: ReferenceSource,
        config_name: Option<&str>,
        config_digest: &str,
        runtime_repo: Option<&str>,
        runtime_tag: Option<&str>,
        runtime_digest: &str,
        verified_repo: &str,
        verified_tag: &str,
        verified_digest: &str,
        snp_launch: &Register,
    ) -> Result<(), ReleaseNotApproved> {
        if config_source != ReferenceSource::Embedded {
            return Err(ReleaseNotApproved);
        }
        let config_digest = config_digest
            .strip_prefix("sha256:")
            .unwrap_or(config_digest);
        let runtime_digest = runtime_digest
            .strip_prefix("sha256:")
            .unwrap_or(runtime_digest);
        let verified_digest = verified_digest
            .strip_prefix("sha256:")
            .unwrap_or(verified_digest);
        self.approved
            .iter()
            .any(|release| match release {
                ApprovedRelease::EmbeddedConfigV3 {
                    name: approved_name,
                    config_digest: approved_config_digest,
                    runtime_repo: approved_runtime_repo,
                    runtime_tag: approved_runtime_tag,
                    runtime_digest: approved_runtime_digest,
                    snp_launch: approved_launch,
                    ..
                } => {
                    config_name == Some(*approved_name)
                        && *approved_config_digest == config_digest
                        && runtime_repo == Some(*approved_runtime_repo)
                        && runtime_tag == Some(*approved_runtime_tag)
                        && *approved_runtime_digest == runtime_digest
                        && *approved_runtime_repo == verified_repo
                        && *approved_runtime_tag == verified_tag
                        && *approved_runtime_digest == verified_digest
                        && approved_launch == snp_launch
                }
                ApprovedRelease::LegacyV2 { .. } => false,
            })
            .then_some(())
            .ok_or(ReleaseNotApproved)
    }
}

impl MapleEndpoint {
    /// The verifier policy for this guest's approved releases.
    ///
    /// A guest with none is unconfigured: it has no policy, so it gets no
    /// verifier and no network initialization. This is distinct from a
    /// malformed configured policy, which remains a startup error.
    pub(crate) fn direct_policy(&self) -> Result<Option<MaplePolicy>, InvalidMaplePolicy> {
        let policy = MaplePolicy::new(
            self.current_release
                .into_iter()
                .chain(self.staged_releases.iter()),
        )?;
        Ok((!policy.approved.is_empty()).then_some(policy))
    }
}

#[cfg(test)]
pub(crate) fn empty_policy_for_test() -> MaplePolicy {
    MaplePolicy {
        approved: Vec::new(),
    }
}

#[cfg(test)]
pub(crate) fn unpinned_endpoint_for_test() -> &'static MapleEndpoint {
    static UNPINNED: MapleEndpoint = MapleEndpoint {
        instance: MapleInstanceId::I04,
        host: "i04.tfinf.maple.ai",
        base_url: "https://i04.tfinf.maple.ai",
        dp_ranks: Some(4),
        current_release: None,
        staged_releases: &[],
    };
    &UNPINNED
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn completion_policy_strips_priority_without_changing_sampling_or_tool_data() {
        let mut body = json!({
            "model": "deepseek-v4-1-flash",
            "priority": -1000,
            "temperature": 0.7,
            "top_p": 0.9,
            "max_tokens": 2048,
            "stream": true,
            "stream_options": {"include_usage": true},
            "cache_salt": "backend-owned",
            "reasoning_effort": "high",
            "response_format": {
                "type": "json_schema",
                "json_schema": {
                    "name": "record",
                    "schema": {"properties": {"uuid": {"type": "string"}}}
                }
            },
            "tools": [{"type": "function", "function": {
                "name": "lookup",
                "parameters": {"properties": {
                    "priority": {"type": "number"}, "uuid": {"type": "string"}
                }}
            }}],
            "messages": [
                {"role": "user", "uuid": "message-id", "content": [
                    {"type": "text", "text": "Use uuid and priority", "uuid": "text-metadata"}
                ]},
                {"role": "assistant", "tool_calls": [{"type": "function", "function": {
                    "name": "lookup", "arguments": "{\"uuid\":\"record-id\",\"priority\":1}"
                }}]},
                {"role": "tool", "tool_call_id": "call-1", "content": "{\"uuid\":\"record-id\"}"}
            ]
        });
        let mut expected = body.clone();
        expected.as_object_mut().unwrap().remove("priority");

        sanitize_completion_request(&mut body);

        assert_eq!(body, expected);
    }

    #[test]
    fn completion_policy_strips_request_media_arguments_only_at_the_top_level() {
        const FIELDS: [&str; 2] = ["mm_processor_kwargs", "media_io_kwargs"];
        // Every other place the names can appear is the caller's own data.
        let caller_data = |field: &str| {
            let mut template_arguments = json!({"preserve_thinking": true});
            template_arguments[field] = json!({"template": "data"});
            let mut tool_properties = json!({});
            tool_properties[field] = json!({"type": "object"});
            let mut message = json!({"role": "user", "content": [
                {"type": "text", "text": format!("Describe {field}")},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,AA=="}}
            ]});
            message[field] = json!("message-metadata");
            message["content"][1][field] = json!({"part": "data"});
            message["content"][1]["image_url"][field] = json!({"nested": "data"});
            json!({
                "model": "kimi-k3-1-pro",
                "temperature": 1.0,
                "top_p": 0.95,
                "reasoning_effort": "max",
                "cache_salt": "backend-owned",
                "chat_template_kwargs": template_arguments,
                "tools": [{"type": "function", "function": {
                    "name": "resize",
                    "parameters": {"properties": tool_properties}
                }}],
                "messages": [
                    message,
                    {"role": "assistant", "reasoning": "kept", "tool_calls": [{
                        "id": "functions.resize:0",
                        "type": "function",
                        "function": {
                            "name": "resize",
                            "arguments": format!("{{\"{field}\":{{\"max_pixels\":4}}}}")
                        }
                    }]},
                    {"role": "tool", "tool_call_id": "functions.resize:0", "content": "done"}
                ]
            })
        };

        for field in FIELDS {
            for untrusted in [
                json!({"max_pixels": 1_000_000_000_u64, "num_crops": 4096}),
                json!({"images_kwargs": {"do_resize": false}, "return_tensors": "np"}),
                json!({"video": {"num_frames": 100_000, "fps": 240}}),
                json!({}),
                json!(null),
                json!("caller-chosen"),
                json!([{"size": {"height": 1, "width": 1}}]),
            ] {
                let expected = caller_data(field);
                assert!(expected.get(field).is_none());
                let mut body = expected.clone();
                body[field] = untrusted;

                sanitize_completion_request(&mut body);

                assert!(body.get(field).is_none(), "{field}");
                assert_eq!(body, expected, "{field}");
            }
        }

        // Both at once, with both names also present as caller data.
        let mut expected = caller_data(FIELDS[0]);
        expected["chat_template_kwargs"][FIELDS[1]] = json!({"template": "data"});
        let mut body = expected.clone();
        for field in FIELDS {
            body[field] = json!({"max_pixels": 1});
        }
        sanitize_completion_request(&mut body);
        assert_eq!(body, expected);

        // A request that never named either field is unchanged.
        let mut absent = json!({"model": "kimi-k3-1-pro", "messages": []});
        let expected = absent.clone();
        sanitize_completion_request(&mut absent);
        assert_eq!(absent, expected);
    }

    #[test]
    fn completion_policy_removes_identifiers_from_typed_media_parts() {
        for part in [
            json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,AA==", "detail": "auto"}}),
            json!({"type": "input_image", "image_url": "data:image/png;base64,AA=="}),
            json!({"type": "image_pil", "image_pil": null}),
            json!({"type": "image_embeds", "image_embeds": "tensor"}),
            json!({"type": "audio_url", "audio_url": {"url": "data:audio/wav;base64,AA=="}}),
            json!({"type": "input_audio", "input_audio": {"data": "AA==", "format": "wav"}}),
            json!({"type": "audio_embeds", "audio_embeds": "tensor"}),
            json!({"type": "video_url", "video_url": {"url": "data:video/mp4;base64,AA=="}}),
            json!({"type": "video_embeds", "video_embeds": "tensor"}),
        ] {
            let mut caller_part = part.clone();
            caller_part["uuid"] = json!("caller-chosen-cache-entry");
            let mut body = json!({"messages": [{"role": "user", "content": [caller_part]}]});

            sanitize_completion_request(&mut body);

            assert_eq!(body["messages"][0]["content"][0], part);
        }
    }

    #[test]
    fn completion_policy_covers_media_shorthand_and_uuid_type_override() {
        for media_field in [
            "image_url",
            "image_pil",
            "image_embeds",
            "audio_url",
            "input_audio",
            "audio_embeds",
            "video_url",
            "video_embeds",
        ] {
            for part_type in [None, Some("text"), Some("unrecognized")] {
                let mut part = json!({"uuid": "caller-cache-entry"});
                part[media_field] = Value::Null;
                if let Some(part_type) = part_type {
                    part["type"] = json!(part_type);
                }
                let mut expected = part.clone();
                expected.as_object_mut().unwrap().remove("uuid");
                let mut body = json!({"messages": [{"content": [part]}]});

                sanitize_completion_request(&mut body);

                assert_eq!(body["messages"][0]["content"][0], expected);
            }
        }
    }

    #[test]
    fn completion_policy_does_not_recursively_strip_application_uuids() {
        let mut body = json!({
            "uuid": "request-metadata",
            "messages": [{"content": [
                {"type": "image_url", "uuid": "engine-cache-entry", "image_url": {
                    "url": "data:image/png;base64,AA==", "uuid": "nested-metadata"
                }},
                {"type": "tool_reference", "name": "lookup", "uuid": "tool-metadata"},
                {"type": "application_data", "uuid": "ordinary-data", "arguments": {
                    "image_url": "application-value", "uuid": "argument-data"
                }}
            ]}]
        });
        let mut expected = body.clone();
        expected["messages"][0]["content"][0]
            .as_object_mut()
            .unwrap()
            .remove("uuid");

        sanitize_completion_request(&mut body);

        assert_eq!(body, expected);
    }

    #[test]
    fn completion_policy_leaves_unrelated_or_malformed_shapes_to_normal_validation() {
        for mut body in [
            Value::Null,
            json!([]),
            json!({"messages": null}),
            json!({"messages": [null, "text", {"content": "uuid"}, {"content": [null, "text"]}]}),
            json!({"input": [{"type": "function_call", "arguments": {"uuid": "record-id"}}]}),
        ] {
            let expected = body.clone();
            sanitize_completion_request(&mut body);
            assert_eq!(body, expected);
        }
    }

    fn pins(endpoint: &MapleEndpoint) -> Vec<&'static ReleasePin> {
        endpoint
            .current_release
            .into_iter()
            .chain(endpoint.staged_releases.iter())
            .collect()
    }

    fn policy_for(endpoint: &MapleEndpoint) -> MaplePolicy {
        MaplePolicy::new(pins(endpoint)).expect("compiled pins must form a valid policy")
    }

    fn approves(policy: &MaplePolicy, pin: &ReleasePin) -> bool {
        match pin {
            ReleasePin::LegacyV2 {
                repo,
                tag,
                digest,
                snp_launch,
            } => policy
                .check_identity(
                    repo,
                    tag,
                    digest,
                    &snp_launch.parse().expect("test launch measurement"),
                )
                .is_ok(),
            ReleasePin::EmbeddedConfigV3 {
                name,
                config_digest,
                runtime_repo,
                runtime_tag,
                runtime_digest,
                snp_launch,
                ..
            } => policy
                .check_embedded_v3_identity(
                    ReferenceSource::Embedded,
                    Some(name),
                    config_digest,
                    Some(runtime_repo),
                    Some(runtime_tag),
                    runtime_digest,
                    runtime_repo,
                    runtime_tag,
                    runtime_digest,
                    &snp_launch.parse().expect("test launch measurement"),
                )
                .is_ok(),
        }
    }

    #[test]
    fn dedicated_policies_are_complete_and_explicit_for_each_guest() {
        let mut hosts = std::collections::HashSet::new();
        for instance in MapleInstanceId::ALL {
            let endpoint = endpoint(instance);
            assert_eq!(endpoint.instance, instance);
            assert!(hosts.insert(endpoint.host));
            if matches!(
                instance,
                MapleInstanceId::I02 | MapleInstanceId::I03 | MapleInstanceId::I04
            ) {
                assert_eq!(endpoint.dp_ranks, Some(4), "{}", endpoint.host);
            } else {
                assert_eq!(endpoint.dp_ranks, None, "{}", endpoint.host);
            }
            assert!(endpoint.current_release.is_some(), "{}", endpoint.host);
            let policy = endpoint
                .direct_policy()
                .expect("compiled current/staged pins must form a valid policy")
                .expect("pinned guest is configured");
            let serialized = format!("{policy:?}");
            for pin in pins(endpoint) {
                match pin {
                    ReleasePin::LegacyV2 {
                        repo,
                        tag,
                        digest,
                        snp_launch,
                    } => {
                        assert!(serialized.contains(repo));
                        assert!(serialized.contains(tag));
                        assert!(serialized.contains(digest));
                        assert!(serialized.contains(snp_launch));
                        assert!(policy.repos().contains(repo));
                    }
                    ReleasePin::EmbeddedConfigV3 {
                        name,
                        canonical_config,
                        config_digest,
                        runtime_repo,
                        runtime_tag,
                        runtime_digest,
                        snp_launch,
                    } => {
                        assert!(serialized.contains(name));
                        assert!(serialized.contains(config_digest));
                        assert!(serialized.contains(runtime_repo));
                        assert!(serialized.contains(runtime_tag));
                        assert!(serialized.contains(runtime_digest));
                        assert!(serialized.contains(snp_launch));
                        assert!(serialized.contains(&format!("[{} bytes]", canonical_config.len())));
                        // Raw config bytes are never dumped into Debug logs.
                        assert!(!serialized.contains("docker-compose"));
                        assert!(policy.repos().is_empty());
                        assert_eq!(
                            policy.trust_modes().len(),
                            1 + endpoint.staged_releases.len()
                        );
                    }
                }
                assert!(approves(&policy, pin));
            }
            let url = reqwest::Url::parse(endpoint.base_url).unwrap();
            assert_eq!(url.scheme(), "https");
            assert_eq!(url.host_str(), Some(endpoint.host));
            assert!(url.port().is_none());
            assert_eq!(url.path(), "/");
        }
        assert_eq!(endpoint(MapleInstanceId::I01).host, "i01.tfinf.maple.ai");
        assert_eq!(endpoint(MapleInstanceId::I02).host, "i02.tfinf.maple.ai");
        assert_eq!(endpoint(MapleInstanceId::I03).host, "i03.tfinf.maple.ai");
        assert_eq!(endpoint(MapleInstanceId::I04).host, "i04.tfinf.maple.ai");
        assert_eq!(
            endpoint(MapleInstanceId::I03).base_url,
            "https://i03.tfinf.maple.ai"
        );
        assert_eq!(
            endpoint(MapleInstanceId::I04).base_url,
            "https://i04.tfinf.maple.ai"
        );
    }

    #[test]
    fn guest_without_an_approved_release_has_no_network_policy() {
        let unpinned = unpinned_endpoint_for_test();
        assert!(unpinned.current_release.is_none());
        assert!(unpinned.staged_releases.is_empty());
        assert!(pins(unpinned).is_empty());
        // Unconfigured is a valid state, distinct from a malformed policy.
        assert!(matches!(unpinned.direct_policy(), Ok(None)));
        // An empty set is never a policy that approves everything.
        let empty = empty_policy_for_test();
        assert!(empty.repos().is_empty());
        assert!(empty.trust_modes().is_empty());
        for instance in MapleInstanceId::ALL {
            for pin in pins(endpoint(instance)) {
                assert!(!approves(&empty, pin));
            }
        }
        // All compiled production guests have active policies.
        for instance in MapleInstanceId::ALL {
            assert!(endpoint(instance).direct_policy().unwrap().is_some());
        }

        // Only the empty set is unconfigured: a staged release alone is a policy.
        // Synthetic release identity is local to this test; no endpoint uses it.
        const I03_TEST_STAGE: ReleasePin = ReleasePin::LegacyV2 {
            repo: "MaplePrivacyLabs/test-i03-only-stage",
            tag: "test-i03-only-stage",
            digest: "125582e8bae4fb92151672292d0450e7c408051e5544d7bede54e958935a9959",
            snp_launch: "609994ed5c7bd6afaa95fc08eef6d8627c4830347dfa914c0612f9775c84b3795d3fc3cf952361d5ac784bb1d12be305",
        };
        const STAGED_ONLY_I03_ENDPOINT: MapleEndpoint = MapleEndpoint {
            instance: MapleInstanceId::I03,
            host: "i03.tfinf.maple.ai",
            base_url: "https://i03.tfinf.maple.ai",
            dp_ranks: Some(4),
            current_release: None,
            staged_releases: &[I03_TEST_STAGE],
        };
        let staged = STAGED_ONLY_I03_ENDPOINT
            .direct_policy()
            .unwrap()
            .expect("a staged release alone is a policy");
        assert_eq!(staged.approved.len(), 1);
        assert!(approves(&staged, &I03_TEST_STAGE));
        assert!(!approves(&staged, &I02_CURRENT_RELEASE));
    }

    #[test]
    fn all_four_guests_approve_only_their_own_embedded_v3_releases_and_retired_releases_are_rejected(
    ) {
        let i01_policy = policy_for(endpoint(MapleInstanceId::I01));
        assert_eq!(i01_policy.approved.len(), 1);
        assert!(approves(&i01_policy, &I01_CURRENT_RELEASE));
        assert!(!approves(&i01_policy, &I02_CURRENT_RELEASE));
        assert!(!approves(&i01_policy, &I03_CURRENT_RELEASE));
        assert!(!approves(&i01_policy, &I04_CURRENT_RELEASE));
        assert!(!approves(&i01_policy, &I04_STAGED_V0_1_1_RELEASE));

        // i02 (titanium-7) and i03 (titanium-5) are cross-host HA replicas
        // running the identical signed inference-deepseek@v0.3.0 artifact.
        let i02_policy = policy_for(endpoint(MapleInstanceId::I02));
        assert_eq!(i02_policy.approved.len(), 1);
        assert!(approves(&i02_policy, &I02_CURRENT_RELEASE));
        assert!(approves(&i02_policy, &I03_CURRENT_RELEASE));
        assert!(!approves(&i02_policy, &I01_CURRENT_RELEASE));
        assert!(!approves(&i02_policy, &I04_CURRENT_RELEASE));
        assert!(!approves(&i02_policy, &I04_STAGED_V0_1_1_RELEASE));

        let i03_policy = policy_for(endpoint(MapleInstanceId::I03));
        assert_eq!(i03_policy.approved.len(), 1);
        assert!(approves(&i03_policy, &I03_CURRENT_RELEASE));
        assert!(approves(&i03_policy, &I02_CURRENT_RELEASE));
        assert!(!approves(&i03_policy, &I04_CURRENT_RELEASE));
        assert!(!approves(&i03_policy, &I04_STAGED_V0_1_1_RELEASE));
        assert!(!approves(&i03_policy, &I01_CURRENT_RELEASE));

        let i04_policy = policy_for(endpoint(MapleInstanceId::I04));
        assert_eq!(i04_policy.approved.len(), 2);
        assert!(approves(&i04_policy, &I04_CURRENT_RELEASE));
        assert!(approves(&i04_policy, &I04_STAGED_V0_1_1_RELEASE));
        assert!(!approves(&i04_policy, &I03_CURRENT_RELEASE));
        assert!(!approves(&i04_policy, &I01_CURRENT_RELEASE));
        assert!(!approves(&i04_policy, &I02_CURRENT_RELEASE));

        const RETIRED_ERGO_RELEASE: ReleasePin = ReleasePin::LegacyV2 {
            repo: "MaplePrivacyLabs/inference-ergo",
            tag: "v0.2.0",
            digest: "8bd7f560a241347cb29753994b7ba54e01e14e5c01c1bb9b54d169bc96171d38",
            snp_launch: "df4d9565e1d155676493b5ac355ed3348c02d7da4584bb8fdc84a8e0cba891db306903df6e5b083c070ee366c599daa2",
        };
        const RETIRED_1017_UNCENSORED_RELEASE: ReleasePin = ReleasePin::LegacyV2 {
            repo: "MaplePrivacyLabs/inference-deepseek-uncensored",
            tag: "v0.1.0+b300",
            digest: "6a8e906bc31caaccf5b6bbe84dec99c7213ec1d77aa360df464d531744590ac2",
            snp_launch: "9e01436661dff4702b622a51a7bbcb83ce0a61d0c2bdc2de5a2492fc1dec70bb1997df829147a154e11fdfc6dbe044fe",
        };
        const RETIRED_LEGACY_INKLING_RELEASE: ReleasePin = ReleasePin::LegacyV2 {
            repo: "MaplePrivacyLabs/inference-inkling-2-small-uncensored",
            tag: "v0.9.0",
            digest: "125582e8bae4fb92151672292d0450e7c408051e5544d7bede54e958935a9959",
            snp_launch: "609994ed5c7bd6afaa95fc08eef6d8627c4830347dfa914c0612f9775c84b3795d3fc3cf952361d5ac784bb1d12be305",
        };
        for instance in MapleInstanceId::ALL {
            let policy = policy_for(endpoint(instance));
            assert!(!policy.approved.is_empty(), "{instance:?}");
            assert!(!approves(&policy, &RETIRED_ERGO_RELEASE), "{instance:?}");
            assert!(
                !approves(&policy, &RETIRED_1017_UNCENSORED_RELEASE),
                "{instance:?}"
            );
            assert!(
                !approves(&policy, &RETIRED_LEGACY_INKLING_RELEASE),
                "{instance:?}"
            );
        }
    }

    #[test]
    fn a_release_is_approved_only_as_a_whole() {
        const LEGACY_TEST_PIN: ReleasePin = ReleasePin::LegacyV2 {
            repo: "MaplePrivacyLabs/inference-inkling-2-small-uncensored",
            tag: "v0.9.0",
            digest: "125582e8bae4fb92151672292d0450e7c408051e5544d7bede54e958935a9959",
            snp_launch: "609994ed5c7bd6afaa95fc08eef6d8627c4830347dfa914c0612f9775c84b3795d3fc3cf952361d5ac784bb1d12be305",
        };
        let policy = MaplePolicy::new([&LEGACY_TEST_PIN]).unwrap();
        let ReleasePin::LegacyV2 {
            repo: pin_repo,
            tag: pin_tag,
            digest: pin_digest,
            snp_launch: pin_launch,
        } = LEGACY_TEST_PIN
        else {
            unreachable!();
        };
        let other_repo = "MaplePrivacyLabs/inference-deepseek-uncensored";
        let other_digest = "6a8e906bc31caaccf5b6bbe84dec99c7213ec1d77aa360df464d531744590ac2";
        let other_launch: Register = "9e01436661dff4702b622a51a7bbcb83ce0a61d0c2bdc2de5a2492fc1dec70bb1997df829147a154e11fdfc6dbe044fe"
            .parse()
            .unwrap();
        let launch: Register = pin_launch.parse().unwrap();

        assert!(policy
            .check_identity(pin_repo, pin_tag, pin_digest, &launch)
            .is_ok());
        // The verifier may report the digest with its algorithm prefix.
        assert!(policy
            .check_identity(pin_repo, pin_tag, &format!("sha256:{pin_digest}"), &launch)
            .is_ok());

        for (repo, tag, digest, launch) in [
            (other_repo, pin_tag, pin_digest, &launch),
            (pin_repo, "v0.1.1", pin_digest, &launch),
            (pin_repo, pin_tag, other_digest, &launch),
            (pin_repo, pin_tag, pin_digest, &other_launch),
            (pin_repo, pin_tag, "", &launch),
            ("", "", "", &launch),
        ] {
            assert_eq!(
                policy.check_identity(repo, tag, digest, launch),
                Err(ReleaseNotApproved)
            );
        }
    }

    #[test]
    fn malformed_pins_are_a_policy_error_and_no_pins_are_no_policy() {
        const BAD_LAUNCH: ReleasePin = ReleasePin::LegacyV2 {
            repo: "MaplePrivacyLabs/inference-inkling-2-small-uncensored",
            tag: "v0.9.0",
            digest: "125582e8bae4fb92151672292d0450e7c408051e5544d7bede54e958935a9959",
            snp_launch: "not-a-measurement",
        };
        const BAD_DIGEST: ReleasePin = ReleasePin::LegacyV2 {
            repo: "MaplePrivacyLabs/inference-inkling-2-small-uncensored",
            tag: "v0.9.0",
            digest: "sha256:4bc5f2119cb55e125c9cc5c57e3fe120df98f8145dc675c8d201ac01882989ec",
            snp_launch: "609994ed5c7bd6afaa95fc08eef6d8627c4830347dfa914c0612f9775c84b3795d3fc3cf952361d5ac784bb1d12be305",
        };
        const NO_REPO: ReleasePin = ReleasePin::LegacyV2 {
            repo: "",
            tag: "v0.9.0",
            digest: "125582e8bae4fb92151672292d0450e7c408051e5544d7bede54e958935a9959",
            snp_launch: "609994ed5c7bd6afaa95fc08eef6d8627c4830347dfa914c0612f9775c84b3795d3fc3cf952361d5ac784bb1d12be305",
        };
        const V3_BYTES: &[u8] = br#"{"cvm-version":"0.15.9+gpu@sha256:f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c"}"#;
        const V3_BAD_CONFIG_DIGEST: ReleasePin = ReleasePin::EmbeddedConfigV3 {
            name: "/MaplePrivacyLabs/inference-deepseek/v0.2.0",
            canonical_config: V3_BYTES,
            // Valid hex, but does NOT match SHA-256(V3_BYTES).
            config_digest: "0000000000000000000000000000000000000000000000000000000000000000",
            runtime_repo: "tinfoilsh/cvmimage",
            runtime_tag: "v0.15.9",
            runtime_digest: "f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c",
            snp_launch: "609994ed5c7bd6afaa95fc08eef6d8627c4830347dfa914c0612f9775c84b3795d3fc3cf952361d5ac784bb1d12be305",
        };
        const V3_BAD_NAME: ReleasePin = ReleasePin::EmbeddedConfigV3 {
            // Missing leading slash / 3-part versioned format required by tinfoil-rs.
            name: "MaplePrivacyLabs/inference-deepseek",
            canonical_config: V3_BYTES,
            config_digest: "0000000000000000000000000000000000000000000000000000000000000000",
            runtime_repo: "tinfoilsh/cvmimage",
            runtime_tag: "v0.15.9",
            runtime_digest: "f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c",
            snp_launch: "609994ed5c7bd6afaa95fc08eef6d8627c4830347dfa914c0612f9775c84b3795d3fc3cf952361d5ac784bb1d12be305",
        };
        for pin in [
            &BAD_LAUNCH,
            &BAD_DIGEST,
            &NO_REPO,
            &V3_BAD_CONFIG_DIGEST,
            &V3_BAD_NAME,
        ] {
            assert_eq!(MaplePolicy::new([pin]), Err(InvalidMaplePolicy));
        }
        assert!(MaplePolicy::new([]).unwrap().repos().is_empty());
    }

    #[test]
    fn embedded_v3_policy_verifies_complete_tuple_and_never_cross_matches_v2() {
        const CONFIG_BYTES: &[u8] = br#"{"cvm-version":"0.15.9+gpu@sha256:f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c"}"#;
        let expected_digest = hex::encode(Sha256::digest(CONFIG_BYTES));
        let digest_static: &'static str = Box::leak(expected_digest.into_boxed_str());
        let launch_str = "609994ed5c7bd6afaa95fc08eef6d8627c4830347dfa914c0612f9775c84b3795d3fc3cf952361d5ac784bb1d12be305";
        let other_launch: Register = "9e01436661dff4702b622a51a7bbcb83ce0a61d0c2bdc2de5a2492fc1dec70bb1997df829147a154e11fdfc6dbe044fe"
            .parse()
            .unwrap();
        let launch: Register = launch_str.parse().unwrap();
        let pin: &'static ReleasePin = Box::leak(Box::new(ReleasePin::EmbeddedConfigV3 {
            name: "/mapleprivacylabs/inference-deepseek/v0.2.0",
            canonical_config: CONFIG_BYTES,
            config_digest: digest_static,
            runtime_repo: "tinfoilsh/cvmimage",
            runtime_tag: "v0.15.9",
            runtime_digest: "f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c",
            snp_launch: launch_str,
        }));
        // Uppercase org names fail tinfoil-verifier's slug rule and must be rejected upfront.
        let uppercase_pin: &'static ReleasePin =
            Box::leak(Box::new(ReleasePin::EmbeddedConfigV3 {
                name: "/MaplePrivacyLabs/inference-deepseek/v0.2.0",
                canonical_config: CONFIG_BYTES,
                config_digest: digest_static,
                runtime_repo: "tinfoilsh/cvmimage",
                runtime_tag: "v0.15.9",
                runtime_digest: "f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c",
                snp_launch: launch_str,
            }));
        assert_eq!(MaplePolicy::new([uppercase_pin]), Err(InvalidMaplePolicy));
        let policy = MaplePolicy::new([pin]).expect("valid embedded V3 policy");
        let modes = policy.trust_modes();
        assert_eq!(modes.len(), 1);
        assert!(matches!(
            &modes[0],
            Trust::EmbeddedConfig { name: Some(n), bytes }
                if n == "/mapleprivacylabs/inference-deepseek/v0.2.0" && bytes == CONFIG_BYTES
        ));
        // Debug output never dumps raw canonical config JSON bytes.
        let rendered = format!("{policy:?}");
        assert!(!rendered.contains("cvm-version"), "{rendered}");
        assert!(rendered.contains(digest_static), "{rendered}");

        assert!(approves(&policy, pin));
        // Prefixed sha256: digests are accepted symmetrically with V2.
        assert!(policy
            .check_embedded_v3_identity(
                ReferenceSource::Embedded,
                Some("/mapleprivacylabs/inference-deepseek/v0.2.0"),
                &format!("sha256:{digest_static}"),
                Some("tinfoilsh/cvmimage"),
                Some("v0.15.9"),
                "sha256:f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c",
                "tinfoilsh/cvmimage",
                "v0.15.9",
                "sha256:f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c",
                &launch,
            )
            .is_ok());

        // Reject any single tampered field or non-Embedded reference source.
        assert_eq!(
            policy.check_embedded_v3_identity(
                ReferenceSource::Endorsement,
                Some("/mapleprivacylabs/inference-deepseek/v0.2.0"),
                digest_static,
                Some("tinfoilsh/cvmimage"),
                Some("v0.15.9"),
                "f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c",
                "tinfoilsh/cvmimage",
                "v0.15.9",
                "f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c",
                &launch,
            ),
            Err(ReleaseNotApproved)
        );
        assert_eq!(
            policy.check_embedded_v3_identity(
                ReferenceSource::Embedded,
                Some("/mapleprivacylabs/inference-deepseek/v0.2.1"),
                digest_static,
                Some("tinfoilsh/cvmimage"),
                Some("v0.15.9"),
                "f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c",
                "tinfoilsh/cvmimage",
                "v0.15.9",
                "f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c",
                &launch,
            ),
            Err(ReleaseNotApproved)
        );
        assert_eq!(
            policy.check_embedded_v3_identity(
                ReferenceSource::Embedded,
                Some("/mapleprivacylabs/inference-deepseek/v0.2.0"),
                "125582e8bae4fb92151672292d0450e7c408051e5544d7bede54e958935a9959",
                Some("tinfoilsh/cvmimage"),
                Some("v0.15.9"),
                "f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c",
                "tinfoilsh/cvmimage",
                "v0.15.9",
                "f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c",
                &launch,
            ),
            Err(ReleaseNotApproved)
        );
        assert_eq!(
            policy.check_embedded_v3_identity(
                ReferenceSource::Embedded,
                Some("/mapleprivacylabs/inference-deepseek/v0.2.0"),
                digest_static,
                Some("tinfoilsh/cvmimage"),
                Some("v0.15.8"),
                "f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c",
                "tinfoilsh/cvmimage",
                "v0.15.8",
                "f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c",
                &launch,
            ),
            Err(ReleaseNotApproved)
        );
        assert_eq!(
            policy.check_embedded_v3_identity(
                ReferenceSource::Embedded,
                Some("/mapleprivacylabs/inference-deepseek/v0.2.0"),
                digest_static,
                Some("tinfoilsh/cvmimage"),
                Some("v0.15.9"),
                "f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c",
                "tinfoilsh/cvmimage",
                "v0.15.9",
                "f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c",
                &other_launch,
            ),
            Err(ReleaseNotApproved)
        );
        // V3 policy rejects V2 documents; V2 policy rejects V3 documents.
        const LEGACY_V2_PIN: ReleasePin = ReleasePin::LegacyV2 {
            repo: "MaplePrivacyLabs/inference-inkling-2-small-uncensored",
            tag: "v0.9.0",
            digest: "125582e8bae4fb92151672292d0450e7c408051e5544d7bede54e958935a9959",
            snp_launch: "609994ed5c7bd6afaa95fc08eef6d8627c4830347dfa914c0612f9775c84b3795d3fc3cf952361d5ac784bb1d12be305",
        };
        assert!(!approves(&policy, &LEGACY_V2_PIN));
        assert!(!approves(&MaplePolicy::new([&LEGACY_V2_PIN]).unwrap(), pin));
    }

    #[test]
    fn dp_rank_affinity_is_sticky_tenant_salted_and_unpinned_for_helpers_and_tp_guests() {
        let dp_hmac_key = derive_dp_rank_hmac_key(&[0x42u8; 32]).unwrap();
        let user_a = Uuid::from_u128(101);
        let user_b = Uuid::from_u128(202);
        let conv_1 = Uuid::from_u128(1001);
        let conv_2 = Uuid::from_u128(1002);

        let body_turn1 = json!({
            "model": "deepseek-v4-1-flash-1214",
            "messages": [
                {"role": "system", "content": "Shared Maple Work system prompt."},
                {"role": "user", "content": "Refactor the billing module."}
            ]
        });
        let body_turn2 = json!({
            "model": "deepseek-v4-1-flash-1214",
            "messages": [
                {"role": "system", "content": "Shared Maple Work system prompt."},
                {"role": "user", "content": "Refactor the billing module."},
                {"role": "assistant", "content": "Inspecting src/billing.rs..."},
                {"role": "user", "content": "Now update the unit tests too."}
            ]
        });

        // TP-only guest (i01) never receives X-data-parallel-rank.
        assert_eq!(
            select_data_parallel_rank(
                MapleInstanceId::I01,
                &dp_hmac_key,
                user_a,
                InferenceSurface::ChatCompletions,
                WorkloadClass::Interactive,
                Some(conv_1),
                &body_turn1,
            ),
            None
        );

        // DEP4 guests (i02/i03/i04) return deterministic 0..4 ranks for interactive turns.
        for dep_instance in [
            MapleInstanceId::I02,
            MapleInstanceId::I03,
            MapleInstanceId::I04,
        ] {
            let r1 = select_data_parallel_rank(
                dep_instance,
                &dp_hmac_key,
                user_a,
                InferenceSurface::Responses,
                WorkloadClass::Interactive,
                Some(conv_1),
                &body_turn1,
            )
            .expect("DEP4 interactive request gets a DP rank");
            assert!(r1 < 4);
            // Same conversation stays pinned to the exact same rank across turns.
            assert_eq!(
                select_data_parallel_rank(
                    dep_instance,
                    &dp_hmac_key,
                    user_a,
                    InferenceSurface::Responses,
                    WorkloadClass::Interactive,
                    Some(conv_1),
                    &body_turn2,
                ),
                Some(r1)
            );

            // Chat Completions without conversation_id: Turn 1 and Turn 2..N
            // of the same conversation produce the exact same prefix hash & rank.
            let chat_t1 = select_data_parallel_rank(
                dep_instance,
                &dp_hmac_key,
                user_a,
                InferenceSurface::ChatCompletions,
                WorkloadClass::Interactive,
                None,
                &body_turn1,
            )
            .expect("chat turn 1 rank");
            let chat_t2 = select_data_parallel_rank(
                dep_instance,
                &dp_hmac_key,
                user_a,
                InferenceSurface::ChatCompletions,
                WorkloadClass::Interactive,
                None,
                &body_turn2,
            )
            .expect("chat turn 2 rank");
            assert_eq!(chat_t1, chat_t2);

            // prompt_cache_key overrides message-prefix hashing when present.
            let keyed_a = json!({"prompt_cache_key": "agent-loop-42", "messages": [{"role": "user", "content": "turn 1"}]});
            let keyed_b = json!({"prompt_cache_key": "agent-loop-42", "messages": [{"role": "user", "content": "different text"}]});
            assert_eq!(
                select_data_parallel_rank(
                    dep_instance,
                    &dp_hmac_key,
                    user_a,
                    InferenceSurface::ChatCompletions,
                    WorkloadClass::Interactive,
                    None,
                    &keyed_a,
                ),
                select_data_parallel_rank(
                    dep_instance,
                    &dp_hmac_key,
                    user_a,
                    InferenceSurface::ChatCompletions,
                    WorkloadClass::Interactive,
                    None,
                    &keyed_b,
                )
            );

            // Background workloads (auto:utility, auto:vision) and internal
            // surfaces (title/summary/compaction/image-describe) stay unpinned.
            assert_eq!(
                select_data_parallel_rank(
                    dep_instance,
                    &dp_hmac_key,
                    user_a,
                    InferenceSurface::ChatCompletions,
                    WorkloadClass::Background,
                    Some(conv_1),
                    &body_turn1,
                ),
                None
            );
            assert_eq!(
                select_data_parallel_rank(
                    dep_instance,
                    &dp_hmac_key,
                    user_a,
                    InferenceSurface::Internal,
                    WorkloadClass::Interactive,
                    Some(conv_1),
                    &body_turn1,
                ),
                None
            );

            // Explicit thinking-off tiny helpers (reasoning_effort="none",
            // max_tokens/max_completion_tokens <= 256) stay unpinned.
            for tiny in [
                json!({"reasoning_effort": "none", "max_tokens": 128, "messages": [{"role": "user", "content": "Title this"}]}),
                json!({"reasoning_effort": "none", "max_completion_tokens": 256, "messages": [{"role": "user", "content": "Summarize"}]}),
            ] {
                assert_eq!(
                    select_data_parallel_rank(
                        dep_instance,
                        &dp_hmac_key,
                        user_a,
                        InferenceSurface::ChatCompletions,
                        WorkloadClass::Interactive,
                        None,
                        &tiny,
                    ),
                    None
                );
            }
            // Larger thinking-off interactive chats stay sticky.
            let large_thinking_off = json!({
                "reasoning_effort": "none",
                "max_tokens": 4096,
                "messages": [{"role": "user", "content": "Write a full module."}]
            });
            assert!(select_data_parallel_rank(
                dep_instance,
                &dp_hmac_key,
                user_a,
                InferenceSurface::ChatCompletions,
                WorkloadClass::Interactive,
                None,
                &large_thinking_off,
            )
            .is_some());

            // Identified sessions (conversation_id or prompt_cache_key) keep sticky
            // rank even when reasoning_effort="none" and max_tokens <= 256.
            let tiny_with_cache_key = json!({
                "prompt_cache_key": "sess-alpha",
                "reasoning_effort": "none",
                "max_tokens": 128,
                "messages": [{"role": "user", "content": "ok"}]
            });
            assert_eq!(
                select_data_parallel_rank(
                    dep_instance,
                    &dp_hmac_key,
                    user_a,
                    InferenceSurface::ChatCompletions,
                    WorkloadClass::Interactive,
                    None,
                    &tiny_with_cache_key,
                ),
                select_data_parallel_rank(
                    dep_instance,
                    &dp_hmac_key,
                    user_a,
                    InferenceSurface::ChatCompletions,
                    WorkloadClass::Interactive,
                    None,
                    &json!({"prompt_cache_key": "sess-alpha", "messages": [{"role": "user", "content": "turn 1"}]}),
                ),
            );
            let tiny_body = json!({
                "reasoning_effort": "none",
                "max_tokens": 128,
                "messages": [{"role": "user", "content": "ok"}]
            });
            assert_eq!(
                select_data_parallel_rank(
                    dep_instance,
                    &dp_hmac_key,
                    user_a,
                    InferenceSurface::Responses,
                    WorkloadClass::Interactive,
                    Some(conv_1),
                    &tiny_body,
                ),
                select_data_parallel_rank(
                    dep_instance,
                    &dp_hmac_key,
                    user_a,
                    InferenceSurface::Responses,
                    WorkloadClass::Interactive,
                    Some(conv_1),
                    &body_turn1,
                ),
            );

            // Multi-turn or large-context unidentified prompts keep sticky rank
            // even when reasoning_effort="none" and max_tokens <= 256.
            let multi_turn_low_cap = json!({
                "reasoning_effort": "none",
                "max_tokens": 256,
                "messages": [
                    {"role": "system", "content": "Be concise."},
                    {"role": "user", "content": "Turn 1"},
                    {"role": "assistant", "content": "Ack"}
                ]
            });
            assert!(select_data_parallel_rank(
                dep_instance,
                &dp_hmac_key,
                user_a,
                InferenceSurface::ChatCompletions,
                WorkloadClass::Interactive,
                None,
                &multi_turn_low_cap,
            )
            .is_some());

            let big_single_turn_low_cap = json!({
                "reasoning_effort": "none",
                "max_tokens": 256,
                "messages": [
                    {"role": "user", "content": "x".repeat(STATELESS_TINY_HELPER_MAX_MESSAGES_BYTES + 64)}
                ]
            });
            assert!(select_data_parallel_rank(
                dep_instance,
                &dp_hmac_key,
                user_a,
                InferenceSurface::ChatCompletions,
                WorkloadClass::Interactive,
                None,
                &big_single_turn_low_cap,
            )
            .is_some());
        }

        // Tenant salting & uniform spread: across 64 conversations, both users
        // hit all 4 ranks and do not collapse onto identical rank sequences.
        let mut user_a_ranks = Vec::new();
        let mut user_b_ranks = Vec::new();
        for i in 0..64u128 {
            let cid = Uuid::from_u128(5000 + i);
            user_a_ranks.push(
                select_data_parallel_rank(
                    MapleInstanceId::I03,
                    &dp_hmac_key,
                    user_a,
                    InferenceSurface::Responses,
                    WorkloadClass::Interactive,
                    Some(cid),
                    &body_turn1,
                )
                .unwrap(),
            );
            user_b_ranks.push(
                select_data_parallel_rank(
                    MapleInstanceId::I03,
                    &dp_hmac_key,
                    user_b,
                    InferenceSurface::Responses,
                    WorkloadClass::Interactive,
                    Some(cid),
                    &body_turn1,
                )
                .unwrap(),
            );
        }
        let unique_a: std::collections::BTreeSet<u8> = user_a_ranks.iter().copied().collect();
        let unique_b: std::collections::BTreeSet<u8> = user_b_ranks.iter().copied().collect();
        assert_eq!(unique_a, std::collections::BTreeSet::from([0, 1, 2, 3]));
        assert_eq!(unique_b, std::collections::BTreeSet::from([0, 1, 2, 3]));
        assert_ne!(user_a_ranks, user_b_ranks, "must be salted by account_uuid");
        let _ = conv_2;
    }

    #[test]
    fn dp_rank_hkdf_key_is_deterministic_domain_separated_and_unpredictable_without_enclave_key() {
        let enclave_key_a = [0x11u8; 32];
        let enclave_key_b = [0x22u8; 32];

        let derived_a1 = derive_dp_rank_hmac_key(&enclave_key_a).unwrap();
        let derived_a2 = derive_dp_rank_hmac_key(&enclave_key_a).unwrap();
        let derived_b = derive_dp_rank_hmac_key(&enclave_key_b).unwrap();

        // Deterministic across replicas sharing the same enclave key.
        assert_eq!(derived_a1, derived_a2);
        // Matches the exact documented HKDF info label.
        assert_eq!(
            derived_a1,
            crate::encrypt::derive_key(&enclave_key_a, b"opensecret/maple-dp-rank-hmac/v1")
                .unwrap()
        );
        // Domain-separated from other child keys derived from the same enclave key.
        assert_ne!(
            derived_a1,
            crate::encrypt::derive_key(&enclave_key_a, b"opensecret/other-domain/v1").unwrap()
        );
        assert_ne!(derived_a1, enclave_key_a);
        assert_ne!(derived_a1, derived_b);

        // Ranks derived under enclave_key_a are identical across calls, and diverge
        // from ranks derived under enclave_key_b (preventing offline rank targeting).
        let account = Uuid::from_u128(42);
        let ranks_a1: Vec<u8> = (0..64)
            .map(|i| {
                let body = json!({"prompt_cache_key": format!("attacker-probe-{i}")});
                select_data_parallel_rank(
                    MapleInstanceId::I03,
                    &derived_a1,
                    account,
                    InferenceSurface::ChatCompletions,
                    WorkloadClass::Interactive,
                    None,
                    &body,
                )
                .unwrap()
            })
            .collect();
        let ranks_a2: Vec<u8> = (0..64)
            .map(|i| {
                let body = json!({"prompt_cache_key": format!("attacker-probe-{i}")});
                select_data_parallel_rank(
                    MapleInstanceId::I03,
                    &derived_a2,
                    account,
                    InferenceSurface::ChatCompletions,
                    WorkloadClass::Interactive,
                    None,
                    &body,
                )
                .unwrap()
            })
            .collect();
        let ranks_b: Vec<u8> = (0..64)
            .map(|i| {
                let body = json!({"prompt_cache_key": format!("attacker-probe-{i}")});
                select_data_parallel_rank(
                    MapleInstanceId::I03,
                    &derived_b,
                    account,
                    InferenceSurface::ChatCompletions,
                    WorkloadClass::Interactive,
                    None,
                    &body,
                )
                .unwrap()
            })
            .collect();
        assert_eq!(ranks_a1, ranks_a2);
        assert_ne!(ranks_a1, ranks_b);
    }

    #[test]
    fn staging_i02_release_does_not_approve_it_for_i01() {
        // Synthetic release identity is local to this test; no endpoint uses it.
        const I02_TEST_STAGE: ReleasePin = ReleasePin::LegacyV2 {
            repo: "MaplePrivacyLabs/test-i02-only-stage",
            tag: "test-i02-only-stage",
            digest: "125582e8bae4fb92151672292d0450e7c408051e5544d7bede54e958935a9959",
            snp_launch: "609994ed5c7bd6afaa95fc08eef6d8627c4830347dfa914c0612f9775c84b3795d3fc3cf952361d5ac784bb1d12be305",
        };
        const STAGED_I02_ENDPOINT: MapleEndpoint = MapleEndpoint {
            instance: MapleInstanceId::I02,
            host: "i02.tfinf.maple.ai",
            base_url: "https://i02.tfinf.maple.ai",
            dp_ranks: Some(4),
            current_release: Some(&I02_CURRENT_RELEASE),
            staged_releases: &[I02_TEST_STAGE],
        };

        let i01 = policy_for(endpoint(MapleInstanceId::I01));
        let current_i02 = policy_for(endpoint(MapleInstanceId::I02));
        let staged_i02 = policy_for(&STAGED_I02_ENDPOINT);
        assert_eq!(i01.approved.len(), 1);
        assert_eq!(current_i02.approved.len(), 1);
        assert_eq!(staged_i02.approved.len(), 2);
        assert_eq!(staged_i02.repos(), ["MaplePrivacyLabs/test-i02-only-stage"]);
        assert!(approves(&staged_i02, &I02_TEST_STAGE));
        assert!(approves(&staged_i02, &I02_CURRENT_RELEASE));
        assert!(!approves(&current_i02, &I02_TEST_STAGE));
        assert!(!approves(&i01, &I02_TEST_STAGE));
    }

    #[test]
    fn stock_1214_i02_approves_only_its_embedded_v3_release() {
        let ep = endpoint(MapleInstanceId::I02);
        assert_eq!(ep.dp_ranks, Some(4));
        let policy = policy_for(ep);
        assert_eq!(policy.approved.len(), 1);
        let ApprovedRelease::EmbeddedConfigV3 {
            name,
            canonical_config,
            config_digest,
            runtime_repo,
            runtime_tag,
            runtime_digest,
            snp_launch,
        } = &policy.approved[0]
        else {
            panic!("i02 uses EmbeddedConfigV3");
        };
        assert_eq!(*name, "/mapleprivacylabs/inference-deepseek/v0.3.0");
        assert_eq!(
            *config_digest,
            "238c671f3ec59191e58d90254b0aaff073fe8a0fe0631ee642eade74718482e2"
        );
        assert_eq!(
            hex::encode(Sha256::digest(canonical_config)),
            *config_digest
        );
        assert_eq!(*runtime_repo, "tinfoilsh/cvmimage");
        assert_eq!(*runtime_tag, "v0.15.9");
        assert_eq!(
            *runtime_digest,
            "f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c"
        );
        assert_eq!(
            snp_launch.to_string(),
            "12d98a61423b818fe31df99ebc4b952a235e087e0c0d8bf3febb7a0aaa9b37b722589f7ac060b9d140236963553680a4"
        );
        assert!(policy.repos().is_empty());
        assert!(!approves(&policy, &I01_CURRENT_RELEASE));
        assert!(approves(&policy, &I03_CURRENT_RELEASE));
        assert!(!approves(&policy, &I04_CURRENT_RELEASE));
        assert!(!approves(&policy, &I04_STAGED_V0_1_1_RELEASE));

        let i03_ep = endpoint(MapleInstanceId::I03);
        assert_eq!(i03_ep.dp_ranks, Some(4));
        assert_eq!(policy_for(i03_ep), policy);
    }

    #[test]
    fn inkling_uncensored_i01_approves_only_its_embedded_v3_release() {
        let ep = endpoint(MapleInstanceId::I01);
        assert_eq!(ep.dp_ranks, None);
        let policy = policy_for(ep);
        assert_eq!(policy.approved.len(), 1);
        let ApprovedRelease::EmbeddedConfigV3 {
            name,
            canonical_config,
            config_digest,
            runtime_repo,
            runtime_tag,
            runtime_digest,
            snp_launch,
        } = &policy.approved[0]
        else {
            panic!("i01 uses EmbeddedConfigV3");
        };
        assert_eq!(
            *name,
            "/mapleprivacylabs/inference-inkling-2-small-uncensored/v0.14.0"
        );
        assert_eq!(
            *config_digest,
            "4d47b86c2632c16204a0ef29f50a0654646dd519fd7974a5a6cb8160fbcc7f3a"
        );
        assert_eq!(
            hex::encode(Sha256::digest(canonical_config)),
            *config_digest
        );
        assert_eq!(*runtime_repo, "tinfoilsh/cvmimage");
        assert_eq!(*runtime_tag, "v0.15.9");
        assert_eq!(
            *runtime_digest,
            "f027ce7ed11fab97a5ca7bb58ed1398f8b02f519f02af03d92dd2f0e45c0943c"
        );
        assert_eq!(
            snp_launch.to_string(),
            "12d98a61423b818fe31df99ebc4b952a235e087e0c0d8bf3febb7a0aaa9b37b722589f7ac060b9d140236963553680a4"
        );
        assert!(policy.repos().is_empty());
        assert_eq!(policy.trust_modes().len(), 1);
        assert!(matches!(
            &policy.trust_modes()[0],
            Trust::EmbeddedConfig { name: Some(n), .. }
                if n == "/mapleprivacylabs/inference-inkling-2-small-uncensored/v0.14.0"
        ));
        assert!(approves(&policy, &I01_CURRENT_RELEASE));
        assert!(!approves(&policy, &I02_CURRENT_RELEASE));
        assert!(!approves(&policy, &I03_CURRENT_RELEASE));
        assert!(!approves(&policy, &I04_CURRENT_RELEASE));
    }

    #[test]
    fn retired_releases_are_not_approved_on_either_guest() {
        for instance in MapleInstanceId::ALL {
            if instance == MapleInstanceId::I04 {
                assert_eq!(endpoint(instance).staged_releases.len(), 1);
            } else {
                assert!(endpoint(instance).staged_releases.is_empty());
            }
            for approved in policy_for(endpoint(instance)).approved {
                let (repo, tag, digest, snp_launch) = match approved {
                    ApprovedRelease::LegacyV2 {
                        repo,
                        tag,
                        digest,
                        snp_launch,
                    } => (repo, tag, digest, snp_launch),
                    ApprovedRelease::EmbeddedConfigV3 {
                        runtime_repo,
                        runtime_tag,
                        config_digest,
                        snp_launch,
                        ..
                    } => (runtime_repo, runtime_tag, config_digest, snp_launch),
                };
                assert_ne!(
                    (repo, tag),
                    ("MaplePrivacyLabs/inference-deepseek", "v0.1.0")
                );
                assert_ne!(repo, "MaplePrivacyLabs/inference-ergo");
                assert_ne!(repo, "MaplePrivacyLabs/inference-deepseek-uncensored");
                for retired_digest in [
                    "7f421e8aefdd63181b71b9d202ac6a3b05b976c6ecb156354a20ff691931f5be",
                    "1d92cd06f7b47179bf81612f6a41fdb0a329253affef1803f0cdeb5175cc80c4",
                    "2d69e8544e5b2706d0e6004bc0ac925dc9abd79cb284f9400c26c9d145e25b00",
                    "04f20127da49f217f38ab77811fbc28569d3d3449a3e9d3df60a6d013619df48",
                    "4bc5f2119cb55e125c9cc5c57e3fe120df98f8145dc675c8d201ac01882989ec",
                    "8bd7f560a241347cb29753994b7ba54e01e14e5c01c1bb9b54d169bc96171d38",
                    "6a8e906bc31caaccf5b6bbe84dec99c7213ec1d77aa360df464d531744590ac2",
                    "125582e8bae4fb92151672292d0450e7c408051e5544d7bede54e958935a9959",
                    "64f6dac80d8f27e5b04876dcd3efb4176de5eb38761ae6230cc030e12d004b02",
                ] {
                    assert_ne!(digest, retired_digest);
                }
                for retired_launch in [
                    "f645aa2a679cf7ed575bb5d9d2fa18104d24ae545950d6c3669b6af1d81328f099f3437f9129c608ac9ff5a97927d365",
                    "b391ea9621062080c01c3686bb70e8889148f6d6c7ca71eec6c149f4132b50f7b47e251f113a9a0861f05e546203aa39",
                    "d4d5fd1166413a3229a83899b99c06fb8cb904badb2ed5b9b8e6cb7414ad110628b6780eddaf10c42cbc996909145541",
                    "abf70017eeafe941c049b3b49c04619a7d34d8827fe1ea8026e00205b638d96319fa4525f7aa468e7c4f09650c9deb13",
                    "3f35fb1e92c599564e85e2b9adae8778bf8a9f553a8c936132301f09d4aa31a4a505b1c8f96cef407c53f4df67d23030",
                    "df4d9565e1d155676493b5ac355ed3348c02d7da4584bb8fdc84a8e0cba891db306903df6e5b083c070ee366c599daa2",
                    "9e01436661dff4702b622a51a7bbcb83ce0a61d0c2bdc2de5a2492fc1dec70bb1997df829147a154e11fdfc6dbe044fe",
                    "609994ed5c7bd6afaa95fc08eef6d8627c4830347dfa914c0612f9775c84b3795d3fc3cf952361d5ac784bb1d12be305",
                ] {
                    assert_ne!(snp_launch.to_string(), retired_launch);
                }
            }
        }
    }
}
