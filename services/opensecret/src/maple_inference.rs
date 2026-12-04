//! Caller-owned identities for Maple's dedicated attested inference endpoint.
//!
//! Changing a node's measured release requires reviewing these pins before the
//! node update. DNS, the API credential, or a server-supplied release reference
//! never authorizes a new measurement. This is ordinary attested HTTPS using
//! Tinfoil's direct V3 path; it does not use shared-router discovery.

use crate::provider_registry::MapleInstanceId;
use tinfoil::{ApprovedRelease, DirectPolicy, Measurement, PinnedRelease, PredicateType};

/// Backend-owned identity, address, and approved release set for one guest.
/// Each guest has an independent verifier/client even when its release pins are
/// identical to a replica's. Neither DNS nor request metadata selects this set.
pub(crate) struct MapleEndpoint {
    pub(crate) instance: MapleInstanceId,
    pub(crate) host: &'static str,
    pub(crate) base_url: &'static str,
    current_release: Option<&'static ReleasePin>,
    staged_releases: &'static [ReleasePin],
}

const I01_ENDPOINT: MapleEndpoint = MapleEndpoint {
    instance: MapleInstanceId::I01,
    host: "i01.tfinf.maple.ai",
    base_url: "https://i01.tfinf.maple.ai",
    current_release: Some(&I01_CURRENT_RELEASE),
    staged_releases: &[],
};
const I02_ENDPOINT: MapleEndpoint = MapleEndpoint {
    instance: MapleInstanceId::I02,
    host: "i02.tfinf.maple.ai",
    base_url: "https://i02.tfinf.maple.ai",
    current_release: Some(&I02_CURRENT_RELEASE),
    staged_releases: &[],
};
// i03 serves Amazon Ergo and nothing else. Only that guest's own release is
// approved here: no other guest's pin applies to it, and its pin approves
// nothing on another guest.
const I03_ENDPOINT: MapleEndpoint = MapleEndpoint {
    instance: MapleInstanceId::I03,
    host: "i03.tfinf.maple.ai",
    base_url: "https://i03.tfinf.maple.ai",
    current_release: Some(&I03_CURRENT_RELEASE),
    staged_releases: &[],
};

/// i03's identity and address with no approved release, as a new guest is
/// before its measured release has been reviewed. No production endpoint is in
/// this state; tests use it to prove such a guest gets no policy, target,
/// transport, readiness or route.
#[cfg(test)]
pub(crate) static UNPINNED_I03_TEST_ENDPOINT: MapleEndpoint = MapleEndpoint {
    instance: MapleInstanceId::I03,
    host: "i03.tfinf.maple.ai",
    base_url: "https://i03.tfinf.maple.ai",
    current_release: None,
    staged_releases: &[],
};

pub(crate) const fn endpoint(instance: MapleInstanceId) -> &'static MapleEndpoint {
    match instance {
        MapleInstanceId::I01 => &I01_ENDPOINT,
        MapleInstanceId::I02 => &I02_ENDPOINT,
        MapleInstanceId::I03 => &I03_ENDPOINT,
    }
}

/// Every compiled guest, in instance order.
pub(crate) fn endpoints() -> [&'static MapleEndpoint; 3] {
    MapleInstanceId::ALL.map(endpoint)
}

/// The compiled guests with i03's approved release withheld.
#[cfg(test)]
pub(crate) fn endpoints_with_unpinned_i03() -> [&'static MapleEndpoint; 3] {
    endpoints().map(|endpoint| match endpoint.instance {
        MapleInstanceId::I03 => &UNPINNED_I03_TEST_ENDPOINT,
        _ => endpoint,
    })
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

struct ReleasePin {
    repo: &'static str,
    tag: &'static str,
    digest: &'static str,
    registers: &'static [&'static str],
}

// Keep each guest's release pins independent, even while both run the same
// artifact. A staged i02 update must never broaden i01's attestation policy.
// These identify the published artifact and full multiplatform measurement,
// not a cached live quote. Remove retired entries after rollout completes.
// Registers are the SEV-SNP measurement, then TDX RTMR1 and RTMR2, the order
// the verifier compares them in.
// i01 serves uncensored DeepSeek; i02 independently serves uncensored Inkling 2 Small.
const I01_CURRENT_RELEASE: ReleasePin = ReleasePin {
    repo: "MaplePrivacyLabs/inference-deepseek-uncensored",
    tag: "v0.1.0+b300",
    digest: "6a8e906bc31caaccf5b6bbe84dec99c7213ec1d77aa360df464d531744590ac2",
    registers: &[
        "9e01436661dff4702b622a51a7bbcb83ce0a61d0c2bdc2de5a2492fc1dec70bb1997df829147a154e11fdfc6dbe044fe",
        "758adac43a82a5f3146342660caefea0a7714414dd9055c4a56d1502273d85bbad86d625096a206c9335c23d05df3f99",
        "898884507ffe6bb1d51aa3bf548d8748043aa8e2018d545424c312e7a39109d75f30760f0d4124ae2cf5c89cf07db8dd",
    ],
};

// The published, measured artifact that serves Ben v4 Inkling 2 Small Uncensored
// (`benthecarman/Inkling-2-Small-uncensored@71d34fec...`) as `inkling-2-small-uncensored`.
// It is the only release i02 may run, and it belongs to no other guest. Former stock
// DeepSeek releases must not become eligible through this route.
const I02_CURRENT_RELEASE: ReleasePin = ReleasePin {
    repo: "MaplePrivacyLabs/inference-inkling-2-small-uncensored",
    tag: "v0.9.0",
    digest: "125582e8bae4fb92151672292d0450e7c408051e5544d7bede54e958935a9959",
    registers: &[
        "609994ed5c7bd6afaa95fc08eef6d8627c4830347dfa914c0612f9775c84b3795d3fc3cf952361d5ac784bb1d12be305",
        "758adac43a82a5f3146342660caefea0a7714414dd9055c4a56d1502273d85bbad86d625096a206c9335c23d05df3f99",
        "759e54494caa2250530992d1f89a859f7e41c3e06e83509e289dbe8864cc0b845cee63428492860a9a1d255b68edd9a5",
    ],
};

// The published, measured artifact that serves Amazon Ergo
// (Amazon-FMR/Ergo-mxfp8 + Amazon-FMR/Ergo-dspark) as `ergo`. It is the only
// release i03 may run, and it belongs to no other guest. The guest's former
// Kimi releases must not become eligible through this route.
const I03_CURRENT_RELEASE: ReleasePin = ReleasePin {
    repo: "MaplePrivacyLabs/inference-ergo",
    tag: "v0.2.0",
    digest: "8bd7f560a241347cb29753994b7ba54e01e14e5c01c1bb9b54d169bc96171d38",
    registers: &[
        "df4d9565e1d155676493b5ac355ed3348c02d7da4584bb8fdc84a8e0cba891db306903df6e5b083c070ee366c599daa2",
        "758adac43a82a5f3146342660caefea0a7714414dd9055c4a56d1502273d85bbad86d625096a206c9335c23d05df3f99",
        "c321d71e211a804d8970820af020aecf4e4287caf5361a57f7bffc4ca283565f78bef468421462a2493ee85f3107791f",
    ],
};

impl MapleEndpoint {
    /// The verifier policy for this guest's approved releases.
    ///
    /// A guest with none is unconfigured: it has no policy, so it gets no
    /// verifier and no network initialization. This is distinct from a
    /// malformed configured policy, which remains a startup error.
    pub(crate) fn direct_policy(&self) -> Result<Option<DirectPolicy>, tinfoil::Error> {
        let approved = approved_releases(self);
        if approved.is_empty() {
            return Ok(None);
        }
        DirectPolicy::new(approved).map(Some)
    }
}

fn approved_releases(endpoint: &MapleEndpoint) -> Vec<ApprovedRelease> {
    endpoint
        .current_release
        .into_iter()
        .chain(endpoint.staged_releases.iter())
        .map(|pin| ApprovedRelease {
            release: PinnedRelease {
                repo: pin.repo.to_owned(),
                tag: pin.tag.to_owned(),
                digest: pin.digest.to_owned(),
            },
            measurement: Measurement {
                type_: PredicateType::SnpTdxMultiPlatformV1,
                registers: pin
                    .registers
                    .iter()
                    .map(|register| (*register).to_owned())
                    .collect(),
            },
        })
        .collect()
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

    #[test]
    fn dedicated_policies_are_complete_and_explicit_for_each_guest() {
        let mut hosts = std::collections::HashSet::new();
        for instance in MapleInstanceId::ALL {
            let endpoint = endpoint(instance);
            assert_eq!(endpoint.instance, instance);
            assert!(hosts.insert(endpoint.host));
            let policy = endpoint
                .direct_policy()
                .expect("compiled current/staged pins must form a valid policy");
            let serialized = format!("{policy:?}");
            for pin in endpoint
                .current_release
                .into_iter()
                .chain(endpoint.staged_releases.iter())
            {
                assert!(serialized.contains(pin.repo));
                assert!(serialized.contains(pin.tag));
                assert!(serialized.contains(pin.digest));
                for register in pin.registers {
                    assert!(serialized.contains(register));
                }
            }
            let url = reqwest::Url::parse(endpoint.base_url).unwrap();
            assert_eq!(url.scheme(), "https");
            assert_eq!(url.host_str(), Some(endpoint.host));
            assert!(url.port().is_none());
            assert_eq!(url.path(), "/");
            // Every production guest has an approved release, so each is configured.
            assert!(endpoint.current_release.is_some(), "{}", endpoint.host);
            assert!(policy.is_some(), "{}", endpoint.host);
        }
        assert_eq!(endpoint(MapleInstanceId::I01).host, "i01.tfinf.maple.ai");
        assert_eq!(endpoint(MapleInstanceId::I02).host, "i02.tfinf.maple.ai");
        assert_eq!(endpoint(MapleInstanceId::I03).host, "i03.tfinf.maple.ai");
        assert_eq!(
            endpoint(MapleInstanceId::I03).base_url,
            "https://i03.tfinf.maple.ai"
        );
    }

    #[test]
    fn guest_without_an_approved_release_has_no_network_policy() {
        // The synthetic guest differs from the real i03 only in its release.
        let unpinned = &UNPINNED_I03_TEST_ENDPOINT;
        let pinned = endpoint(MapleInstanceId::I03);
        assert_eq!(unpinned.instance, pinned.instance);
        assert_eq!(unpinned.host, pinned.host);
        assert_eq!(unpinned.base_url, pinned.base_url);
        assert!(unpinned.current_release.is_none());
        assert!(unpinned.staged_releases.is_empty());
        assert!(approved_releases(unpinned).is_empty());
        // Unconfigured is a valid state, distinct from a malformed policy.
        assert!(matches!(unpinned.direct_policy(), Ok(None)));
        // An empty set is never a policy that approves everything.
        assert!(DirectPolicy::new(Vec::new()).is_err());
        // Pins compiled for this and the other guests do not reach it.
        for instance in MapleInstanceId::ALL {
            assert!(endpoint(instance).direct_policy().unwrap().is_some());
        }
        assert!(matches!(unpinned.direct_policy(), Ok(None)));

        // Only the empty set is unconfigured: a staged release alone is a policy.
        // Synthetic release identity is local to this test; no endpoint uses it.
        const I03_TEST_STAGE: ReleasePin = ReleasePin {
            repo: I03_CURRENT_RELEASE.repo,
            tag: "test-i03-only-stage",
            digest: I03_CURRENT_RELEASE.digest,
            registers: I03_CURRENT_RELEASE.registers,
        };
        const STAGED_ONLY_I03_ENDPOINT: MapleEndpoint = MapleEndpoint {
            instance: MapleInstanceId::I03,
            host: "i03.tfinf.maple.ai",
            base_url: "https://i03.tfinf.maple.ai",
            current_release: None,
            staged_releases: &[I03_TEST_STAGE],
        };
        let staged = approved_releases(&STAGED_ONLY_I03_ENDPOINT);
        assert_eq!(staged.len(), 1);
        assert_eq!(staged[0].release.tag, I03_TEST_STAGE.tag);
        assert!(STAGED_ONLY_I03_ENDPOINT.direct_policy().unwrap().is_some());
    }

    #[test]
    fn ergo_i03_approves_only_its_published_release() {
        let i03 = endpoint(MapleInstanceId::I03);
        assert_eq!(i03.host, "i03.tfinf.maple.ai");
        assert!(i03.staged_releases.is_empty());
        let approved = approved_releases(i03);
        assert_eq!(approved.len(), 1);
        let release = &approved[0];
        assert_eq!(release.release.repo, "MaplePrivacyLabs/inference-ergo");
        assert_eq!(release.release.tag, "v0.2.0");
        assert_eq!(
            release.release.digest,
            "8bd7f560a241347cb29753994b7ba54e01e14e5c01c1bb9b54d169bc96171d38"
        );
        assert_eq!(
            release.measurement.type_,
            PredicateType::SnpTdxMultiPlatformV1
        );
        assert_eq!(release.measurement.registers, [
            "df4d9565e1d155676493b5ac355ed3348c02d7da4584bb8fdc84a8e0cba891db306903df6e5b083c070ee366c599daa2",
            "758adac43a82a5f3146342660caefea0a7714414dd9055c4a56d1502273d85bbad86d625096a206c9335c23d05df3f99",
            "c321d71e211a804d8970820af020aecf4e4287caf5361a57f7bffc4ca283565f78bef468421462a2493ee85f3107791f",
        ]);
        let policy = i03
            .direct_policy()
            .expect("the pin is a well-formed policy")
            .expect("a pinned guest is configured");
        let serialized = format!("{policy:?}");
        assert!(serialized.contains("MaplePrivacyLabs/inference-ergo"));
        assert!(serialized.contains(&release.release.digest));
    }

    /// Copying another guest's pin onto i03, or i03's onto another guest, must
    /// fail: the Ergo checkpoint has its own artifact and its own measurement.
    #[test]
    fn i03_pin_is_not_another_guests_pin() {
        let i03 = &approved_releases(endpoint(MapleInstanceId::I03))[0];
        for other in [MapleInstanceId::I01, MapleInstanceId::I02] {
            let approved = approved_releases(endpoint(other));
            assert!(!approved.is_empty(), "{other:?}");
            for release in approved {
                assert_ne!(release.release.repo, i03.release.repo, "{other:?}");
                assert_ne!(release.release.digest, i03.release.digest, "{other:?}");
                assert_ne!(
                    release.measurement.registers[0], i03.measurement.registers[0],
                    "{other:?}"
                );
                assert_ne!(
                    release.measurement.registers, i03.measurement.registers,
                    "{other:?}"
                );
            }
        }
    }

    #[test]
    fn staging_i02_release_does_not_approve_it_for_i01() {
        // Synthetic release identity is local to this test; no endpoint uses it.
        const I02_TEST_STAGE: ReleasePin = ReleasePin {
            repo: I02_CURRENT_RELEASE.repo,
            tag: "test-i02-only-stage",
            digest: I02_CURRENT_RELEASE.digest,
            registers: I02_CURRENT_RELEASE.registers,
        };
        const STAGED_I02_ENDPOINT: MapleEndpoint = MapleEndpoint {
            instance: MapleInstanceId::I02,
            host: "i02.tfinf.maple.ai",
            base_url: "https://i02.tfinf.maple.ai",
            current_release: Some(&I02_CURRENT_RELEASE),
            staged_releases: &[I02_TEST_STAGE],
        };

        let i01_approved = approved_releases(endpoint(MapleInstanceId::I01));
        let current_i02_approved = approved_releases(endpoint(MapleInstanceId::I02));
        let staged_i02_approved = approved_releases(&STAGED_I02_ENDPOINT);
        assert_eq!(i01_approved.len(), 1);
        assert_eq!(current_i02_approved.len(), 1);
        assert_eq!(staged_i02_approved.len(), 2);
        assert_eq!(staged_i02_approved[1].release.tag, I02_TEST_STAGE.tag);
        assert!(i01_approved
            .iter()
            .all(|approved| approved.release.tag != I02_TEST_STAGE.tag));
        DirectPolicy::new(i01_approved).expect("i01 current policy remains valid");
        DirectPolicy::new(staged_i02_approved).expect("i02 staged policy remains valid");
    }

    #[test]
    fn inkling_uncensored_i02_approves_only_its_new_release() {
        let approved = approved_releases(endpoint(MapleInstanceId::I02));
        assert_eq!(approved.len(), 1);
        let release = &approved[0];
        assert_eq!(
            release.release.repo,
            "MaplePrivacyLabs/inference-inkling-2-small-uncensored"
        );
        assert_eq!(release.release.tag, "v0.9.0");
        assert_eq!(
            release.release.digest,
            "125582e8bae4fb92151672292d0450e7c408051e5544d7bede54e958935a9959"
        );
        assert_eq!(
            release.measurement.type_,
            PredicateType::SnpTdxMultiPlatformV1
        );
        assert_eq!(release.measurement.registers, [
            "609994ed5c7bd6afaa95fc08eef6d8627c4830347dfa914c0612f9775c84b3795d3fc3cf952361d5ac784bb1d12be305",
            "758adac43a82a5f3146342660caefea0a7714414dd9055c4a56d1502273d85bbad86d625096a206c9335c23d05df3f99",
            "759e54494caa2250530992d1f89a859f7e41c3e06e83509e289dbe8864cc0b845cee63428492860a9a1d255b68edd9a5",
        ]);
        assert!(approved.iter().all(|release| {
            release.release.repo != I01_CURRENT_RELEASE.repo
                && release.release.digest != I01_CURRENT_RELEASE.digest
                && release.measurement.registers[0] != I01_CURRENT_RELEASE.registers[0]
        }));
        for instance in [MapleInstanceId::I02, MapleInstanceId::I01] {
            assert!(endpoint(instance).direct_policy().unwrap().is_some());
        }
    }

    #[test]
    fn uncensored_i01_approves_only_its_new_release() {
        let prepared = approved_releases(endpoint(MapleInstanceId::I01));
        assert_eq!(prepared.len(), 1);
        assert_eq!(
            prepared[0].release.repo,
            "MaplePrivacyLabs/inference-deepseek-uncensored"
        );
        assert_eq!(prepared[0].release.tag, "v0.1.0+b300");
        assert_eq!(
            prepared[0].release.digest,
            "6a8e906bc31caaccf5b6bbe84dec99c7213ec1d77aa360df464d531744590ac2"
        );
        assert_eq!(
            prepared[0].measurement.type_,
            PredicateType::SnpTdxMultiPlatformV1
        );
        assert_eq!(prepared[0].measurement.registers, [
            "9e01436661dff4702b622a51a7bbcb83ce0a61d0c2bdc2de5a2492fc1dec70bb1997df829147a154e11fdfc6dbe044fe",
            "758adac43a82a5f3146342660caefea0a7714414dd9055c4a56d1502273d85bbad86d625096a206c9335c23d05df3f99",
            "898884507ffe6bb1d51aa3bf548d8748043aa8e2018d545424c312e7a39109d75f30760f0d4124ae2cf5c89cf07db8dd",
        ]);
        assert_ne!(prepared[0].release.repo, I02_CURRENT_RELEASE.repo);
        assert_ne!(prepared[0].release.digest, I02_CURRENT_RELEASE.digest);
        assert_ne!(
            prepared[0].measurement.registers[0],
            I02_CURRENT_RELEASE.registers[0]
        );
    }

    #[test]
    fn retired_guest_roles_are_not_approved_on_either_endpoint() {
        for instance in MapleInstanceId::ALL {
            assert!(endpoint(instance).staged_releases.is_empty());
            for approved in approved_releases(endpoint(instance)) {
                for (retired_digest, retired_snp) in [
                    (
                        "7f421e8aefdd63181b71b9d202ac6a3b05b976c6ecb156354a20ff691931f5be",
                        "f645aa2a679cf7ed575bb5d9d2fa18104d24ae545950d6c3669b6af1d81328f099f3437f9129c608ac9ff5a97927d365",
                    ),
                    (
                        "1d92cd06f7b47179bf81612f6a41fdb0a329253affef1803f0cdeb5175cc80c4",
                        "b391ea9621062080c01c3686bb70e8889148f6d6c7ca71eec6c149f4132b50f7b47e251f113a9a0861f05e546203aa39",
                    ),
                    (
                        "4bc5f2119cb55e125c9cc5c57e3fe120df98f8145dc675c8d201ac01882989ec",
                        "3f35fb1e92c599564e85e2b9adae8778bf8a9f553a8c936132301f09d4aa31a4a505b1c8f96cef407c53f4df67d23030",
                    ),
                    (
                        "04f20127da49f217f38ab77811fbc28569d3d3449a3e9d3df60a6d013619df48",
                        "abf70017eeafe941c049b3b49c04619a7d34d8827fe1ea8026e00205b638d96319fa4525f7aa468e7c4f09650c9deb13",
                    ),
                ] {
                    assert_ne!(approved.release.digest, retired_digest);
                    assert_ne!(approved.measurement.registers[0], retired_snp);
                }
            }
        }
    }

    #[test]
    fn retired_release_is_not_approved_on_either_guest() {
        for instance in MapleInstanceId::ALL {
            for approved in approved_releases(endpoint(instance)) {
                assert_ne!(
                    (
                        approved.release.repo.as_str(),
                        approved.release.tag.as_str()
                    ),
                    ("MaplePrivacyLabs/inference-deepseek", "v0.1.0")
                );
                assert_ne!(
                    approved.release.digest,
                    "2d69e8544e5b2706d0e6004bc0ac925dc9abd79cb284f9400c26c9d145e25b00"
                );
                for retired_register in [
                    "d4d5fd1166413a3229a83899b99c06fb8cb904badb2ed5b9b8e6cb7414ad110628b6780eddaf10c42cbc996909145541",
                    "24e53d3e8a77e9aa9182b61bbddc5138050c5dc00628231c51cfe6798431f64d59af20494708190c7aca85b166675550",
                ] {
                    assert!(!approved.measurement.registers.iter().any(|register| register == retired_register));
                }
            }
        }
    }
}
