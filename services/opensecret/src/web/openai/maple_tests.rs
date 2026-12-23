//! Offline tests for Maple routing, cache boundaries, and usage identity.
use super::*;
use crate::provider_registry::{
    MapleInstanceId, DUAL_INSTANCE_TEST_INSTANCES, DUAL_INSTANCE_TEST_REGISTRY,
};

#[test]
fn uncensored_completion_access_uses_the_existing_pro_plan_gate() {
    let model = crate::model_config::DEEPSEEK_V4_1_FLASH_UNCENSORED_MODEL_ID;
    assert!(matches!(
        ensure_completion_model_access(model, ModelPlan::Free),
        Err(ApiError::ModelNotAvailableOnPlan)
    ));
    assert!(ensure_completion_model_access(model, ModelPlan::Paid).is_ok());

    let fast = crate::model_config::DEEPSEEK_V4_1_FLASH_1214_FAST_MODEL_ID;
    assert!(matches!(
        ensure_completion_model_access(fast, ModelPlan::Free),
        Err(ApiError::ModelNotAvailableOnPlan)
    ));
    assert!(ensure_completion_model_access(fast, ModelPlan::Paid).is_ok());
}

#[tokio::test]
async fn deepseek_1214_fast_flag_denies_or_allows_only_its_exact_model() {
    let model = crate::model_config::DEEPSEEK_V4_1_FLASH_1214_FAST_MODEL_ID;
    assert!(matches!(
        ensure_model_feature_access_with(model, std::future::ready(false)).await,
        Err(ApiError::ModelNotAvailable)
    ));
    assert!(
        ensure_model_feature_access_with(model, std::future::ready(true))
            .await
            .is_ok()
    );
    for ordinary_model in [
        crate::model_config::DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
        crate::model_config::DEEPSEEK_V4_1_FLASH_1214_UNCENSORED_MODEL_ID,
        crate::model_config::GLM_5_3_MODEL_ID,
        crate::model_config::KIMI_K3_1_PRO_MODEL_ID,
        crate::model_config::AUTO_QUICK_MODEL_ID,
        crate::model_config::AUTO_POWERFUL_MODEL_ID,
    ] {
        assert!(ensure_model_feature_access_with(ordinary_model, async {
            panic!("unrelated completion must never poll the feature-flag request");
        })
        .await
        .is_ok());
    }
}

#[tokio::test]
async fn deepseek_1214_fast_flag_uses_account_identity_and_fails_closed_on_errors() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let app = Router::new().route(
        "/v1/users/:user_uuid/flags",
        get(
            move |axum::extract::Path(user_uuid): axum::extract::Path<Uuid>,
                  axum::extract::Query(query): axum::extract::Query<
                std::collections::HashMap<String, String>,
            >| {
                let observed = Arc::clone(&observed);
                async move {
                    let key = crate::os_flags::DEEPSEEK_1214_FAST_FEATURE_FLAG_KEY;
                    assert_eq!(query.get("keys").map(String::as_str), Some(key));
                    observed.fetch_add(1, Ordering::SeqCst);
                    if user_uuid == Uuid::from_u128(3) {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                    let flags = match user_uuid.as_u128() {
                        1 => json!({(key): false}),
                        2 => json!({}),
                        _ => json!({(key): true}),
                    };
                    axum::Json(json!({"user_uuid": user_uuid, "flags": flags})).into_response()
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let flags = crate::os_flags::OsFlagsClient::new(url, None).unwrap();
    let model = crate::model_config::DEEPSEEK_V4_1_FLASH_1214_FAST_MODEL_ID;
    for account in 1..=4 {
        let checked = async {
            flags
                .is_enabled(
                    Uuid::from_u128(account),
                    crate::os_flags::DEEPSEEK_1214_FAST_FEATURE_FLAG_KEY,
                )
                .await
                .unwrap_or(false)
        };
        let result = ensure_model_feature_access_with(model, checked).await;
        if account == 4 {
            assert!(result.is_ok());
        } else {
            assert!(matches!(result, Err(ApiError::ModelNotAvailable)));
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    assert!(ensure_model_feature_access_with(
        crate::model_config::DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
        async {
            flags
                .is_enabled(
                    Uuid::from_u128(5),
                    crate::os_flags::DEEPSEEK_1214_FAST_FEATURE_FLAG_KEY,
                )
                .await
                .unwrap_or(false)
        },
    )
    .await
    .is_ok());
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    server.abort();
}

#[test]
fn nested_and_pinned_completion_contexts_preserve_plan_without_provider_flag() {
    let cache = CompletionCachePolicy(derive_provider_cache_namespaces(
        &CacheNamespaceRoot::from_bytes([0x42; 32]),
        Uuid::from_u128(17),
    ));
    let caller = InferenceRoutingContext::new(ModelPlan::Paid);
    let child = caller.with_model_plan(ModelPlan::Free);
    assert_eq!(child.model_plan(), ModelPlan::Free);
    assert_eq!(caller.model_plan(), ModelPlan::Paid);

    for provider in [
        ProviderId::Maple(MapleInstanceId::I01),
        ProviderId::Maple(MapleInstanceId::I02),
        ProviderId::Maple(MapleInstanceId::I03),
        ProviderId::Maple(MapleInstanceId::I04),
        ProviderId::Tinfoil,
    ] {
        let public_model = "deepseek-v4-1-flash";
        let pinned = PinnedCompletionRequest::new(
            InferenceIntent::new(
                Uuid::from_u128(1),
                public_model,
                public_model,
                ModelPlan::Paid,
                InferenceSurface::Responses,
                WorkloadClass::Interactive,
            ),
            SelectedProviderRoute {
                provider,
                proxy: ProxyConfig {
                    base_url: "https://dedicated.invalid".to_string(),
                    api_key: None,
                    provider_name: provider.as_str().to_string(),
                },
                public_model_id: public_model.to_string(),
                provider_model_id: public_model.to_string(),
                response_model_id: public_model.to_string(),
                bucket: None,
                selection_source: RouteSelectionSource::StaticSplit,
            },
        );
        let context = CompletionExecutionContext::for_pinned(
            BillingContext::new(
                AuthMethod::ApiKey {
                    public_id: Uuid::from_u128(99),
                },
                public_model.to_string(),
                None,
            ),
            &pinned,
            &cache,
        );
        assert_eq!(context.routing.model_plan(), ModelPlan::Paid);
    }
}

#[test]
fn maple_instance_routes_keep_shared_cache_namespace_and_billing_identity() {
    let user = Uuid::from_u128(17);
    let model = crate::model_config::DEEPSEEK_V4_1_FLASH_MODEL_ID;
    let cache = CompletionCachePolicy(derive_provider_cache_namespaces(
        &CacheNamespaceRoot::from_bytes([0x42; 32]),
        user,
    ));
    let intent = InferenceIntent::new(
        user,
        model,
        model,
        ModelPlan::Paid,
        InferenceSurface::ChatCompletions,
        WorkloadClass::Interactive,
    );
    let mut prior_salt = None;
    let mut route_keys = HashSet::new();

    for instance in DUAL_INSTANCE_TEST_INSTANCES {
        let proxies = ProxyRouter::new(
            "http://continuum.invalid".to_owned(),
            None,
            "https://tinfoil.invalid".to_owned(),
        )
        .with_maple_api_key(Some("synthetic-maple-key".to_owned()))
        .with_maple_readiness(crate::provider_client::MapleReadiness::for_test_instances(
            &[instance],
        ));
        let route = ProviderRouter::with_test_registry(&DUAL_INSTANCE_TEST_REGISTRY)
            .select_active_completion_route(&proxies, &intent)
            .unwrap();
        assert_eq!(route.provider, ProviderId::Maple(instance));
        assert_eq!(route.proxy.provider_name, route.provider.as_str());
        assert!(route_keys.insert(route.identity().route_key()));

        let mut body = serde_json::Map::new();
        body.insert("cache_salt".to_owned(), json!("caller-controlled"));
        apply_provider_managed_request_fields(&mut body, route.provider.family_name(), &cache);
        let salt = body.get("cache_salt").cloned().unwrap();
        assert_ne!(salt, json!("caller-controlled"));
        if let Some(prior) = prior_salt.replace(salt.clone()) {
            assert_eq!(
                salt, prior,
                "moving replicas preserves the user's namespace"
            );
        }

        let key_id = Uuid::from_u128(101);
        let event = build_usage_event(
            user,
            CompletionUsage {
                prompt_tokens: 100,
                completion_tokens: 20,
                cached_prompt_tokens: Some(42),
            },
            BigDecimal::from(0),
            route.provider.family_name().to_owned(),
            &BillingContext::new(
                AuthMethod::ApiKey { public_id: key_id },
                route.public_model_id,
                None,
            ),
        );
        assert_eq!(event.provider_name, "maple");
        assert_eq!(event.model_name, model);
        assert_eq!(event.cached_input_tokens, Some(42));
        assert!(event.is_api_request);
        assert_eq!(event.api_key_id, Some(key_id));
    }
    assert_eq!(route_keys.len(), 2);
}

/// Dedicated models on i01/i02/i03/i04 (including retired 1017 selectors aliased
/// onto i02/i04 cross-host HA and i03) and stock Kimi on shared Tinfoil, end to end
/// through the request rewrite a send applies and the usage event billing prices.
#[test]
fn dedicated_maple_and_stock_kimi_routes_rewrite_and_bill_their_own_provider_family() {
    let deepseek_1017 = crate::model_config::DEEPSEEK_V4_1_FLASH_MODEL_ID;
    let deepseek_1017_uncensored = crate::model_config::DEEPSEEK_V4_1_FLASH_UNCENSORED_MODEL_ID;
    let deepseek_1214 = crate::model_config::DEEPSEEK_V4_1_FLASH_1214_MODEL_ID;
    let deepseek_1214_fast = crate::model_config::DEEPSEEK_V4_1_FLASH_1214_FAST_MODEL_ID;
    let deepseek_1214_uncensored =
        crate::model_config::DEEPSEEK_V4_1_FLASH_1214_UNCENSORED_MODEL_ID;
    let inkling_uncensored = crate::model_config::INKLING_2_SMALL_UNCENSORED_MODEL_ID;
    let kimi = crate::model_config::KIMI_K3_1_PRO_MODEL_ID;
    assert_eq!(kimi, "kimi-k3-1-pro");
    let i01 = ProviderId::Maple(MapleInstanceId::I01);
    let i02 = ProviderId::Maple(MapleInstanceId::I02);
    let i03 = ProviderId::Maple(MapleInstanceId::I03);
    let i04 = ProviderId::Maple(MapleInstanceId::I04);
    let proxies = ProxyRouter::new(
        "http://continuum.invalid".to_owned(),
        None,
        "https://tinfoil.invalid".to_owned(),
    )
    .with_maple_api_key(Some("synthetic-maple-key".to_owned()))
    .with_maple_readiness(crate::provider_client::MapleReadiness::for_test_instances(
        &MapleInstanceId::ALL,
    ));

    let paid_aliases = ModelAliasTargets::for_plan(ModelPlan::Paid);
    for (
        requested_model,
        expected_model,
        expected_provider_model,
        user,
        expected_provider,
        top_p,
    ) in [
        (
            deepseek_1017_uncensored,
            deepseek_1214_uncensored,
            deepseek_1214_uncensored,
            Uuid::from_u128(17),
            i03,
            1.0,
        ),
        (
            deepseek_1214_uncensored,
            deepseek_1214_uncensored,
            deepseek_1214_uncensored,
            Uuid::from_u128(17),
            i03,
            1.0,
        ),
        (
            deepseek_1017,
            deepseek_1214,
            deepseek_1214,
            Uuid::from_u128(17),
            i04,
            1.0,
        ),
        (
            inkling_uncensored,
            inkling_uncensored,
            inkling_uncensored,
            Uuid::from_u128(17),
            i01,
            1.0,
        ),
        (
            deepseek_1214,
            deepseek_1214,
            deepseek_1214,
            Uuid::from_u128(17),
            i04,
            1.0,
        ),
        (
            deepseek_1214,
            deepseek_1214,
            deepseek_1214,
            Uuid::from_u128(75),
            i04,
            1.0,
        ),
        (
            deepseek_1214_fast,
            deepseek_1214_fast,
            deepseek_1214,
            Uuid::from_u128(17),
            i02,
            1.0,
        ),
        (
            kimi,
            kimi,
            kimi,
            Uuid::from_u128(17),
            ProviderId::Tinfoil,
            0.95,
        ),
    ] {
        let model = paid_aliases.resolve(requested_model);
        assert_eq!(model, expected_model);
        let cache = CompletionCachePolicy(derive_provider_cache_namespaces(
            &CacheNamespaceRoot::from_bytes([0x42; 32]),
            user,
        ));
        let key_id = Uuid::from_u128(102);
        for (surface, auth) in [
            (
                InferenceSurface::ChatCompletions,
                AuthMethod::ApiKey { public_id: key_id },
            ),
            (InferenceSurface::Responses, AuthMethod::Jwt),
        ] {
            let intent = InferenceIntent::new(
                user,
                requested_model,
                model,
                ModelPlan::Paid,
                surface,
                WorkloadClass::Interactive,
            );
            let route = ProviderRouter::default()
                .select_active_completion_route(&proxies, &intent)
                .unwrap();
            assert_eq!(route.provider, expected_provider);
            assert_eq!(route.proxy.provider_name, expected_provider.as_str());
            assert_eq!(route.public_model_id, model);
            assert_eq!(route.provider_model_id, expected_provider_model);
            assert_eq!(route.response_model_id, model);

            // The same rewrite order a send applies: provider model, backend-owned
            // cache namespace, then the dedicated node's engine-policy sanitizer.
            let mut body = json!({
                "model": model,
                "messages": [{"role": "user", "content": [
                    {"type": "text", "text": "synthetic"},
                    {"type": "image_url", "uuid": "caller-cache-entry", "image_url": {
                        "url": "data:image/png;base64,AA=="
                    }}
                ]}],
                "temperature": 1.0,
                "top_p": top_p,
                "cache_salt": "caller-controlled",
                "user_cache_secret": "caller-controlled",
                "priority": -1000,
                "mm_processor_kwargs": {"max_pixels": 1},
                "media_io_kwargs": {"image": {"mode": "RGB"}},
                "stream": true
            })
            .as_object()
            .unwrap()
            .clone();
            body.insert("model".to_owned(), json!(route.provider_model_id));
            apply_provider_managed_request_fields(&mut body, route.provider.family_name(), &cache);
            ensure_stream_usage(&mut body);
            let mut body = Value::Object(body);
            if route.provider.is_maple() {
                crate::maple_inference::sanitize_completion_request(&mut body);
            }

            assert_eq!(body["model"], expected_provider_model);
            assert_eq!(body["temperature"], 1.0);
            assert_eq!(body["top_p"], top_p);
            assert_eq!(
                body["stream_options"],
                json!({"include_usage": true, "continuous_usage_stats": true})
            );
            assert_eq!(body["messages"][0]["content"][0]["text"], "synthetic");

            let CompletionCachePolicy(namespaces) = &cache;
            if route.provider.is_maple() {
                // Direct vLLM: the backend's own cache salt, and none of the
                // caller's engine policy or media cache identifiers.
                assert_eq!(route.provider.family_name(), "maple");
                assert_eq!(
                    body["cache_salt"],
                    json!(namespaces.maple_user_cache_secret())
                );
                assert!(body.get("user_cache_secret").is_none());
                for field in ["priority", "mm_processor_kwargs", "media_io_kwargs"] {
                    assert!(body.get(field).is_none(), "{field}");
                }
                assert!(body["messages"][0]["content"][1].get("uuid").is_none());
            } else {
                // Shared Tinfoil: its router's cache secret, never the caller's.
                assert_eq!(route.provider.family_name(), "tinfoil");
                assert_eq!(
                    body["user_cache_secret"],
                    json!(namespaces.tinfoil_user_cache_secret())
                );
                assert!(body.get("cache_salt").is_none());
            }

            let event = build_usage_event(
                user,
                CompletionUsage {
                    prompt_tokens: 100,
                    completion_tokens: 20,
                    cached_prompt_tokens: Some(42),
                },
                BigDecimal::from(0),
                route.provider.family_name().to_owned(),
                &BillingContext::new(auth, route.public_model_id.clone(), None),
            );
            assert_eq!(event.provider_name, route.provider.family_name());
            assert_eq!(event.model_name, model);
            assert_eq!(event.input_tokens, 100);
            assert_eq!(event.output_tokens, 20);
            assert_eq!(event.cached_input_tokens, Some(42));
            assert_eq!(event.is_api_request, auth.is_api_key());
            assert_eq!(event.api_key_id, auth.api_key_id());

            // Either provider's name for the model is already the public one.
            let mut response = json!({"model": route.provider_model_id, "choices": []});
            canonicalize_response_model(&mut response, &route.response_model_id);
            assert_eq!(response["model"], model);
        }
    }
}

#[test]
fn direct_maple_cache_salt_is_private_and_provider_fields_are_rebuilt() {
    let user = Uuid::from_u128(1);
    let other_user = Uuid::from_u128(2);
    let root = CacheNamespaceRoot::from_bytes([0x42; 32]);
    let namespaces = derive_provider_cache_namespaces(&root, user);
    let expected = namespaces.maple_user_cache_secret();
    let shared_expected = namespaces.tinfoil_user_cache_secret();
    let continuum_expected = namespaces.continuum_cache_salt();
    let policy = CompletionCachePolicy(namespaces);
    let other_policy = CompletionCachePolicy(derive_provider_cache_namespaces(&root, other_user));
    for untrusted in [
        json!("caller-controlled"),
        json!(null),
        json!({"other_user": "injected"}),
        json!(["injected"]),
        json!(123),
        json!(false),
    ] {
        let mut body = json!({
            "model": "deepseek-v4-1-flash",
            "messages": [{"role": "user", "content": "synthetic cache boundary test"}],
            "user_cache_secret": untrusted,
            "cache_salt": untrusted,
            "temperature": 0.5
        })
        .as_object()
        .unwrap()
        .clone();
        apply_provider_managed_request_fields(
            &mut body,
            ProviderId::Maple(MapleInstanceId::I01).family_name(),
            &policy,
        );
        // Dedicated endpoints expose native vLLM, which uses cache_salt.
        // user_cache_secret belongs to Tinfoil's shared-router contract.
        assert_eq!(body.get("cache_salt"), Some(&json!(expected)));
        assert!(!body.contains_key("user_cache_secret"));
        assert_eq!(body.get("model"), Some(&json!("deepseek-v4-1-flash")));
        assert_eq!(body.get("temperature"), Some(&json!(0.5)));

        let mut other_body = body.clone();
        apply_provider_managed_request_fields(
            &mut other_body,
            ProviderId::Maple(MapleInstanceId::I01).family_name(),
            &other_policy,
        );
        assert_ne!(other_body.get("cache_salt"), body.get("cache_salt"));

        // Provider field normalization is independent of model identity.
        // Rebuilding fields must never retain another provider's salt;
        // this does not authorize fallback between different checkpoints.
        apply_provider_managed_request_fields(&mut body, ProviderId::Tinfoil.as_str(), &policy);
        assert_eq!(body.get("user_cache_secret"), Some(&json!(shared_expected)));
        assert_ne!(body.get("user_cache_secret"), Some(&json!(expected)));
        assert!(!body.contains_key("cache_salt"));

        apply_provider_managed_request_fields(&mut body, ProviderId::Continuum.as_str(), &policy);
        assert!(!body.contains_key("user_cache_secret"));
        assert_eq!(body.get("cache_salt"), Some(&json!(continuum_expected)));
        assert_ne!(body.get("cache_salt"), Some(&json!(expected)));
    }
}

#[test]
fn route_level_chat_admission_output_cap_serialization_and_sse_filter_end_to_end() {
    let cache = CompletionCachePolicy(derive_provider_cache_namespaces(
        &CacheNamespaceRoot::from_bytes([0x33; 32]),
        Uuid::from_u128(99),
    ));
    // Realistic Maple Work / OpenAI SDK streaming payload omitting `max_tokens`
    // and `stream_options`, plus caller `request_id`/`uuid` and Work `chat_template_kwargs`.
    let mut body = json!({
        "model": "deepseek-v4-1-flash-1214",
        "stream": true,
        "request_id": "caller-req-id",
        "session_id": "caller-session-id",
        "include_reasoning": false,
        "chat_template_kwargs": {"enable_thinking": false},
        "prompt_cache_key": "work-task-42",
        "messages": [{
            "role": "user",
            "content": [
                {"type": "text", "text": "Summarize this image", "uuid": "drop-me"},
                {"type": "image_url", "uuid": "drop-media-uuid", "image_url": {"url": "data:image/png;base64,AA=="}}
            ]
        }]
    });

    // 1. Admission validation + identifier sanitization + catalog output check.
    request_policy::validate_and_sanitize_chat_completion_request(&mut body).unwrap();
    request_policy::validate_model_output_token_limits(&body, "deepseek-v4-1-flash-1214").unwrap();
    assert!(body.get("request_id").is_none());
    assert!(body.get("session_id").is_none());
    assert!(body["messages"][0]["content"][0].get("uuid").is_none());
    assert!(body["messages"][0]["content"][1].get("uuid").is_none());

    // 2. Capture caller's original stream_options preference BEFORE internal rewrites.
    let mut obj = body.as_object().unwrap().clone();
    let public_mode = PublicStreamUsageMode::from_request_body(&obj);
    assert_eq!(public_mode, PublicStreamUsageMode::SuppressAll);
    let estimated_prompt = estimate_fallback_prompt_tokens(&obj);
    assert!(estimated_prompt > 256);

    // 3. Apply provider fields, internal continuous usage, effective output cap, and sanitizer.
    apply_provider_managed_request_fields(&mut obj, "maple", &cache);
    ensure_stream_usage(&mut obj);
    request_policy::apply_effective_output_token_cap(
        &mut obj,
        "deepseek-v4-1-flash-1214",
        estimated_prompt,
    );
    let mut upstream_body = Value::Object(obj);
    request_policy::strip_caller_identifiers_across_providers(&mut upstream_body);
    crate::maple_inference::sanitize_completion_request(&mut upstream_body);

    assert_eq!(
        upstream_body["max_tokens"],
        json!(crate::model_config::MAX_COMPLETION_TOKENS_CEILING)
    );
    assert_eq!(
        upstream_body["stream_options"],
        json!({"include_usage": true, "continuous_usage_stats": true})
    );
    assert_eq!(
        upstream_body["chat_template_kwargs"],
        json!({"enable_thinking": false})
    );
    assert!(upstream_body["cache_salt"].as_str().is_some());

    // 4. Verify SSE filtering suppresses intermediate/finish usage and `choices: []`
    //    frame for this caller who omitted `stream_options.include_usage`.
    let mut delta_chunk = json!({
        "choices": [{"index": 0, "delta": {"content": "ok"}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 300, "completion_tokens": 1}
    });
    assert!(filter_public_stream_chunk(&mut delta_chunk, public_mode));
    assert!(delta_chunk.get("usage").is_none());

    let mut usage_only_chunk = json!({
        "choices": [],
        "usage": {"prompt_tokens": 300, "completion_tokens": 1}
    });
    assert!(!filter_public_stream_chunk(
        &mut usage_only_chunk,
        public_mode
    ));
}
