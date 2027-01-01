use std::{collections::BTreeSet, fs, path::Path};
use syn::visit::{self, Visit};

const REQUEST_TIME_SCAN_ROOTS: &[&str] = &["src/main.rs", "src/web"];

/// Logs leave the enclave from every module, not only request handlers.
const LOG_SCAN_ROOTS: &[&str] = &["src"];

// Do not expose per-request identifiers by enabling the production DEBUG
// filter. The existing INFO inference markers have a separate contract.
const DEBUG_IDENTIFIERS: &[&str] = &[
    "request_id",
    "execution_id",
    "attempt_id",
    "response_id",
    "response_uuid",
    "user_id",
    "user_uuid",
    "conversation_id",
    "conversation_uuid",
    "tool_call_id",
    "tool_output_id",
    "trace_id",
    "session_id",
];

const SENSITIVE_LOG_IDENTIFIERS: &[&str] = &[
    "session_key",
    "refresh_token",
    "alphanumeric_code",
    "access_token",
    "id_token",
    "new_password",
    "current_password",
    "plaintext_secret",
    "client_secret",
    "csrf_token",
    "private_key",
    "secret_key",
    "decrypted_data",
    "recovery_code",
    "plaintext_seed",
];

/// Secret-holding types whose `Debug` must be a manual, redacting impl.
const REDACTED_DEBUG_TYPES: &[&str] = &[
    "AppleTokenResponse",
    "AwsCredentials",
    "CanonicalBytes",
    "ChangePasswordRequest",
    "CompletePasswordResetV2Request",
    "ConfirmAccountDeletionRequest",
    "CreateApiKeyResponse",
    "DisableRecoveryRequest",
    "EmailVerification",
    "EnclaveSecret",
    "EnrollRecoveryRequest",
    "GenKeyResult",
    "JwtKeys",
    "LogoutRequest",
    "ManagedHostAuthResponse",
    "ManagedHostGrantResponse",
    "ManagedHostLogoutRequest",
    "ManagedHostRedeemRequest",
    "ManagedHostRefreshRequest",
    "ManagedHostRefreshResponse",
    "NewToken",
    "OAuthState",
    "PasskeyChallengeStore",
    "PasskeyDeleteRequest",
    "PasskeyDeleteResponse",
    "PasskeyMetadata",
    "PasskeyRegisterFinishResponse",
    "PasskeyRegisterStartRequest",
    "PasskeyRenameRequest",
    "PasskeyStepUpFinishResponse",
    "PasskeyStepUpStartRequest",
    "PasswordPasskeyFacts",
    "PasswordResetConfirmPayload",
    "PasswordResetV2OptionsRequest",
    "PasswordResetV2Proof",
    "PendingLoginChallenge",
    "PendingPasskeyChallenge",
    "PendingRegistrationChallenge",
    "PendingStepUpChallenge",
    "PlatformEmailVerification",
    "PrivateKeyBytesResponse",
    "PrivateKeyResponse",
    "ProxyConfig",
    "RecoveryCode",
    "RecoveryCodeResponse",
    "RecoveryResetWrapping",
    "RefreshRequest",
    "RotateRecoveryRequest",
    "SharedSecret",
    "StepUpGrant",
    "StepUpGrantStore",
    "ThirdPartyTokenResponse",
    "VerifiedPasswordSnapshot",
    "X25519MlKem768ClientState",
];

/// Short-lived synchronous view types audited to borrow a password verifier
/// (`&str`) from a `Zeroizing<String>` owner without crossing an `.await`
/// boundary and without deriving `Debug`.
const BORROWED_VERIFIER_TYPES: &[&str] = &["PasswordPasskeyFacts", "RecoveryResetWrapping"];

/// Trace output is disabled in every deployment (the attested entrypoint pins
/// `RUST_LOG`), so trace macros are dead code that invites accidental leaks.
const FORBIDDEN_LOG_MACROS: &[&str] = &["trace", "trace_span"];

/// `serde_json` errors quote the offending value; parse failures must be
/// logged through `JsonErrorSummary` instead.
const SERDE_JSON_PARSE_FUNCTIONS: &[&str] =
    &["from_str", "from_slice", "from_value", "from_reader"];
const ERROR_HANDLER_METHODS: &[&str] = &["map_err", "unwrap_or_else", "inspect_err"];

const SENSITIVE_LOG_MESSAGES: &[&str] = &[
    "session key:",
    "Generated session key",
    "Logout request for refresh token:",
    "Platform logout request for refresh token:",
    "with code {alphanumeric_code}",
];

const LOG_MACROS: &[&str] = &[
    "trace",
    "debug",
    "info",
    "warn",
    "error",
    "event",
    "span",
    "trace_span",
    "debug_span",
    "info_span",
    "warn_span",
    "error_span",
];

const LEGACY_SEED_PATTERNS: &[&str] = &[
    "get_seed_encrypted",
    "seed_encrypted(",
    "generate_private_key(",
    "decrypt_user_seed_to_mnemonic",
    "decrypt_user_seed_to_key",
    "decrypt_and_derive_bip85_mnemonic",
];

const DESTRUCTIVE_RESET_REQUIRED_TABLES: &[&str] = &[
    "user_seed_wrappings",
    "user_embeddings",
    "agent_schedule_runs",
    "agent_schedules",
    "agents",
    "notification_events",
    "push_devices",
    "memory_blocks",
    "user_preferences",
    "user_instructions",
    "conversation_projects",
    "conversation_summaries",
    "conversations",
];

const DESTRUCTIVE_RESET_CASCADE_ENCRYPTED_TABLES: &[(&str, &str)] = &[
    ("assistant_messages", "conversations"),
    ("reasoning_items", "conversations"),
    ("responses", "conversations"),
    ("tool_calls", "conversations"),
    ("tool_outputs", "conversations"),
    ("user_messages", "conversations"),
];

const DESTRUCTIVE_RESET_UPDATED_ENCRYPTED_TABLES: &[&str] = &["users"];

const ENCRYPTED_TABLES_NOT_USER_PRIVATE_STORAGE: &[&str] = &[
    "auth_sessions",
    "remote_enrollment_records",
    "account_deletion_requests",
    "org_project_secrets",
    "password_reset_requests",
    "platform_password_reset_requests",
    "platform_users",
    "user_oauth_connections",
];

/// Complement the disposable router tests with wiring checks. Request-body
/// extraction may still precede admission on some routes. These checks do
/// not assume that every request is rate-limited before deserialization.
#[test]
fn remote_and_relay_recheck_eligibility_before_spending_bandwidth() {
    let remote = include_str!("web/remote/mod.rs");
    let relay = include_str!("web/remote/relay.rs");
    let account = extract_function_body(remote, "fn require_eligible_account");
    assert_patterns_in_order(account, &["allows_project(", "require_verified_user("]);
    for body in [
        extract_function_body(remote, "async fn require_remote_access"),
        extract_function_body(relay, "async fn registered("),
    ] {
        assert_patterns_in_order(body, &["require_eligible_account(", "require_paid_plan("]);
    }
    for router_sig in ["fn host_safe_router(", "fn user_only_router("] {
        let router = extract_function_body(remote, router_sig);
        assert!(router.contains("enforce_user"));
        assert!(router.contains("require_remote_access"));
    }
    for source in [
        include_str!("web/openai.rs"),
        include_str!("web/web_routes.rs"),
    ] {
        assert!(extract_function_body(source, "fn router(").contains("enforce_user"));
    }
}

#[test]
fn hosted_routes_use_explicit_mode_and_platform_policy() {
    let protected = include_str!("web/protected_routes.rs");
    let local = extract_function_body(protected, "fn local_key_routes");
    assert_patterns_in_order(local, &["!= crate::AppMode::Local", "return Router::new()"]);
    for path in [
        "private_key",
        "private_key_bytes",
        "public_key",
        "sign_message",
        "encrypt",
        "decrypt",
    ] {
        let route = format!("\"/protected/{path}\"");
        assert!(local.contains(&route));
        assert_eq!(protected.matches(&route).count(), 1);
    }
    let platform = include_str!("web/platform/access.rs");
    assert!(extract_function_body(platform, "async fn public_access").contains("!public_route("));
    assert_patterns_in_order(
        extract_function_body(platform, "async fn owner_access"),
        &["!owner_route(", "!is_owner_or_local(", "next.run("],
    );
    for (source, layer) in [
        (
            include_str!("web/platform/login_routes.rs"),
            "access::public_access",
        ),
        (include_str!("web/platform/mod.rs"), "access::owner_access"),
    ] {
        assert!(extract_function_body(source, "fn router(").contains(layer));
    }
}

#[test]
fn oauth_verified_email_and_outbound_email_policies_remain_connected() {
    let oauth = include_str!("web/oauth_routes.rs");
    assert!(extract_function_body(oauth, "async fn fetch_google_user")
        .contains("!google_user.email_verified"));
    assert!(
        extract_function_body(oauth, "fn github_user_with_verified_email")
            .contains("email.primary && email.verified")
    );
    assert!(extract_function_body(oauth, "async fn fetch_apple_user")
        .contains("email_verified.unwrap_or(false)"));
    assert!(
        extract_function_body(oauth, "async fn handle_apple_native_signin")
            .contains("verified_apple_email(")
    );
    let email = include_str!("email.rs");
    let settings = extract_function_body(email, "fn get_project_email_settings");
    assert!(settings.contains("validate_email_settings("));
    let write = extract_function_body(
        include_str!("web/platform/project_routes.rs"),
        "async fn update_email_settings",
    );
    assert_patterns_in_order(
        write,
        &["validate_email_settings(", "update_hosted_email_settings("],
    );
}

#[test]
fn request_time_paths_do_not_use_legacy_seed_decrypt_helpers() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut findings = Vec::new();

    for root in REQUEST_TIME_SCAN_ROOTS {
        collect_forbidden_legacy_seed_matches(
            &manifest_dir.join(root),
            LEGACY_SEED_PATTERNS,
            &mut findings,
        );
    }

    assert!(
        findings.is_empty(),
        "request-time legacy seed use found:\n{}",
        findings.join("\n")
    );
}

#[test]
fn logs_do_not_include_secrets_trace_macros_or_raw_json_errors() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut findings = Vec::new();

    for root in LOG_SCAN_ROOTS {
        collect_source_findings_in_path(
            &manifest_dir.join(root),
            manifest_dir,
            collect_sensitive_log_findings,
            &mut findings,
        );
    }

    assert!(
        findings.is_empty(),
        "log macros must not reference secrets, use trace level, or format raw serde_json errors:\n{}",
        findings.join("\n")
    );
}

#[test]
fn secret_holding_types_do_not_derive_debug() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut findings = Vec::new();

    for root in LOG_SCAN_ROOTS {
        collect_source_findings_in_path(
            &manifest_dir.join(root),
            manifest_dir,
            collect_derived_debug_findings,
            &mut findings,
        );
    }

    assert!(
        findings.is_empty(),
        "secret-holding types must implement a redacting `Debug` by hand:\n{}",
        findings.join("\n")
    );
}

#[test]
fn derived_debug_scanner_flags_deny_listed_derives_only() {
    let source = r#"
#[derive(Clone, Debug, Deserialize)]
pub struct ChangePasswordRequest {
    pub current_password: String,
}

mod nested {
    #[derive(std::fmt::Debug)]
    struct JwtKeys;

    #[derive(Debug)]
    enum PendingPasskeyChallenge {
        Login,
    }
}

#[derive(Clone)]
struct RefreshRequest {
    refresh_token: String,
}

impl std::fmt::Debug for RefreshRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RefreshRequest")
            .field("refresh_token", &"[redacted]")
            .finish()
    }
}

#[derive(Debug)]
struct UnlistedType;
"#;

    let findings = collect_derived_debug_findings("example.rs", source);

    assert_eq!(findings.len(), 3, "unexpected findings: {findings:#?}");
    assert!(findings[0].contains("ChangePasswordRequest"));
    assert!(findings[1].contains("JwtKeys"));
    assert!(findings[2].contains("PendingPasskeyChallenge"));
}

#[test]
fn sensitive_log_scanner_detects_multiline_fields_and_formatted_identifiers() {
    let source = r#"
fn example(request: Request, session_key: [u8; 32], alphanumeric_code: String) {
    tracing::warn!(
        refresh_token = %request.refresh_token,
        "logout failed"
    );
    debug!("generated key: {session_key:?}");
    tracing::event!(Level::WARN, alphanumeric_code, "reset failed");
    info!("Generated session key: redacted");
}
"#;

    let findings = collect_sensitive_log_findings("example.rs", source);

    assert_eq!(findings.len(), 4, "unexpected findings: {findings:#?}");
    for expected in ["refresh_token", "session_key", "alphanumeric_code"] {
        assert!(
            findings.iter().any(|finding| finding.contains(expected)),
            "expected a finding for `{expected}`"
        );
    }
    assert!(
        findings
            .iter()
            .any(|finding| finding.contains("Generated session key")),
        "expected the legacy exact message to remain forbidden"
    );
}

#[test]
fn debug_logging_drops_identifiers_but_preserves_counts_and_inference_info() {
    let source = r#"
fn example() {
    debug!(%response_uuid, "started");
    tracing::debug!("executing tool {tool_call_id}");
    tracing::event!(Level::DEBUG, request_id, "sent");
    debug!(removed, "purged expired transport-v2 sessions");
    debug!(tool_messages_missing_tool_call_id = 1, "request shape");
    info!(request_id, "Inference attempt completed");
}
"#;
    let findings = collect_sensitive_log_findings("example.rs", source);
    assert_eq!(findings.len(), 3, "{findings:#?}");
    for name in ["response_uuid", "tool_call_id", "request_id"] {
        assert!(findings.iter().any(|finding| finding.contains(name)));
    }
}

#[test]
fn sensitive_log_scanner_ignores_identifiers_outside_logging_macros() {
    let source = r#"
fn example(refresh_token: String, session_key: [u8; 32], alphanumeric_code: String) {
    let response = json!({
        "refresh_token": refresh_token,
        "session_key": session_key,
        "alphanumeric_code": alphanumeric_code,
    });
    info!(refresh_token_hash = "redacted", "token revoked");
    consume(response);
}
"#;

    assert!(collect_sensitive_log_findings("example.rs", source).is_empty());
}

#[test]
fn log_scanner_rejects_trace_macros() {
    let source = r#"
fn example() {
    trace!("stream chunk");
    tracing::trace_span!("request");
    debug!("stream chunk");
}
"#;

    let findings = collect_sensitive_log_findings("example.rs", source);

    assert_eq!(findings.len(), 2, "unexpected findings: {findings:#?}");
    assert!(findings.iter().all(|finding| finding.contains("trace")));
}

#[test]
fn log_scanner_requires_json_error_summary_for_serde_json_parse_errors() {
    let source = r#"
fn example(body: &str) {
    let a: Typed = serde_json::from_str(body).map_err(|e| {
        error!("parse failed: {:?}", e);
    })?;
    let b: Typed = serde_json::from_slice(body).map_err(|err| {
        tracing::warn!(error = %err, "parse failed");
    })?;
    let c: Value = serde_json::from_str(body).unwrap_or_else(|e| {
        error!("parse failed: {e}");
        Value::Null
    });
    let d: Typed = serde_json::from_str(body).map_err(|error| {
        error!("parse failed: error={}", JsonErrorSummary(&error));
    })?;
    let f: Typed = other::from_str(body).map_err(|e| {
        error!("not serde_json: {:?}", e);
    })?;
}
"#;

    let findings = collect_sensitive_log_findings("example.rs", source);

    assert_eq!(findings.len(), 3, "unexpected findings: {findings:#?}");
    assert!(findings
        .iter()
        .all(|finding| finding.contains("JsonErrorSummary")));
}

#[test]
fn openai_compatible_routes_do_not_request_user_storage_keys() {
    let openai_routes = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web/openai.rs");
    let contents =
        fs::read_to_string(&openai_routes).expect("OpenAI route source should be readable");

    assert!(
        !contents.contains("get_user_key("),
        "{} must not call get_user_key without API-key-bound seed wraps",
        openai_routes.display()
    );
}

#[test]
fn models_route_allows_optional_identity_but_requires_a_transport_session() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let main_source = fs::read_to_string(manifest_dir.join("src/main.rs"))
        .expect("main source should be readable");
    let openai_source = fs::read_to_string(manifest_dir.join("src/web/openai.rs"))
        .expect("OpenAI route source should be readable");

    assert!(
        main_source.contains("openai_models_routes(app_state.clone()).route_layer")
            && main_source.contains("validate_optional_openai_auth"),
        "the models route must use its dedicated optional-identity middleware"
    );

    let router_body = extract_function_body(&openai_source, "pub fn models_router");
    assert!(
        router_body.contains("\"/v1/models\"")
            && router_body.contains("decrypt_request::<()>")
            && !router_body.contains("decrypt_models_request"),
        "the models route must require the gateway's transport session for every request"
    );

    let handler_body = extract_function_body(&openai_source, "async fn proxy_models");
    assert!(
        openai_source.contains(
            "async fn proxy_models(\n    State(state): State<Arc<AppState>>,\n    axum::Extension(session_id): axum::Extension<TransportSession>,\n    user: Option<axum::Extension<User>>,\n)"
        )
            && handler_body.contains("encrypt_response(&state, &session_id, &models_response)"),
        "the models handler must require the transport session and answer through it"
    );
    assert!(
        !handler_body.contains("Json(models_response)"),
        "the models handler must not answer outside the transport response helper"
    );
}

#[test]
fn openai_auth_remains_outside_request_body_parsing() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let main_source = fs::read_to_string(manifest_dir.join("src/main.rs"))
        .expect("main source should be readable");
    let openai_source = fs::read_to_string(manifest_dir.join("src/web/openai.rs"))
        .expect("OpenAI route source should be readable");

    // `route_layer` is applied when the completed OpenAI router is composed
    // into the application, so it wraps the route-local body-parsing layers:
    // a caller is authenticated before its request body is parsed.
    assert!(
        main_source.contains(
            "openai_routes(app_state.clone())\n                .route_layer(from_fn_with_state(app_state.clone(), require_internal))\n                .route_layer(from_fn_with_state(app_state.clone(), validate_openai_auth))"
        ),
        "OpenAI routes must apply authentication outside route-local middleware"
    );

    let router_body = extract_function_body(&openai_source, "pub fn router");
    let chat_route_start = router_body
        .find("\"/v1/chat/completions\"")
        .expect("chat completions route should exist");
    let next_route_start = router_body[chat_route_start + 1..]
        .find(".route(")
        .map(|index| chat_route_start + 1 + index)
        .unwrap_or(router_body.len());
    let chat_route = &router_body[chat_route_start..next_route_start];
    assert!(
        chat_route.contains("decrypt_request::<Value>"),
        "chat completions must retain its route-local transport boundary"
    );
}

#[test]
fn web_routes_remain_jwt_authenticated_behind_the_transport_boundary() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let main_source = fs::read_to_string(manifest_dir.join("src/main.rs"))
        .expect("main source should be readable");
    let web_source = fs::read_to_string(manifest_dir.join("src/web/web_routes.rs"))
        .expect("web route source should be readable");

    let app_routes = extract_function_body(&main_source, "fn application_routes");
    let web_pos = app_routes
        .find("web_routes(app_state.clone())")
        .expect("web_routes must be mounted");
    let conv_pos = app_routes
        .find("conversations_routes(")
        .expect("conversations_routes must follow web_routes");
    let web_block = &app_routes[web_pos..conv_pos];
    assert!(
        web_block.contains("require_internal")
            && web_block.contains("validate_user_or_managed_host_jwt"),
        "provider-neutral web routes must remain behind require_internal and user/managed-host JWT validation"
    );

    let router_body = extract_function_body(&web_source, "pub fn router");
    assert_eq!(
        router_body.matches("decrypt_request::<Value>").count(),
        4,
        "all four web routes must parse request bodies at the transport boundary"
    );
    assert_eq!(
        web_source
            .matches("Extension(user): Extension<User>")
            .count(),
        4,
        "all four web handlers must require the JWT-injected user"
    );
    for handler in [
        "async fn search_web",
        "async fn extract_web",
        "async fn search_web_v2",
        "async fn contents_web_v2",
    ] {
        let handler_body = extract_function_body(&web_source, handler);
        assert!(
            handler_body.contains("encrypt_response(&state, &session_id, &response)"),
            "{handler} must answer through the transport response helper"
        );
    }
}

#[test]
fn user_jwt_middleware_requires_active_seed_wrap_before_request_extensions() {
    let jwt_source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/jwt.rs");
    let contents = fs::read_to_string(&jwt_source).expect("JWT source should be readable");
    let middleware_body = extract_function_body(&contents, "pub async fn validate_jwt");

    assert_patterns_in_order(
        middleware_body,
        &[
            "AuthContext::from_claims(&claims)",
            "if user.project_id != auth_context.project_id",
            "verify_seed_wrap_for_auth_context(&user, &auth_context)",
            "if access_token_expired",
            "req.extensions_mut().insert(auth_context)",
            "req.extensions_mut().insert(user)",
        ],
    );
}

#[test]
fn openai_jwt_fallback_inserts_signed_auth_context_but_api_keys_do_not() {
    let openai_auth_source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web/openai_auth.rs");
    let contents =
        fs::read_to_string(&openai_auth_source).expect("OpenAI auth source should be readable");
    let middleware_body = extract_function_body(&contents, "pub async fn validate_openai_auth");

    for required_pattern in [
        "AuthContext::from_claims(&claims)",
        "if user.project_id != auth_context.project_id",
        "verify_seed_wrap_for_auth_context(&user, &auth_context)",
        "req.extensions_mut().insert(auth_context)",
        "req.extensions_mut().insert(AuthMethod::Jwt)",
    ] {
        assert!(
            middleware_body.contains(required_pattern),
            "OpenAI JWT fallback must contain `{required_pattern}`"
        );
    }
    assert_patterns_in_order(
        middleware_body,
        &[
            "AuthContext::from_claims(&claims)",
            "if user.project_id != auth_context.project_id",
            "verify_seed_wrap_for_auth_context(&user, &auth_context)",
            "if access_token_expired",
            "req.extensions_mut().insert(auth_context)",
            "req.extensions_mut().insert(user)",
            "req.extensions_mut().insert(AuthMethod::Jwt)",
        ],
    );

    let api_key_insert = "insert(AuthMethod::ApiKey { public_id })";
    let api_key_index = middleware_body
        .find(api_key_insert)
        .expect("OpenAI API-key branch should insert AuthMethod::ApiKey { public_id }");
    let jwt_auth_context_index = middleware_body
        .find("AuthContext::from_claims(&claims)")
        .expect("OpenAI JWT fallback should parse AuthContext from claims");
    assert!(
        api_key_index < jwt_auth_context_index,
        "OpenAI API-key branch should return before JWT AuthContext parsing"
    );

    let api_key_branch = &middleware_body[..jwt_auth_context_index];
    assert!(
        !api_key_branch.contains("insert(auth_context)"),
        "OpenAI API-key auth must not synthesize or insert AuthContext without API-key-bound seed wraps"
    );
}

#[test]
fn refresh_route_preserves_signed_auth_context_without_recomputing_binding() {
    let login_routes = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web/login_routes.rs");
    let contents =
        fs::read_to_string(&login_routes).expect("login route source should be readable");
    let refresh_body = extract_function_body(&contents, "pub async fn refresh_token");

    for required_pattern in [
        "AuthContext::from_claims(&claims)",
        "verify_seed_wrap_for_auth_context(&user, &auth_context)",
        "TokenType::TransportV2Access",
        "TokenType::TransportV2Refresh",
    ] {
        assert!(
            refresh_body.contains(required_pattern),
            "refresh route must contain `{required_pattern}`"
        );
    }

    for forbidden_pattern in [
        "authenticate_user",
        "password_auth_context_for_user",
        "oauth_auth_context_for_user",
        "compute_password_auth_binding",
        "compute_oauth_auth_binding",
        "password_enc",
        "provider_user_id",
        "get_user_oauth_connection",
    ] {
        assert!(
            !refresh_body.contains(forbidden_pattern),
            "refresh route must not recompute auth binding from DB state via `{forbidden_pattern}`"
        );
    }
}

#[test]
fn legacy_token_constructor_is_only_used_for_third_party_tokens() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut findings = Vec::new();

    for root in REQUEST_TIME_SCAN_ROOTS {
        collect_pattern_matches(&manifest_dir.join(root), "NewToken::new(", &mut findings);
    }

    assert_eq!(
        findings.len(),
        1,
        "expected exactly one legacy token constructor use for third-party tokens, found:\n{}",
        findings.join("\n")
    );
    assert!(
        findings[0].contains("src/web/protected_routes.rs"),
        "legacy token constructor should only be used in protected third-party token route, found {}",
        findings[0]
    );

    let protected_routes = manifest_dir.join("src/web/protected_routes.rs");
    let contents =
        fs::read_to_string(&protected_routes).expect("protected route source should be readable");
    let third_party_body =
        extract_function_body(&contents, "pub async fn generate_third_party_token");

    assert!(third_party_body.contains("NewToken::new("));
    assert!(third_party_body.contains("TokenType::ThirdParty"));
}

#[test]
fn user_token_constructor_binds_signed_auth_context_to_user_project_without_logging_binding() {
    let jwt_source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/jwt.rs");
    let contents = fs::read_to_string(&jwt_source).expect("JWT source should be readable");
    let constructor_body =
        extract_function_body(&contents, "pub fn new_with_auth_context_and_session");

    for required_pattern in [
        "if user.project_id != auth_context.project_id",
        "return Err(ApiError::BadRequest)",
        "auth_context.apply_to_claims(&mut custom_claims)",
    ] {
        assert!(
            constructor_body.contains(required_pattern),
            "v2 user token constructor must contain `{required_pattern}`"
        );
    }

    for forbidden_pattern in [
        "Creating new v2 user token with claims",
        "{:?},\n            custom_claims",
        "{:?}\",\n            custom_claims",
    ] {
        assert!(
            !constructor_body.contains(forbidden_pattern),
            "v2 user token constructor must not log full custom claims via `{forbidden_pattern}`"
        );
    }
}

#[test]
fn destructive_password_reset_wipes_user_key_encrypted_storage_roots() {
    let db_source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/db.rs");
    let contents = fs::read_to_string(&db_source).expect("DB source should be readable");
    let reset_marker = "debug!(\"Completing destructive password reset\");";
    let reset_marker_index = contents.find(reset_marker).unwrap_or_else(|| {
        panic!("destructive reset implementation should contain `{reset_marker}`")
    });
    let implementation_start = contents[..reset_marker_index]
        .rfind("fn complete_destructive_password_reset")
        .expect("destructive reset implementation signature should exist");
    let reset_body = extract_function_body(
        &contents[implementation_start..],
        "fn complete_destructive_password_reset",
    );

    for table_name in DESTRUCTIVE_RESET_REQUIRED_TABLES {
        assert!(
            reset_body.contains(&format!("{table_name}::table")),
            "destructive reset must delete from `{table_name}`"
        );
        assert!(
            reset_body.contains(&format!("{table_name}::user_id.eq(user_id)")),
            "destructive reset must scope `{table_name}` deletion to user_id"
        );
    }

    for required_pattern in [
        "users::password_enc.eq(Some(new_password_enc))",
        "new_wrapping.upsert_by_credential(conn)",
        "user_oauth_connections::table",
        "user_oauth_connections::user_id.eq(user_id)",
        "password_reset_requests::id.eq(reset_request.id)",
        "password_reset_requests::user_id.eq(user_id)",
        "password_reset_requests::is_reset.eq(false)",
        "clock_timestamp()",
        "if consumed_reset_count != 1",
        "DBError::PasswordResetRequestNotFound",
        "password_reset_requests::id.ne(reset_request.id)",
    ] {
        assert!(
            reset_body.contains(required_pattern),
            "destructive reset must contain `{required_pattern}`"
        );
    }

    assert!(
        !reset_body.contains("users::seed_enc") && !reset_body.contains("new_legacy_seed_enc"),
        "destructive reset must not touch the removed legacy users.seed_enc bridge"
    );

    assert!(
        reset_body.contains("user_api_keys::table")
            && reset_body.contains("user_api_keys::user_id.eq(user_id)"),
        "destructive password reset must atomically revoke user_api_keys for the user"
    );
}

#[test]
fn destructive_password_reset_encrypted_schema_inventory_is_classified() {
    let schema_source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/models/schema.rs");
    let contents = fs::read_to_string(&schema_source).expect("schema source should be readable");
    let encrypted_tables = collect_schema_tables_with_encrypted_columns(&contents);

    let mut classified_tables = BTreeSet::new();
    classified_tables.extend(DESTRUCTIVE_RESET_REQUIRED_TABLES.iter().copied());
    classified_tables.extend(
        DESTRUCTIVE_RESET_CASCADE_ENCRYPTED_TABLES
            .iter()
            .map(|(table_name, _owner_table)| *table_name),
    );
    classified_tables.extend(DESTRUCTIVE_RESET_UPDATED_ENCRYPTED_TABLES.iter().copied());
    classified_tables.extend(ENCRYPTED_TABLES_NOT_USER_PRIVATE_STORAGE.iter().copied());

    let unclassified_tables = encrypted_tables
        .iter()
        .filter(|table_name| !classified_tables.contains(table_name.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    assert!(
        unclassified_tables.is_empty(),
        "encrypted schema tables must be classified for destructive reset handling:\n{}",
        unclassified_tables.join("\n")
    );

    let db_source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/db.rs");
    let db_contents = fs::read_to_string(&db_source).expect("DB source should be readable");
    let reset_marker = "debug!(\"Completing destructive password reset\");";
    let reset_marker_index = db_contents.find(reset_marker).unwrap_or_else(|| {
        panic!("destructive reset implementation should contain `{reset_marker}`")
    });
    let implementation_start = db_contents[..reset_marker_index]
        .rfind("fn complete_destructive_password_reset")
        .expect("destructive reset implementation signature should exist");
    let reset_body = extract_function_body(
        &db_contents[implementation_start..],
        "fn complete_destructive_password_reset",
    );

    for (cascade_table, owner_table) in DESTRUCTIVE_RESET_CASCADE_ENCRYPTED_TABLES {
        assert!(
            encrypted_tables.contains(*cascade_table),
            "`{cascade_table}` should remain in the encrypted schema inventory"
        );
        assert!(
            reset_body.contains(&format!("{owner_table}::table")),
            "`{cascade_table}` is classified as cascade-covered, so destructive reset must delete owner `{owner_table}`"
        );
    }
}

#[test]
fn seed_wrap_translation_code_and_build_targets_are_removed_after_rollout() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let migrations_source = manifest_dir.join("src/migrations.rs");
    let migrations_contents =
        fs::read_to_string(&migrations_source).expect("migrations source should be readable");
    let cargo_contents =
        fs::read_to_string(manifest_dir.join("Cargo.toml")).expect("Cargo.toml should be readable");

    let mut checked_files = vec![
        ("src/migrations.rs", migrations_contents),
        ("Cargo.toml", cargo_contents),
    ];

    for repo_root_file in ["flake.nix", "justfile"] {
        if let Ok(contents) = fs::read_to_string(manifest_dir.join(repo_root_file)) {
            checked_files.push((repo_root_file, contents));
        }
    }

    for forbidden_pattern in [
        "seed-wrap-translation",
        "migrate_aead_seed_wrappings_v1",
        "AEAD_SEED_WRAPPINGS_MIGRATION",
        "SeedWrapTranslationError",
        "opensecret-aead-translation",
    ] {
        for (file_name, contents) in &checked_files {
            assert!(
                !contents.contains(forbidden_pattern),
                "post-rollout serving source/build file `{file_name}` must not contain `{forbidden_pattern}`"
            );
        }
    }
}

#[test]
fn user_password_reset_uses_mac_lookup_and_destructive_reseed() {
    let main_source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/main.rs");
    let contents = fs::read_to_string(&main_source).expect("main source should be readable");
    let create_body = extract_function_body(&contents, "async fn create_password_reset_request");
    let confirm_body = extract_function_body(&contents, "async fn confirm_password_reset");
    let proof_body = extract_function_body(&contents, "fn verify_password_reset_proof");

    for required_pattern in [
        "user.password_enc.is_some()",
        "password_reset_code_mac(",
        "NewPasswordResetRequest::new(",
        "reset_code_mac.to_vec()",
    ] {
        assert!(
            create_body.contains(required_pattern),
            "password reset request creation must contain `{required_pattern}`"
        );
    }

    // The proof itself is a read-only check shared with the v2 options route:
    // MAC lookup, password-backed eligibility, expiration, and the client
    // secret comparison all live in `verify_password_reset_proof`.
    for required_pattern in [
        "user.get_email().is_none()",
        "user.password_enc.is_none()",
        "password_reset_code_mac(",
        "get_password_reset_request_by_user_id_and_code(user.uuid, reset_code_mac.to_vec())",
    ] {
        assert!(
            proof_body.contains(required_pattern),
            "the shared reset proof must contain `{required_pattern}`"
        );
    }

    for required_pattern in [
        "self.verify_password_reset_proof(",
        "generate_twelve_word_seed",
        "verify_new_password_seed_wrapping_for_user(",
        "complete_destructive_password_reset(",
    ] {
        assert!(
            confirm_body.contains(required_pattern),
            "password reset confirm must contain `{required_pattern}`"
        );
    }

    for forbidden_pattern in [
        "encrypt_with_key(&secret_key, alphanumeric_code",
        "encrypt_with_key(&secret_key, alphanumeric_code.as_bytes())",
        "legacy_seed_enc",
        "encrypt_with_key(&secret_key, user_seed_words.as_bytes())",
    ] {
        assert!(
            !create_body.contains(forbidden_pattern) && !confirm_body.contains(forbidden_pattern),
            "user password reset must not store portable encrypted reset/seed material via `{forbidden_pattern}`"
        );
    }
}

#[test]
fn oauth_login_uses_verified_project_scoped_subject_and_pre_token_unwrap() {
    let oauth_source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web/oauth_routes.rs");
    let contents =
        fs::read_to_string(&oauth_source).expect("OAuth route source should be readable");
    let shared_oauth_body =
        extract_function_body(&contents, "async fn find_or_create_user_from_oauth");
    let authenticated_body = extract_function_body(&contents, "fn authenticated_oauth_user");
    let apple_native_body =
        extract_function_body(&contents, "pub async fn handle_apple_native_signin");

    for required_pattern in [
        "get_project_user_oauth_connection_by_provider_subject(",
        "provider.id",
        "&provider_user_id",
        "project_id",
        "update_provider_connection(app_state, &existing_connection, &access_token)",
        "authenticated_oauth_user(app_state, user, provider_name, &provider_user_id)",
    ] {
        assert!(
            shared_oauth_body.contains(required_pattern),
            "shared OAuth flow must contain `{required_pattern}`"
        );
    }

    for required_pattern in [
        "oauth_auth_context_for_user(&user, provider_name, provider_user_id)",
        "verify_seed_wrap_for_auth_context(&user, &auth_context)",
    ] {
        assert!(
            authenticated_body.contains(required_pattern),
            "OAuth token issuance must contain `{required_pattern}`"
        );
    }

    // OAuth login is mutually exclusive with passkey 2FA in both directions:
    // an account holding any passkey state fails closed before an OAuth
    // auth context is ever computed or a token issued.
    let passkey_state_check = authenticated_body
        .find("user_has_any_passkey_state(user.uuid)")
        .expect("OAuth login must check passkey 2FA state");
    let forbidden_rejection = authenticated_body
        .find("ApiError::Forbidden")
        .expect("OAuth login must reject passkey-enabled accounts");
    let auth_context_computation = authenticated_body
        .find("oauth_auth_context_for_user(")
        .expect("OAuth login must compute its auth context");
    assert!(
        passkey_state_check < forbidden_rejection && forbidden_rejection < auth_context_computation,
        "OAuth login must reject passkey-enabled accounts before computing an auth context"
    );

    for required_pattern in [
        "get_project_user_oauth_connection_by_provider_subject(",
        "apple_provider.id",
        "&verified_user_id",
        "project.id",
        "update_provider_connection(&app_state, &connection, &access_token)",
        "authenticated_oauth_user(&app_state, user, \"apple\", &verified_user_id)",
    ] {
        assert!(
            apple_native_body.contains(required_pattern),
            "Apple native OAuth flow must contain `{required_pattern}`"
        );
    }
}

#[test]
fn password_credential_lifecycle_rewraps_seed_and_reissues_tokens() {
    let main_source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/main.rs");
    let main_contents = fs::read_to_string(&main_source).expect("main source should be readable");
    let db_source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/db.rs");
    let db_contents = fs::read_to_string(&db_source).expect("DB source should be readable");
    let protected_source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web/protected_routes.rs");
    let protected_contents =
        fs::read_to_string(&protected_source).expect("protected route source should be readable");

    let change_password_route =
        extract_function_body(&protected_contents, "pub async fn change_password");
    assert!(
        protected_contents.contains(
            "pub async fn change_password(\n    State(data): State<Arc<AppState>>,\n    Extension(user): Extension<User>,\n    Extension(auth_context): Extension<AuthContext>,"
        ),
        "password change route must require the current signed AuthContext extension"
    );
    for required_pattern in [
        "require_current_password(",
        "StepUpAction::ChangePassword",
        "change_passkey_password(",
        ".update_user_password_and_seed_wrap(",
        "&auth_context",
        "issue_durable_user_tokens(",
        "&new_auth_context",
    ] {
        assert!(
            change_password_route.contains(required_pattern),
            "password change route must contain `{required_pattern}`"
        );
    }
    assert!(
        !change_password_route.contains("&authenticated_user.auth_context"),
        "password change must unwrap with the current signed AuthContext, not a DB-recomputed password auth context"
    );

    let password_update_helper = extract_function_body(
        &main_contents,
        "async fn update_user_password_and_seed_wrap",
    );
    for required_pattern in [
        "let expected_password_enc = user",
        "decrypt_seed_for_auth_context(user, auth_context)",
        "encrypt_user_password_verifier(new_password)",
        "new_password_seed_wrapping_for_user(user, &password_hash, &plaintext_seed)",
        "password_auth_context_for_user(user, &password_hash)",
        "expected_password_enc",
        "encrypted_password",
        "new_wrapping",
        "verify_seed_wrap_for_auth_context(user, &new_auth_context)",
    ] {
        assert!(
            password_update_helper.contains(required_pattern),
            "password update helper must contain `{required_pattern}`"
        );
    }
    assert!(
        !password_update_helper.contains("StaleCredentialState => Error::AuthenticationError"),
        "a lost credential CAS after the current password verified is a conflict, not a bad password"
    );

    let password_update_start = db_contents
        .rfind("fn update_user_password_and_seed_wrap")
        .expect("password seed-wrap update implementation signature should exist");
    let password_update_db = extract_function_body(
        &db_contents[password_update_start..],
        "fn update_user_password_and_seed_wrap",
    );
    assert_patterns_in_order(
        password_update_db,
        &[
            "users::password_enc.eq(Some(expected_password_enc.to_vec()))",
            "users::password_enc.eq(Some(new_password_enc))",
            "if updated_user_count != 1",
            "DBError::StaleCredentialState",
            "UserSeedWrapping::delete_for_user_and_kind(",
            "CredentialKind::Password.as_str()",
            "new_wrapping.insert(conn)",
        ],
    );
    assert!(
        !password_update_db.contains("new_wrapping.upsert_by_credential(conn)"),
        "password change must delete all password wraps before inserting the replacement, not rely on DB-controlled lookup-hash upsert"
    );

    assert!(
        !protected_contents.contains("/protected/convert_guest")
            && !protected_contents.contains("convert_guest_to_email")
            && !main_contents.contains("convert_guest_to_email_and_seed_wrap")
            && !db_contents.contains("update_user_and_seed_wrap"),
        "guest conversion is intentionally unsupported; do not reintroduce it without revisiting the seed-wrap lifecycle"
    );
}

#[test]
fn passkey_state_checks_count_and_bounded_readers_never_load_oversized_rows() {
    let main_source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/main.rs");
    let main_contents = fs::read_to_string(&main_source).expect("main source should be readable");
    let db_source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/db.rs");
    let db_contents = fs::read_to_string(&db_source).expect("DB source should be readable");
    let passkey_model_source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/models/user_passkeys.rs");
    let passkey_model =
        fs::read_to_string(&passkey_model_source).expect("passkey model should be readable");
    let wrapping_model_source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/models/user_seed_wrappings.rs");
    let wrapping_model =
        fs::read_to_string(&wrapping_model_source).expect("wrapping model should be readable");

    // Presence and passkey-state helpers answer with COUNT queries and the
    // bijection check compares wrap references, so none of them materializes
    // `seed_enc` ciphertext.
    for (source, signature) in [
        (&main_contents, "fn user_has_any_passkey_state"),
        (&main_contents, "fn user_has_any_oauth_state"),
        (&main_contents, "fn inspect_account_passkey_state"),
        (&db_contents, "fn require_no_passkey_state_in_tx"),
    ] {
        let body = extract_function_body(source, signature);
        assert!(
            !body.contains("get_user_seed_wrappings_for_user_and_kind"),
            "{signature} must not load full seed wraps"
        );
        assert!(
            !body.contains("seed_enc"),
            "{signature} must not read seed_enc"
        );
    }
    for (source, signature, required) in [
        (
            &main_contents,
            "fn user_has_any_passkey_state",
            "count_user_seed_wrappings_for_user_and_kind",
        ),
        (
            &main_contents,
            "fn user_has_any_oauth_state",
            "count_user_oauth_connections_for_user",
        ),
        (
            &main_contents,
            "fn inspect_account_passkey_state",
            "get_seed_wrap_references_for_user_and_kind",
        ),
        (
            &db_contents,
            "fn require_no_passkey_state_in_tx",
            "count_for_user_and_kind",
        ),
    ] {
        assert!(
            extract_function_body(source, signature).contains(required),
            "{signature} must keep counting instead of loading rows"
        );
    }

    // The unwrap candidate reader never reads the lookup hash: a corrupt
    // hash must not disqualify a healthy envelope from unwrapping (password
    // change heals corrupt-hash wraps), and no oversized hash is ever
    // transferred. The unwrap loop must enumerate candidates, not rows.
    let candidates_body =
        extract_function_body(&wrapping_model, "fn get_candidates_for_user_and_kind");
    assert!(
        candidates_body.contains("case_when(")
            && candidates_body.contains("octet_length(user_seed_wrappings::seed_enc)"),
        "the candidate reader must guard the envelope bound in SQL"
    );
    assert!(
        !candidates_body.contains("credential_lookup_hash"),
        "the candidate reader must not read the lookup hash"
    );
    assert!(
        extract_function_body(&main_contents, "fn decrypt_seed_for_auth_context")
            .contains("get_seed_wrap_candidates_for_user_and_kind"),
        "the unwrap loop must enumerate candidates, not full wrap rows"
    );

    // The bounded readers project every variable-length column through a
    // CASE guard and fail closed on out-of-bounds rows. The three full wrap
    // readers share one guarded projection.
    let passkey_reader_body = extract_function_body(&passkey_model, "fn get_for_user");
    for required in ["case_when(", "octet_length", "char_length", "cardinality"] {
        assert!(
            passkey_reader_body.contains(required),
            "UserPasskey::get_for_user must guard column bounds in the SQL projection ({required})"
        );
    }
    for signature in [
        "fn get_for_user_and_kind",
        "fn get_by_credential",
        "fn get_recovery_for_user",
    ] {
        let body = extract_function_body(&wrapping_model, signature);
        assert!(
            body.contains("bounded_wrapping_columns!()"),
            "{signature} must select the bounded wrap projection"
        );
    }
    let references_body =
        extract_function_body(&wrapping_model, "fn get_references_for_user_and_kind");
    assert!(
        references_body.contains("case_when(") && references_body.contains("octet_length"),
        "wrap reference reader must guard the lookup hash bound in SQL"
    );
    assert!(
        !references_body.contains("seed_enc"),
        "wrap reference reader must not read seed_enc"
    );
    assert!(
        wrapping_model.contains("case_when(")
            && wrapping_model.contains("octet_length(user_seed_wrappings::credential_lookup_hash)")
            && wrapping_model.contains("octet_length(user_seed_wrappings::seed_enc)"),
        "the shared wrap projection must guard both binary columns"
    );
    for required in ["StorageIntegrity", ".limit(MAX_PASSKEYS_PER_USER + 1)"] {
        for (source, signature) in [
            (&passkey_model, "fn get_for_user"),
            (&wrapping_model, "fn get_for_user_and_kind"),
            (&wrapping_model, "fn get_references_for_user_and_kind"),
        ] {
            assert!(
                extract_function_body(source, signature).contains(required),
                "{signature} must cap the result set and fail closed ({required})"
            );
        }
    }
    for (source, signature) in [
        (&passkey_model, "fn get_for_user"),
        (&wrapping_model, "fn get_for_user_and_kind"),
    ] {
        assert!(
            extract_function_body(source, signature).contains("rows.len() > MAX_PASSKEYS_PER_USER"),
            "{signature} must fail closed when the cap is exceeded instead of truncating"
        );
    }
}

#[test]
fn platform_access_expiry_is_signaled_only_after_user_validation() {
    let jwt_source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/jwt.rs");
    let contents = fs::read_to_string(&jwt_source).expect("JWT source should be readable");
    let middleware_body = extract_function_body(&contents, "pub async fn validate_platform_jwt");

    assert_patterns_in_order(
        middleware_body,
        &[
            "Uuid::parse_str(&claims.sub)",
            "get_platform_user_by_uuid(platform_user_id)",
            "if access_token_expired",
            "req.extensions_mut().insert(platform_user)",
        ],
    );
}

#[test]
fn password_registration_and_login_issue_tokens_only_after_seed_wrap_verification() {
    let main_source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/main.rs");
    let main_contents = fs::read_to_string(&main_source).expect("main source should be readable");
    let login_source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web/login_routes.rs");
    let login_contents =
        fs::read_to_string(&login_source).expect("login route source should be readable");

    let register_user_body = extract_function_body(&main_contents, "async fn register_user");
    for required_pattern in [
        "generate_hash(password)",
        "generate_twelve_word_seed",
        "NewUser::new(creds.email, Some(encrypted_pw), project.id)",
        "create_user_with_password_seed_wrap(",
    ] {
        assert!(
            register_user_body.contains(required_pattern),
            "registration helper must contain `{required_pattern}`"
        );
    }
    assert!(
        !register_user_body.contains("encrypt_with_key(&secret_key, user_seed_words.as_bytes())"),
        "registration must not write legacy users.seed_enc ciphertext"
    );

    let create_user_wrap_body =
        extract_function_body(&main_contents, "fn create_user_with_password_seed_wrap");
    for required_pattern in [
        "conn.transaction::<_, CreateUserSeedWrapTransactionError, _>",
        "new_user.insert(conn)",
        "new_password_seed_wrapping_for_user(",
        "new_wrapping.upsert_by_credential(conn)",
    ] {
        assert!(
            create_user_wrap_body.contains(required_pattern),
            "password registration must atomically create user and seed wrap with `{required_pattern}`"
        );
    }

    let new_password_wrap_body =
        extract_function_body(&main_contents, "fn new_password_seed_wrapping_for_user");
    for required_pattern in [
        "encrypt_seed_v1(",
        "verify_new_password_seed_wrapping_for_user(",
    ] {
        assert!(
            new_password_wrap_body.contains(required_pattern),
            "new password seed wrap construction must contain `{required_pattern}`"
        );
    }

    let create_oauth_user_wrap_body =
        extract_function_body(&main_contents, "pub fn create_user_with_oauth_seed_wrap");
    for required_pattern in [
        "conn.transaction::<_, CreateUserSeedWrapTransactionError, _>",
        "new_user.insert(conn)",
        "NewUserOAuthConnection",
        "new_connection.insert(conn)",
        "new_oauth_seed_wrapping_for_user(",
        "new_wrapping.upsert_by_credential(conn)",
        "NewEmailVerification::new(user.uuid, 24, true)",
        "new_verification.insert(conn)",
    ] {
        assert!(
            create_oauth_user_wrap_body.contains(required_pattern),
            "OAuth registration must atomically create user, provider connection, seed wrap, and verified email with `{required_pattern}`"
        );
    }

    let create_oauth_wrap_body =
        extract_function_body(&main_contents, "fn new_oauth_seed_wrapping_for_user");
    for required_pattern in [
        "encrypt_seed_v1(",
        "verify_new_oauth_seed_wrapping_for_user(",
    ] {
        assert!(
            create_oauth_wrap_body.contains(required_pattern),
            "OAuth seed wrap creation must contain `{required_pattern}`"
        );
    }

    let register_route = extract_function_body(&login_contents, "pub async fn register");
    for required_pattern in [
        "data.register_user(creds.clone()).await",
        "login_internal(",
        "password: creds.password",
    ] {
        assert!(
            register_route.contains(required_pattern),
            "registration route must contain `{required_pattern}`"
        );
    }

    let verify_password_body =
        extract_function_body(&main_contents, "async fn verify_user_password");
    for required_pattern in [
        "let user_password = zeroize::Zeroizing::new(user_password);",
        "decrypt_with_key(&secret_key, password_enc)",
        "verify_password(user_password.as_str(), &decrypted_password_hash)",
    ] {
        assert!(
            verify_password_body.contains(required_pattern),
            "password verifier helper must contain `{required_pattern}`"
        );
    }
    assert!(
        !verify_password_body.contains("(*decrypted_password_hash).clone()"),
        "password verifier helper must not clone the decrypted hash into a plain String"
    );

    assert!(
        main_contents.contains(
            "fn decrypt_seed_for_auth_context(\n        &self,\n        user: &User,\n        auth_context: &AuthContext,\n    ) -> Result<zeroize::Zeroizing<Vec<u8>>, Error>"
        ),
        "decrypt_seed_for_auth_context must wrap decrypted seeds in Zeroizing at decryption"
    );

    let encrypt_verifier_body =
        extract_function_body(&main_contents, "async fn encrypt_user_password_verifier(");
    for required_pattern in [
        "let new_password = zeroize::Zeroizing::new(new_password);",
        "zeroize::Zeroizing::new(password_auth::generate_hash(new_password.as_str()))",
    ] {
        assert!(
            encrypt_verifier_body.contains(required_pattern),
            "encrypt_user_password_verifier must keep password and hash in Zeroizing (`{required_pattern}`)"
        );
    }

    let seed_wrapping_contents =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/seed_wrapping.rs"))
            .expect("seed_wrapping.rs should be readable");
    let verify_passkey_wrap_body = extract_function_body(
        &seed_wrapping_contents,
        "pub fn verify_password_passkey_seed_wrapping",
    );
    assert!(
        verify_passkey_wrap_body.contains("let decrypted_seed = Zeroizing::new("),
        "verify_password_passkey_seed_wrapping must wrap decrypted_seed in Zeroizing"
    );

    let encrypt_contents =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/encrypt.rs"))
            .expect("encrypt.rs should be readable");
    assert!(
        encrypt_contents.contains("pub struct CanonicalBytes {\n    bytes: Zeroizing<Vec<u8>>,"),
        "CanonicalBytes must store its buffer in Zeroizing<Vec<u8>>"
    );

    let authenticate_body = extract_function_body(&main_contents, "async fn authenticate_user");
    for required_pattern in [
        "self.verify_user_password(&user, user_password).await?",
        "self.inspect_account_passkey_state(&user)?",
        "password_auth_context_for_user(&user, &snapshot.verifier)",
        "verify_seed_wrap_for_auth_context(&user, &auth_context)",
        "AuthenticatedUser { user, auth_context }",
    ] {
        assert!(
            authenticate_body.contains(required_pattern),
            "password authentication must contain `{required_pattern}`"
        );
    }

    let login_internal_body = extract_function_body(&login_contents, "async fn login_internal");
    for required_pattern in [
        ".authenticate_user(",
        "issue_durable_user_tokens(",
        "&authenticated_user.auth_context",
    ] {
        assert!(
            login_internal_body.contains(required_pattern),
            "password login must contain `{required_pattern}`"
        );
    }

    let jwt_contents = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/jwt.rs"))
        .expect("JWT source should be readable");
    // The trailing "(" anchors the exact fn name so these lookups can never
    // match issue_durable_user_tokens_with_passkey instead.
    let durable_issuer =
        extract_function_body(&jwt_contents, "pub(crate) fn issue_durable_user_tokens(");
    assert!(
        durable_issuer.contains("issue_durable_user_tokens_with_passkey("),
        "issue_durable_user_tokens must delegate to issue_durable_user_tokens_with_passkey"
    );
    let passkey_durable_issuer = extract_function_body(
        &jwt_contents,
        "pub(crate) fn issue_durable_user_tokens_with_passkey(",
    );
    for required_pattern in ["insert_user_auth_session(", "sign_durable_user_tokens("] {
        assert!(
            passkey_durable_issuer.contains(required_pattern),
            "durable user token issuer must contain `{required_pattern}`"
        );
    }
    let durable_signer =
        extract_function_body(&jwt_contents, "pub(crate) fn sign_durable_user_tokens(");
    for required_pattern in [
        "NewToken::new_with_auth_context_and_session(",
        "TokenType::TransportV2Access",
        "TokenType::TransportV2Refresh",
    ] {
        assert!(
            durable_signer.contains(required_pattern),
            "durable user token signer must contain `{required_pattern}`"
        );
    }
}

fn collect_sensitive_log_findings(source_path: &str, source: &str) -> Vec<String> {
    let syntax = syn::parse_file(source)
        .unwrap_or_else(|error| panic!("{source_path} should parse as Rust source: {error}"));
    let mut visitor = SensitiveLogVisitor {
        source_path,
        findings: Vec::new(),
    };
    visitor.visit_file(&syntax);
    visitor.findings
}

fn collect_source_findings_in_path(
    path: &Path,
    manifest_dir: &Path,
    collect: fn(&str, &str) -> Vec<String>,
    findings: &mut Vec<String>,
) {
    if path.is_dir() {
        for entry in fs::read_dir(path).expect("source directory should be readable") {
            let entry = entry.expect("source directory entry should be readable");
            collect_source_findings_in_path(&entry.path(), manifest_dir, collect, findings);
        }
        return;
    }

    if path.extension().and_then(|extension| extension.to_str()) != Some("rs") {
        return;
    }

    let contents = fs::read_to_string(path)
        .unwrap_or_else(|_| panic!("{} should be readable", path.display()));
    let relative_path = path.strip_prefix(manifest_dir).unwrap_or(path);
    findings.extend(collect(&relative_path.display().to_string(), &contents));
}

fn collect_derived_debug_findings(source_path: &str, source: &str) -> Vec<String> {
    let syntax = syn::parse_file(source)
        .unwrap_or_else(|error| panic!("{source_path} should parse as Rust source: {error}"));
    let mut visitor = DerivedDebugVisitor {
        source_path,
        findings: Vec::new(),
    };
    visitor.visit_file(&syntax);
    visitor.findings
}

struct DerivedDebugVisitor<'a> {
    source_path: &'a str,
    findings: Vec<String>,
}

impl<'ast> Visit<'ast> for DerivedDebugVisitor<'_> {
    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        let name = item.ident.to_string();
        if REDACTED_DEBUG_TYPES.contains(&name.as_str()) && derives_debug(&item.attrs) {
            self.findings.push(format!(
                "{}: `{name}` derives `Debug`; write a manual impl that redacts its secrets",
                self.source_path
            ));
        }
        visit::visit_item_struct(self, item);
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        let name = item.ident.to_string();
        if REDACTED_DEBUG_TYPES.contains(&name.as_str()) && derives_debug(&item.attrs) {
            self.findings.push(format!(
                "{}: `{name}` derives `Debug`; write a manual impl that redacts its secrets",
                self.source_path
            ));
        }
        visit::visit_item_enum(self, item);
    }
}

fn derives_debug(attrs: &[syn::Attribute]) -> bool {
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("derive"))
        .any(|attr| {
            let derived = attr
                .parse_args_with(
                    syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated,
                )
                .expect("derive attribute should list paths");
            derived.iter().any(|derived_path| {
                derived_path
                    .segments
                    .last()
                    .is_some_and(|segment| segment.ident == "Debug")
            })
        })
}

struct SensitiveLogVisitor<'a> {
    source_path: &'a str,
    findings: Vec<String>,
}

impl<'ast> Visit<'ast> for SensitiveLogVisitor<'_> {
    fn visit_macro(&mut self, log_macro: &'ast syn::Macro) {
        let Some(macro_name) = log_macro
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string())
        else {
            return;
        };

        if FORBIDDEN_LOG_MACROS.contains(&macro_name.as_str()) {
            self.findings.push(format!(
                "{}: `{}!` is forbidden; trace output is never enabled, use `debug!`",
                self.source_path, macro_name
            ));
        }

        if LOG_MACROS.contains(&macro_name.as_str()) {
            let body = log_macro.tokens.to_string();
            let debug_fields = match macro_name.as_str() {
                "debug" | "debug_span" => DEBUG_IDENTIFIERS,
                "event" | "span" if contains_identifier(&body, "DEBUG") => DEBUG_IDENTIFIERS,
                _ => &[],
            };
            let mut sensitive_references = SENSITIVE_LOG_IDENTIFIERS
                .iter()
                .chain(debug_fields)
                .filter(|identifier| contains_identifier(&body, identifier))
                .map(|identifier| format!("identifier `{identifier}`"))
                .collect::<Vec<_>>();
            sensitive_references.extend(
                SENSITIVE_LOG_MESSAGES
                    .iter()
                    .filter(|message| body.contains(*message))
                    .map(|message| format!("message `{message}`")),
            );

            if !sensitive_references.is_empty() {
                self.findings.push(format!(
                    "{}: `{}!` references {}",
                    self.source_path,
                    macro_name,
                    sensitive_references.join(", ")
                ));
            }
        }

        visit::visit_macro(self, log_macro);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if ERROR_HANDLER_METHODS.contains(&call.method.to_string().as_str())
            && is_serde_json_parse_call(&call.receiver)
        {
            if let Some((error_name, closure_body)) = single_argument_closure(call) {
                let mut raw_uses = RawErrorLogVisitor {
                    error_name: &error_name,
                    macros: Vec::new(),
                };
                raw_uses.visit_expr(closure_body);
                for macro_name in raw_uses.macros {
                    self.findings.push(format!(
                        "{}: `{}!` formats serde_json error `{}` directly; wrap it in `JsonErrorSummary`",
                        self.source_path, macro_name, error_name
                    ));
                }
            }
        }

        visit::visit_expr_method_call(self, call);
    }
}

fn is_serde_json_parse_call(expr: &syn::Expr) -> bool {
    let syn::Expr::Call(call) = expr else {
        return false;
    };
    let syn::Expr::Path(function) = call.func.as_ref() else {
        return false;
    };
    let segments = function
        .path
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect::<Vec<_>>();
    matches!(
        segments.as_slice(),
        [.., module, function] if module == "serde_json"
            && SERDE_JSON_PARSE_FUNCTIONS.contains(&function.as_str())
    )
}

fn single_argument_closure(call: &syn::ExprMethodCall) -> Option<(String, &syn::Expr)> {
    let syn::Expr::Closure(closure) = call.args.first()? else {
        return None;
    };
    let [syn::Pat::Ident(error)] = closure.inputs.iter().collect::<Vec<_>>().as_slice() else {
        return None;
    };
    Some((error.ident.to_string(), closure.body.as_ref()))
}

/// Finds log macros in an error-handling closure that use the error value
/// other than as `JsonErrorSummary(&error)`.
struct RawErrorLogVisitor<'a> {
    error_name: &'a str,
    macros: Vec<String>,
}

impl<'ast> Visit<'ast> for RawErrorLogVisitor<'_> {
    fn visit_macro(&mut self, log_macro: &'ast syn::Macro) {
        let Some(macro_name) = log_macro
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string())
        else {
            return;
        };

        if LOG_MACROS.contains(&macro_name.as_str())
            && formats_raw_error(&log_macro.tokens.to_string(), self.error_name)
        {
            self.macros.push(macro_name);
        }

        visit::visit_macro(self, log_macro);
    }
}

/// Whether macro tokens use `name` outside `JsonErrorSummary(&name)`, either
/// as an argument or as an inline `{name}` capture in a format string. Words in
/// the message text itself do not count.
fn formats_raw_error(tokens: &str, name: &str) -> bool {
    let mut code = String::new();
    let mut inline_capture = false;
    let mut rest = tokens;
    while let Some(start) = rest.find('"') {
        code.push_str(&rest[..start]);
        let literal = &rest[start + 1..];
        let mut end = 0;
        let mut escaped = false;
        for (index, character) in literal.char_indices() {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                end = index;
                break;
            }
        }
        let text = &literal[..end];
        inline_capture |=
            text.contains(&format!("{{{name}}}")) || text.contains(&format!("{{{name}:"));
        rest = &literal[end + 1..];
    }
    code.push_str(rest);

    let code: String = code
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    let uses = code
        .match_indices(name)
        .filter(|(start, _)| {
            let before = code[..*start].chars().next_back();
            let after = code[start + name.len()..].chars().next();
            !before.is_some_and(is_identifier_character)
                && !after.is_some_and(is_identifier_character)
        })
        .count();
    let summarized = code.matches(&format!("JsonErrorSummary(&{name})")).count();
    inline_capture || uses > summarized
}

fn contains_identifier(source: &str, identifier: &str) -> bool {
    source.match_indices(identifier).any(|(start, _)| {
        let before = source[..start].chars().next_back();
        let after = source[start + identifier.len()..].chars().next();
        !before.is_some_and(is_identifier_character) && !after.is_some_and(is_identifier_character)
    })
}

fn is_identifier_character(character: char) -> bool {
    character == '_' || character.is_alphanumeric()
}

fn collect_forbidden_legacy_seed_matches(
    path: &Path,
    forbidden_patterns: &[&str],
    findings: &mut Vec<String>,
) {
    if path.is_dir() {
        for entry in fs::read_dir(path).expect("source directory should be readable") {
            let entry = entry.expect("source directory entry should be readable");
            collect_forbidden_legacy_seed_matches(&entry.path(), forbidden_patterns, findings);
        }
        return;
    }

    if path.extension().and_then(|extension| extension.to_str()) != Some("rs") {
        return;
    }

    let contents = fs::read_to_string(path).expect("source file should be readable");
    for (line_index, line) in contents.lines().enumerate() {
        for pattern in forbidden_patterns {
            if line.contains(pattern) {
                findings.push(format!(
                    "{}:{} contains `{}`",
                    path.display(),
                    line_index + 1,
                    pattern
                ));
            }
        }
    }
}

fn collect_pattern_matches(path: &Path, pattern: &str, findings: &mut Vec<String>) {
    if path.is_dir() {
        for entry in fs::read_dir(path).expect("source directory should be readable") {
            let entry = entry.expect("source directory entry should be readable");
            collect_pattern_matches(&entry.path(), pattern, findings);
        }
        return;
    }

    if path.extension().and_then(|extension| extension.to_str()) != Some("rs") {
        return;
    }

    let contents = fs::read_to_string(path).expect("source file should be readable");
    for (line_index, line) in contents.lines().enumerate() {
        if line.contains(pattern) {
            findings.push(format!(
                "{}:{} contains `{}`",
                path.display(),
                line_index + 1,
                pattern
            ));
        }
    }
}

fn collect_schema_tables_with_encrypted_columns(schema_source: &str) -> BTreeSet<String> {
    let mut encrypted_tables = BTreeSet::new();
    let mut in_table_macro = false;
    let mut current_table: Option<String> = None;

    for line in schema_source.lines() {
        let trimmed = line.trim();

        if trimmed == "diesel::table! {" {
            in_table_macro = true;
            current_table = None;
            continue;
        }

        if !in_table_macro {
            continue;
        }

        if current_table.is_none() && trimmed.ends_with('{') && trimmed.contains(" (") {
            let table_name = trimmed
                .split_whitespace()
                .next()
                .expect("schema table declaration should have a table name");
            current_table = Some(table_name.to_string());
            continue;
        }

        if trimmed == "}" {
            in_table_macro = false;
            current_table = None;
            continue;
        }

        let is_encrypted_column = trimmed.contains("_enc ->")
            || trimmed.contains("encrypted_code ->")
            || trimmed.contains("ciphertext ->");
        if is_encrypted_column {
            let table_name = current_table.as_ref().unwrap_or_else(|| {
                panic!("encrypted column `{trimmed}` should appear inside a table declaration")
            });
            encrypted_tables.insert(table_name.clone());
        }
    }

    encrypted_tables
}

fn extract_function_body<'a>(source: &'a str, signature: &str) -> &'a str {
    let signature_start = source
        .find(signature)
        .unwrap_or_else(|| panic!("function signature `{signature}` should exist"));
    let body_start = source[signature_start..]
        .find('{')
        .map(|offset| signature_start + offset)
        .unwrap_or_else(|| panic!("function `{signature}` should have a body"));

    let mut depth = 0i32;
    for (relative_index, byte) in source[body_start..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    let body_end = body_start + relative_index + 1;
                    return &source[body_start..body_end];
                }
            }
            _ => {}
        }
    }

    panic!("function `{signature}` body should be balanced");
}

fn assert_patterns_in_order(source: &str, patterns: &[&str]) {
    let mut search_offset = 0usize;

    for pattern in patterns {
        let relative_index = source[search_offset..]
            .find(pattern)
            .unwrap_or_else(|| panic!("expected `{pattern}` after offset {search_offset}"));
        search_offset += relative_index + pattern.len();
    }
}

#[test]
fn recovery_management_routes_require_jwt_and_encrypted_requests() {
    let protected_routes =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web/protected_routes.rs");
    let contents =
        fs::read_to_string(&protected_routes).expect("protected routes source should be readable");

    let router_body = extract_function_body(&contents, "pub fn recovery_router");

    for (path, layer) in [
        ("/protected/recovery-code", "decrypt_request::<()>"),
        (
            "/protected/recovery-code/enroll",
            "decrypt_request::<EnrollRecoveryRequest>",
        ),
        (
            "/protected/recovery-code/rotate",
            "decrypt_request::<RotateRecoveryRequest>",
        ),
        (
            "/protected/recovery-code",
            "decrypt_request::<DisableRecoveryRequest>",
        ),
    ] {
        assert!(
            router_body.contains(&format!("\"{path}\"")) && router_body.contains(layer),
            "recovery route `{path}` must carry its encrypted-request layer (`{layer}`)"
        );
    }

    for route in [
        "recovery_status",
        "enroll_recovery",
        "rotate_recovery",
        "disable_recovery",
    ] {
        assert!(
            router_body.contains(route),
            "recovery sub-router must wire `{route}`"
        );
    }

    assert!(
        router_body.contains("from_fn_with_state(app_state.clone(), validate_jwt)"),
        "the recovery sub-router must apply the user-JWT middleware"
    );

    // The application router merges the recovery router outside the shared
    // protected-routes JWT layer, so the JWT middleware is not stacked twice.
    let main_contents =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/main.rs"))
            .expect("main source should be readable");
    assert!(
        main_contents.contains("recovery_router(app_state.clone())"),
        "application routes must merge the dedicated recovery sub-router"
    );
}

/// Routers the listener serves in plaintext by design. Every other router
/// under `src/web` belongs to the application.
const PLAINTEXT_ROUTER_SOURCES: &[&str] = &[
    "src/web/attestation_routes.rs",
    "src/web/health_routes.rs",
    "src/web/remote/relay.rs",
];

/// Middleware that refuses a request without the gateway's transport session
/// before its handler can run.
const TRANSPORT_BOUNDARY_MIDDLEWARE: &[&str] = &[
    "decrypt_request",
    "prepare_refresh_request",
    "prepare_platform_refresh_request",
];

const ROUTE_METHODS: &[&str] = &["get", "post", "put", "patch", "delete"];

/// Each handler on each application route carries its own transport-boundary
/// layer, so a router mounted in the wrong place still fails closed.
#[test]
fn every_application_route_enforces_the_transport_boundary() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut scan = RouteBoundaryScan::default();
    scan_route_boundaries(&manifest_dir.join("src/web"), manifest_dir, &mut scan);

    assert!(
        scan.findings.is_empty(),
        "application routes without a transport boundary on every handler:\n{}",
        scan.findings.join("\n")
    );
    // Guard the scan itself: an empty walk would pass vacuously.
    assert!(
        scan.handlers >= 100,
        "expected to scan the application's routes, found only {} handlers",
        scan.handlers
    );
}

#[test]
fn route_boundary_scanner_flags_unlayered_and_partially_layered_routes() {
    let source = r#"
fn router(state: S) -> Router {
    Router::new()
        .route("/covered", post(a).layer(from_fn_with_state(state.clone(), decrypt_request::<A>)))
        .route("/refresh", post(b).layer(from_fn(prepare_refresh_request)))
        .route("/bare", get(c))
        .route(
            "/half",
            get(d)
                .layer(from_fn_with_state(state.clone(), decrypt_request::<()>))
                .merge(post(e)),
        )
        .route("/chained", get(f).delete(g).layer(from_fn(decrypt_request::<()>)))
}

#[cfg(test)]
mod tests {
    fn test_router() -> Router {
        Router::new().route("/test-only", get(h))
    }
}
"#;
    let mut scan = RouteBoundaryScan::default();
    scan_route_boundary_source("example.rs", source, &mut scan);

    assert_eq!(scan.handlers, 7);
    assert_eq!(scan.findings.len(), 3, "{:?}", scan.findings);
    for route in ["/bare", "/half", "/chained"] {
        assert!(
            scan.findings.iter().any(|finding| finding.contains(route)),
            "{route} should be reported: {:?}",
            scan.findings
        );
    }
}

#[derive(Default)]
struct RouteBoundaryScan {
    handlers: usize,
    findings: Vec<String>,
}

fn scan_route_boundaries(path: &Path, manifest_dir: &Path, scan: &mut RouteBoundaryScan) {
    if path.is_dir() {
        for entry in fs::read_dir(path).expect("source directory should be readable") {
            let entry = entry.expect("source directory entry should be readable");
            scan_route_boundaries(&entry.path(), manifest_dir, scan);
        }
        return;
    }
    if path.extension().and_then(|extension| extension.to_str()) != Some("rs") {
        return;
    }
    // Out-of-line test modules (`tests.rs`, `*_tests.rs`) carry no `cfg(test)`
    // attribute of their own.
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("");
    if stem == "tests" || stem.ends_with("_tests") {
        return;
    }
    let relative_path = path
        .strip_prefix(manifest_dir)
        .unwrap_or(path)
        .display()
        .to_string();
    if PLAINTEXT_ROUTER_SOURCES.contains(&relative_path.as_str()) {
        return;
    }
    let contents = fs::read_to_string(path)
        .unwrap_or_else(|_| panic!("{} should be readable", path.display()));
    scan_route_boundary_source(&relative_path, &contents, scan);
}

fn scan_route_boundary_source(source_path: &str, source: &str, scan: &mut RouteBoundaryScan) {
    let syntax = syn::parse_file(source)
        .unwrap_or_else(|error| panic!("{source_path} should parse as Rust source: {error}"));
    let mut visitor = RouteBoundaryVisitor { source_path, scan };
    visitor.visit_file(&syntax);
}

fn is_test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("test")
            || (attr.path().is_ident("cfg")
                && attr
                    .parse_args::<syn::Ident>()
                    .is_ok_and(|ident| ident == "test"))
    })
}

fn last_path_ident(expr: &syn::Expr) -> Option<String> {
    match expr {
        syn::Expr::Path(path) => path
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string()),
        _ => None,
    }
}

/// `get(handler)`, optionally followed by layers, merges, or further methods.
fn is_method_router(expr: &syn::Expr) -> bool {
    match expr {
        syn::Expr::Call(call) => {
            last_path_ident(&call.func).is_some_and(|name| ROUTE_METHODS.contains(&name.as_str()))
        }
        syn::Expr::MethodCall(call) => is_method_router(&call.receiver),
        _ => false,
    }
}

struct RouteBoundaryVisitor<'a> {
    source_path: &'a str,
    scan: &'a mut RouteBoundaryScan,
}

impl<'ast> Visit<'ast> for RouteBoundaryVisitor<'_> {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if !is_test_only(&item.attrs) {
            visit::visit_item_mod(self, item);
        }
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if !is_test_only(&item.attrs) {
            visit::visit_item_fn(self, item);
        }
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if call.method == "route" && call.args.len() == 2 {
            let mut counter = RouteHandlerCounter::default();
            counter.visit_expr(&call.args[1]);
            self.scan.handlers += counter.handlers;
            if counter.handlers == 0 || counter.boundaries < counter.handlers {
                let route = match &call.args[0] {
                    syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(route),
                        ..
                    }) => route.value(),
                    _ => "<dynamic>".to_string(),
                };
                self.scan.findings.push(format!(
                    "{}: route {route} has {} handler(s) and {} transport boundary layer(s)",
                    self.source_path, counter.handlers, counter.boundaries
                ));
            }
        }
        visit::visit_expr_method_call(self, call);
    }
}

#[derive(Default)]
struct RouteHandlerCounter {
    handlers: usize,
    boundaries: usize,
}

impl<'ast> Visit<'ast> for RouteHandlerCounter {
    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if is_method_router(&syn::Expr::Call(call.clone())) {
            self.handlers += 1;
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if ROUTE_METHODS.contains(&call.method.to_string().as_str())
            && is_method_router(&call.receiver)
        {
            self.handlers += 1;
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        if path.path.segments.last().is_some_and(|segment| {
            TRANSPORT_BOUNDARY_MIDDLEWARE.contains(&segment.ident.to_string().as_str())
        }) {
            self.boundaries += 1;
        }
        visit::visit_expr_path(self, path);
    }
}

/// The listener serves the application only through the Transport V2 gateway.
/// A router that mounted an application route directly would hand a plaintext
/// HTTP caller a route whose handlers assume an authenticated, decrypted
/// envelope.
#[test]
fn application_routes_are_served_only_behind_the_transport_v2_gateway() {
    let main_contents =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/main.rs"))
            .expect("main source should be readable");

    let public_body = extract_function_body(&main_contents, "fn public_routes");
    for required_pattern in [
        "health_routes()",
        "attestation_routes::router(",
        "web::remote::relay::router(",
        "transport_v2_gateway.router()",
    ] {
        assert!(
            public_body.contains(required_pattern),
            "the listener's router must serve `{required_pattern}`"
        );
    }
    assert_eq!(
        public_body.matches(".merge(").count(),
        3,
        "the listener's router must serve exactly its four plaintext surfaces"
    );
    for forbidden_pattern in [
        "application_routes(",
        "transport_v2_application(",
        "native_handoff_routes(",
        "_routes(app_state",
    ] {
        assert!(
            !public_body.contains(forbidden_pattern),
            "the listener's router must not mount `{forbidden_pattern}` in plaintext"
        );
    }

    // The application is composed once, for the gateway, and nothing else
    // turns it into a served router.
    assert_eq!(
        main_contents.matches("application_routes(").count(),
        2,
        "application_routes must be defined once and used only by the gateway application"
    );
    let gateway_application_body =
        extract_function_body(&main_contents, "fn transport_v2_application");
    assert!(gateway_application_body.contains("application_routes(app_state.clone())"));
    assert_eq!(
        main_contents.matches("transport_v2_application(").count(),
        2,
        "the gateway application must be built once, for the gateway"
    );
    let main_body = extract_function_body(&main_contents, "async fn main");
    assert_patterns_in_order(
        main_body,
        &[
            "TransportV2Gateway::new(",
            "transport_v2_application(app_state.clone())",
            "let app = public_routes(app_state.clone(), &transport_v2_gateway)\n        .layer(cors)\n        .layer(from_fn(add_error_contract_header));",
            "axum::serve(listener, app.into_make_service())",
        ],
    );
    for forbidden_pattern in [".merge(", ".nest(", ".route(", ".fallback("] {
        assert!(
            !main_body.contains(forbidden_pattern),
            "main must serve public_routes as built, without `{forbidden_pattern}`"
        );
    }

    // Each plaintext router serves exactly the routes it is named for.
    for (path, signature, routes) in [
        (
            "src/web/health_routes.rs",
            "pub fn router",
            &["\"/health-check\""][..],
        ),
        (
            "src/web/attestation_routes.rs",
            "pub fn router",
            &["\"/attestation/:nonce\""][..],
        ),
        (
            "src/web/remote/relay.rs",
            "pub(crate) fn router",
            &["\"/v1/remote/relay-access\""][..],
        ),
        (
            "src/transport_v2/gateway.rs",
            "pub(crate) fn router",
            &["\"/v2/session\"", "\"/v2/request\"", "\"/v3/session\""][..],
        ),
    ] {
        let source = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(path))
            .expect("router source should be readable");
        let router_body = extract_function_body(&source, signature);
        assert_eq!(
            router_body.matches(".route(").count(),
            routes.len(),
            "{path} must serve exactly {routes:?}"
        );
        for route in routes {
            assert!(router_body.contains(route), "{path} must serve {route}");
        }
        for forbidden_pattern in [".merge(application", ".nest(", ".fallback("] {
            assert!(
                !router_body.contains(forbidden_pattern),
                "{path} must not widen its router with `{forbidden_pattern}`"
            );
        }
    }

    // The application's own boundary fails closed without the gateway's
    // session marker, and its authentication reads only envelope credentials.
    let middleware = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web/encryption_middleware.rs"),
    )
    .expect("encryption middleware source should be readable");
    let decrypt_body = extract_function_body(&middleware, "pub async fn decrypt_request");
    assert_patterns_in_order(
        decrypt_body,
        &[
            "request.extensions().get::<TransportSession>().is_none()",
            "return Err(ApiError::BadRequest);",
            "next.run(request)",
        ],
    );
    for (path, forbidden_pattern) in [
        ("src/jwt.rs", "header::AUTHORIZATION"),
        ("src/web/openai_auth.rs", "header::AUTHORIZATION"),
        ("src/web/encryption_middleware.rs", "x-session-id"),
    ] {
        let source = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(path))
            .expect("source should be readable");
        assert!(
            !source.contains(forbidden_pattern),
            "{path} must not read a plaintext `{forbidden_pattern}`"
        );
    }
}

#[test]
fn recovery_stepup_gates_before_seed_open_and_insert() {
    let protected_routes =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web/protected_routes.rs");
    let contents =
        fs::read_to_string(&protected_routes).expect("protected routes source should be readable");

    let enroll_body = extract_function_body(&contents, "pub async fn enroll_recovery(");
    let rotate_body = extract_function_body(&contents, "pub async fn rotate_recovery(");
    let disable_body = extract_function_body(&contents, "pub async fn disable_recovery(");

    for (name, body) in [
        ("enroll", enroll_body),
        ("rotate", rotate_body),
        ("disable", disable_body),
    ] {
        let user_guard = body
            .find("require_email_password_user(&user)?;")
            .expect("{name} must reject guest and OAuth-only users first");
        let passkey_guard = body
            .find("passkey_step_up_for_credential_change(")
            .expect("recovery management must enforce passkey step-up");
        assert!(user_guard < passkey_guard);
        let password_guard = body
            .find("require_current_password(&data, &user, current_password)")
            .expect("{name} must verify the current password before any seed or recovery work");
        assert!(
            user_guard < password_guard,
            "{name} must gate eligibility before password step-up"
        );
    }

    // The step-up must complete before any seed material is opened, and the
    // wrap must be sealed and verified before any database write.
    let enroll_password_guard = enroll_body
        .find("require_current_password(&data, &user, current_password)")
        .expect("enroll must verify the current password");
    let enroll_seed_open = enroll_body
        .find("seed_for_recovery_management(&data, &user, &auth_context)")
        .expect("enroll must open the enrolled seed through the signed auth context");
    let enroll_seal = enroll_body
        .find("new_recovery_seed_wrapping(")
        .expect("enroll must seal a recovery wrap");
    let enroll_insert = enroll_body
        .find("insert_recovery_wrap_if_absent")
        .expect("enroll must insert the recovery wrap");
    assert!(
        enroll_password_guard < enroll_seed_open,
        "enroll must verify the password before opening the seed"
    );
    assert!(
        enroll_seed_open < enroll_seal,
        "enroll must open the seed before sealing the recovery wrap"
    );
    assert!(
        enroll_seal < enroll_insert,
        "enroll must seal and verify the wrap before any database work"
    );

    let rotate_password_guard = rotate_body
        .find("require_current_password(&data, &user, current_password)")
        .expect("rotate must verify the current password");
    let rotate_seed_open = rotate_body
        .find("seed_for_recovery_management(&data, &user, &auth_context)")
        .expect("rotate must open the enrolled seed through the signed auth context");
    let rotate_seal = rotate_body
        .find("new_recovery_seed_wrapping(")
        .expect("rotate must seal a replacement wrap");
    let rotate_cas = rotate_body
        .find("replace_recovery_wrap_if_unchanged")
        .expect("rotate must CAS the replacement wrap");
    assert!(
        rotate_password_guard < rotate_seed_open,
        "rotate must verify the password before opening the seed"
    );
    assert!(
        rotate_seed_open < rotate_seal,
        "rotate must open the seed before sealing the replacement wrap"
    );
    assert!(
        rotate_seal < rotate_cas,
        "rotate must seal and verify the replacement before any database work"
    );

    // Disablement deletes through the idempotent helper only.
    assert!(
        disable_body.contains("delete_recovery_wrap_for_user(&user, proof)"),
        "disable must delete the wrap through the idempotent helper"
    );
}

#[test]
fn password_reset_v2_options_requires_shared_readonly_proof() {
    let login_routes = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web/login_routes.rs");
    let contents =
        fs::read_to_string(&login_routes).expect("login route source should be readable");

    let router_body = extract_function_body(&contents, "pub fn router");
    assert!(
        router_body.contains(".merge(password_reset_v2_router("),
        "the login router must merge the v2 options sub-router"
    );
    // The sub-router keeps its typed state; only the login router erases it.
    assert_patterns_in_order(
        router_body,
        &[
            ".merge(password_reset_v2_router(app_state.clone()))",
            ".with_state(app_state)",
        ],
    );

    let sub_router_body = extract_function_body(&contents, "fn password_reset_v2_router");
    assert!(
        sub_router_body.contains("\"/password-reset/v2/options\"")
            && sub_router_body.contains("decrypt_request::<PasswordResetV2OptionsRequest>"),
        "the options sub-router must wire the route with its encrypted-request layer"
    );
    assert!(
        !sub_router_body.contains(".with_state("),
        "the options sub-router must keep its typed state until the login router erases it"
    );
    assert_patterns_in_order(
        sub_router_body,
        &[
            "post(password_reset_v2_options)",
            "decrypt_request::<PasswordResetV2OptionsRequest>",
        ],
    );

    let handler_body = extract_function_body(&contents, "pub async fn password_reset_v2_options");
    let proof_index = handler_body
        .find("verify_password_reset_proof(")
        .expect("the v2 options handler must reuse the shared proof verification");
    let reveal_index = handler_body
        .find("recovery_wrap_exists")
        .expect("the v2 options handler must reveal recovery enrollment");
    assert!(
        proof_index < reveal_index,
        "the v2 options handler must reveal recovery enrollment only after the proof"
    );

    // The options route is read-only: no reset consumption, no destructive
    // work, and no recovery mutation. It may only disclose after verification.
    for forbidden_pattern in [
        "mark_as_reset",
        "is_reset",
        "complete_destructive_password_reset",
        "complete_preserving_password_reset",
        "delete_recovery_wrap_for_user",
        "insert_recovery_wrap_if_absent",
        "replace_recovery_wrap_if_unchanged",
        "create_password_reset_request",
        "diesel::update",
    ] {
        assert!(
            !handler_body.contains(forbidden_pattern),
            "the v2 options route is read-only and must not mutate reset or recovery state via `{forbidden_pattern}`"
        );
    }

    // Proof logic is shared with the legacy confirm route so the two reset
    // flows cannot drift apart, and the application router must merge the
    // login router that carries the v2 options route.
    let main_contents =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/main.rs"))
            .expect("main source should be readable");
    let confirm_body = extract_function_body(&main_contents, "async fn confirm_password_reset");
    assert!(
        confirm_body.contains("self.verify_password_reset_proof("),
        "the legacy confirm route must reuse the shared proof verification"
    );
    assert!(
        main_contents.contains(".merge(login_routes(app_state.clone()))"),
        "application routes must merge the login router"
    );
}

#[test]
fn password_reset_v2_complete_requires_guarded_completion() {
    let login_routes = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web/login_routes.rs");
    let contents =
        fs::read_to_string(&login_routes).expect("login route source should be readable");

    let router_body = extract_function_body(&contents, "pub fn router");
    assert!(
        router_body.contains(".merge(password_reset_v2_router("),
        "the login router must merge the v2 reset sub-router carrying the completion route"
    );

    let sub_router_body = extract_function_body(&contents, "fn password_reset_v2_router");
    assert!(
        sub_router_body.contains("\"/password-reset/v2/complete\"")
            && sub_router_body.contains("decrypt_request::<CompletePasswordResetV2Request>"),
        "the completion sub-router must wire the route with its encrypted-request layer"
    );
    assert_patterns_in_order(
        sub_router_body,
        &[
            "post(password_reset_v2_complete)",
            "decrypt_request::<CompletePasswordResetV2Request>",
        ],
    );

    let handler_body = extract_function_body(&contents, "pub async fn password_reset_v2_complete");
    let acknowledge_index = handler_body
        .find("acknowledge_data_loss")
        .expect("the completion handler must gate destructive reset on an explicit acknowledgment");
    let project_index = handler_body
        .find("get_org_project_by_client_id")
        .expect("the completion handler must scope the proof to a project");
    let proof_index = handler_body
        .find("verify_password_reset_proof(")
        .expect("the completion handler must reuse the shared proof verification");
    assert!(
        acknowledge_index < project_index,
        "the completion handler must require the destructive acknowledgment before any account lookup"
    );
    assert!(
        project_index < proof_index,
        "the completion handler must verify the reset proof before any completion work"
    );

    // Destructive completion reuses the legacy destructive reset path
    // unchanged; preserving completion flows through the dedicated
    // seed-preserving orchestration. Tokens are issued only after either
    // path succeeds.
    let destructive_index = handler_body
        .find("data.confirm_password_reset(")
        .expect("destructive completion must reuse the legacy destructive reset path");
    let preserving_index = handler_body
        .find("complete_preserving_password_reset_v2(")
        .expect("preserving completion must use the seed-preserving orchestration");
    assert!(
        proof_index < destructive_index && proof_index < preserving_index,
        "both completion modes must run after the shared proof verification"
    );
    let tokens_index = handler_body
        .find("issue_durable_user_tokens(")
        .expect("the completion handler must issue durable tokens after completion");
    assert!(
        destructive_index < tokens_index && preserving_index < tokens_index,
        "tokens must be issued only after a completion mode succeeds"
    );

    // Seed-preserving orchestration order: parse before any database work,
    // open through the shared seed-wrap envelope, consume only on AEAD
    // failure, validate the seed, seal and verify the replacement password
    // wrap before the transaction, and verify after commit.
    let main_contents =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/main.rs"))
            .expect("main source should be readable");
    let preserving_body = extract_function_body(
        &main_contents,
        "async fn complete_preserving_password_reset_v2",
    );
    let parse_index = preserving_body
        .find("RecoveryCode::parse(")
        .expect("preserving completion must parse the recovery code");
    let wrap_index = preserving_body
        .find("get_recovery_wrap(user.uuid)")
        .expect("preserving completion must load the enrolled wrap");
    let binding_index = preserving_body
        .find("compute_recovery_auth_binding(")
        .expect("preserving completion must derive the recovery auth binding");
    let open_index = preserving_body
        .find("decrypt_seed_v1(")
        .expect("preserving completion must open the wrap through decrypt_seed_v1");
    let consume_index = preserving_body
        .find("consume_selected_password_reset_request")
        .expect("a well-formed code that fails AEAD must consume the selected request");
    let mnemonic_index = preserving_body
        .find("plaintext_user_seed_to_mnemonic(")
        .expect("preserving completion must validate the opened seed");
    let seal_index = preserving_body
        .find("new_password_seed_wrapping_for_user(")
        .expect("preserving completion must seal the replacement password wrap");
    let commit_index = preserving_body
        .find("complete_preserving_password_reset(")
        .expect("preserving completion must run the guarded transaction");
    let post_verify_index = preserving_body
        .find("verify_seed_wrap_for_auth_context")
        .expect("preserving completion must verify the new credential after commit");
    assert!(
        parse_index < wrap_index,
        "a malformed code must be rejected before any database work"
    );
    assert!(wrap_index < binding_index && binding_index < open_index);
    assert!(
        open_index < consume_index,
        "only an opened wrap that fails AEAD may consume the selected request"
    );
    assert!(
        open_index < mnemonic_index,
        "the opened seed must be validated before any mutation"
    );
    assert!(
        mnemonic_index < seal_index && seal_index < commit_index,
        "the replacement wrap must be sealed and verified before the transaction"
    );
    assert!(
        commit_index < post_verify_index,
        "the new credential must be verified after the transaction commits"
    );

    // The preserving transaction locks the user row first, rechecks the
    // unchanged predicates, and only then mutates credentials.
    let db_contents = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/db.rs"))
        .expect("DB source should be readable");
    let implementation_start = db_contents
        .rfind("fn complete_preserving_password_reset")
        .expect("preserving reset implementation signature should exist");
    let db_body = extract_function_body(
        &db_contents[implementation_start..],
        "fn complete_preserving_password_reset",
    );
    assert_patterns_in_order(
        db_body,
        &[
            "users::table",
            "for_update()",
            "password_reset_requests::id.eq(reset_request.id)",
            "password_reset_requests::hashed_secret",
            "password_reset_requests::is_reset.eq(false)",
            "clock_timestamp()",
            "if consumed_reset_count != 1",
            "DBError::PasswordResetRequestNotFound",
            "password_reset_requests::id.ne(reset_request.id)",
            "UserSeedWrapping::get_recovery_for_user(conn, user.uuid)",
            "current.id == recovery_wrap.id",
            "current.seed_enc == recovery_wrap.seed_enc",
            "DBError::StaleCredentialState",
            "users::password_enc.eq(Some(new_password_enc))",
            "CredentialKind::Password.as_str()",
            "new_wrapping.insert(conn)",
        ],
    );
    assert!(
        !db_body.contains("diesel::delete(user_seed_wrappings::table"),
        "preserving reset must not delete every seed wrap; only the password credential is replaced"
    );

    // The standalone consume helper keeps the same guarded predicate so the
    // AEAD-failure path cannot consume a request that already moved on.
    let consume_start = db_contents
        .rfind("fn consume_selected_password_reset_request")
        .expect("guarded consume implementation signature should exist");
    let consume_body = extract_function_body(
        &db_contents[consume_start..],
        "fn consume_selected_password_reset_request",
    );
    for required_pattern in [
        "password_reset_requests::id.eq(request.id)",
        "password_reset_requests::user_id.eq(user.uuid)",
        "password_reset_requests::hashed_secret",
        "password_reset_requests::is_reset.eq(false)",
        "clock_timestamp()",
        "if consumed_count != 1",
        "DBError::PasswordResetRequestNotFound",
    ] {
        assert!(
            consume_body.contains(required_pattern),
            "the guarded consume helper must contain `{required_pattern}`"
        );
    }
}

#[test]
fn legacy_password_reset_confirm_rejects_recovery_code_before_any_lookup() {
    let login_routes = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web/login_routes.rs");
    let contents =
        fs::read_to_string(&login_routes).expect("login route source should be readable");

    // The legacy confirm payload carries a presence-aware `recovery_code`
    // marker: the old-client shape (field absent) keeps deserializing, and
    // every present form — a value, an empty string, or an explicit `null` —
    // stays observable for the handler guard.
    let payload_body = extract_function_body(&contents, "pub struct PasswordResetConfirmPayload");
    assert!(
        payload_body.contains(
            "#[serde(default, deserialize_with = \"deserialize_recovery_code_presence\")]"
        ) && payload_body.contains("recovery_code: Option<Option<String>>"),
        "the legacy confirm payload must carry the presence-aware recovery_code field"
    );
    let deserializer_body =
        extract_function_body(&contents, "fn deserialize_recovery_code_presence");
    assert!(
        deserializer_body.contains("Option::<String>::deserialize(deserializer).map(Some)"),
        "the recovery_code deserializer must preserve field presence, including an explicit null"
    );

    // The guard must be the first statement of the legacy confirm handler:
    // recovery material is rejected before project, user, reset-request, or
    // recovery lookup.
    let handler_body = extract_function_body(&contents, "pub async fn password_reset_confirm");
    let guard_index = handler_body
        .find("if payload.recovery_code.is_some()")
        .expect("the legacy confirm handler must reject any recovery_code presence");
    let db_index = handler_body
        .find("data.db")
        .expect("the legacy confirm handler must reach the database only after the guard");
    assert!(
        guard_index < db_index,
        "the legacy confirm handler must reject recovery_code before any database lookup"
    );

    // The legacy endpoint stays purely destructive: it must not parse,
    // inspect, or mutate recovery state, and it must keep reusing the
    // unchanged destructive completion.
    for forbidden_pattern in [
        "RecoveryCode::",
        "get_recovery_wrap",
        "recovery_wrap_exists",
        "compute_recovery_auth_binding",
        "decrypt_seed_v1",
        "complete_preserving_password_reset",
        "insert_recovery_wrap_if_absent",
        "replace_recovery_wrap_if_unchanged",
        "delete_recovery_wrap_for_user",
    ] {
        assert!(
            !handler_body.contains(forbidden_pattern),
            "the legacy destructive reset must not touch recovery material via `{forbidden_pattern}`"
        );
    }
    assert!(
        handler_body.contains("data.confirm_password_reset("),
        "the legacy confirm handler must keep routing through the unchanged destructive completion"
    );
}

#[test]
fn managed_host_audiences_are_reserved_and_isolated_from_auth_context() {
    let jwt_source = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/jwt.rs"))
        .expect("JWT source should be readable");

    for aud in [
        crate::jwt::TRANSPORT_V2_MANAGED_HOST_ACCESS,
        crate::jwt::TRANSPORT_V2_MANAGED_HOST_REFRESH,
        crate::jwt::TRANSPORT_V2_MANAGED_HOST_HANDOFF,
    ] {
        assert!(
            aud.len() > 50,
            "managed-host audience `{aud}` must exceed the 50-byte third-party audience cap"
        );
        assert!(
            crate::jwt::TokenType::validate_third_party_audience(aud).is_err(),
            "managed-host audience `{aud}` must be rejected as a third-party audience"
        );
    }

    let host_auth_body = extract_function_body(
        &jwt_source,
        "pub(crate) async fn authenticate_managed_host_access_token",
    );
    assert!(
        host_auth_body.contains("claims.token_format.is_some()")
            && host_auth_body.contains("claims.auth_method.is_some()")
            && host_auth_body.contains("claims.auth_binding.is_some()"),
        "managed-host access authentication must reject any token carrying user AuthContext fields"
    );
    assert!(
        !host_auth_body.contains("AuthContext::")
            && !host_auth_body.contains("insert(auth_context)"),
        "managed-host access authentication must never construct or return AuthContext"
    );

    let dual_mw_body = extract_function_body(
        &jwt_source,
        "pub async fn validate_user_or_managed_host_jwt",
    );
    let managed_arm_start = dual_mw_body
        .find("TRANSPORT_V2_MANAGED_HOST_ACCESS =>")
        .expect("dual middleware must handle TRANSPORT_V2_MANAGED_HOST_ACCESS");
    let managed_arm = &dual_mw_body[managed_arm_start..];
    assert!(
        !managed_arm.contains("insert(auth_context)"),
        "managed-host middleware branch must never insert AuthContext"
    );
}

#[test]
fn managed_host_route_denials_and_password_revocation_invariants() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let main_contents =
        fs::read_to_string(manifest_dir.join("src/main.rs")).expect("main should be readable");
    let app_routes = extract_function_body(&main_contents, "fn application_routes");

    // POST /v1/systemone must explicitly reject ManagedWorkHost.
    let system_one_pos = app_routes
        .find("system_one_routes(")
        .expect("system_one_routes must be mounted");
    let responses_pos = app_routes
        .find("responses_routes(")
        .expect("responses_routes must follow system_one_routes");
    let system_one_block = &app_routes[system_one_pos..responses_pos];
    assert!(
        system_one_block.contains("reject_managed_work_host"),
        "POST /v1/systemone must strictly reject ManagedWorkHost via reject_managed_work_host"
    );

    // POST /v1/remote/admissions must remain behind user-only validate_jwt + require_internal.
    let remote_user_pos = app_routes
        .find("web::remote::user_only_router(")
        .expect("user-only remote router must be mounted");
    let host_safe_protected_pos = app_routes
        .find("protected_host_safe_routes(")
        .expect("host-safe protected router must be mounted");
    let user_only_block = &app_routes[..host_safe_protected_pos];
    let passkey_routes_pos = app_routes
        .find("passkey_routes(")
        .expect("passkey_routes must be mounted");
    assert!(
        passkey_routes_pos < host_safe_protected_pos && user_only_block.contains("validate_jwt"),
        "/protected/passkeys/* must remain strictly behind user-only validate_jwt, never host_safe_router"
    );
    assert!(
        remote_user_pos < host_safe_protected_pos
            && user_only_block.contains("validate_jwt")
            && user_only_block.contains("require_internal"),
        "POST /v1/remote/admissions must remain behind user-only validate_jwt and require_internal"
    );

    // Host-safe GET /protected/user must not be gated behind require_internal.
    let remote_host_pos = app_routes
        .find("web::remote::host_safe_router(")
        .expect("host-safe remote router must be mounted");
    let protected_host_block = &app_routes[host_safe_protected_pos..remote_host_pos];
    assert!(
        !protected_host_block.contains("require_internal"),
        "GET /protected/user must not add require_internal"
    );

    // All /v1/sessions* and /v1/managed-hosts* routes must stay behind user-only validate_jwt.
    let managed_host_routes =
        fs::read_to_string(manifest_dir.join("src/web/managed_host_routes.rs"))
            .expect("managed_host_routes.rs should be readable");
    let mh_router_body = extract_function_body(&managed_host_routes, "pub(crate) fn router");
    let guest_auth_pos = mh_router_body
        .find("let guest_auth =")
        .expect("managed_host_routes::router must separate user_only and guest_auth");
    let mh_user_only = &mh_router_body[..guest_auth_pos];
    let mh_guest_auth = &mh_router_body[guest_auth_pos..];
    assert!(
        mh_user_only.contains("validate_jwt"),
        "managed_host_routes user_only router must be gated behind user-only validate_jwt"
    );
    for user_only_route in [
        "/auth/managed-host/grant",
        "/v1/managed-hosts",
        "/v1/managed-hosts/:session_id/revoke",
        "/v1/sessions",
        "/v1/sessions/:session_id/revoke",
        "/v1/sessions/revoke-others",
    ] {
        assert!(
            mh_user_only.contains(user_only_route) && !mh_guest_auth.contains(user_only_route),
            "`{user_only_route}` must be mounted strictly inside user_only behind validate_jwt"
        );
    }

    // GET /v1/remote/devices must stay user-only behind validate_jwt, while
    // openai_auth.rs must fail closed on unknown paths.
    let remote_source = fs::read_to_string(manifest_dir.join("src/web/remote/mod.rs"))
        .expect("remote/mod.rs should be readable");
    let remote_host_router =
        extract_function_body(&remote_source, "pub(crate) fn host_safe_router");
    let merge_pos = remote_host_router
        .find(".merge(")
        .expect("host_safe_router must split GET and POST on /v1/remote/devices");
    assert!(
        remote_host_router[..merge_pos].contains("validate_jwt"),
        "GET /v1/remote/devices must be gated behind user-only validate_jwt"
    );

    let openai_auth_source = fs::read_to_string(manifest_dir.join("src/web/openai_auth.rs"))
        .expect("openai_auth.rs should be readable");
    let openai_auth_body =
        extract_function_body(&openai_auth_source, "pub async fn validate_openai_auth");
    assert!(
        openai_auth_body.contains("\"/v1/chat/completions\"")
            && openai_auth_body.contains("_ => return ApiError::InvalidJwt.into_response()"),
        "validate_openai_auth must enforce an explicit fail-closed path allowlist for managed hosts"
    );

    // Each password-mutation transaction must revoke durable sessions atomically.
    let db_contents =
        fs::read_to_string(manifest_dir.join("src/db.rs")).expect("db.rs should be readable");
    for (fn_sig, revocation) in [
        (
            "fn update_user_password_and_seed_wrap(",
            "revoke_all_for_user_in_tx",
        ),
        (
            "fn complete_destructive_password_reset(",
            "revoke_all_for_user_in_tx",
        ),
        (
            "fn complete_preserving_password_reset(",
            "revoke_all_active_sessions_with_reason_in_tx",
        ),
        (
            "fn change_passkey_password(",
            "revoke_all_active_sessions_with_reason_in_tx",
        ),
    ] {
        let start = db_contents
            .rfind(fn_sig)
            .unwrap_or_else(|| panic!("expected implementation of `{fn_sig}`"));
        let body = extract_function_body(&db_contents[start..], fn_sig);
        assert!(
            body.contains(&format!("AuthSessionRow::{revocation}(")),
            "`{fn_sig}` must atomically revoke durable auth_sessions inside its transaction"
        );
    }
}

#[test]
fn auth_email_and_stepup_hardening_invariants() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let main_source =
        fs::read_to_string(manifest_dir.join("src/main.rs")).expect("main.rs should be readable");
    let login_source = fs::read_to_string(manifest_dir.join("src/web/login_routes.rs"))
        .expect("login_routes.rs should be readable");
    let protected_source = fs::read_to_string(manifest_dir.join("src/web/protected_routes.rs"))
        .expect("protected_routes.rs should be readable");

    // Password hashing must run via spawn_blocking, not synchronously on Tokio workers.
    for fn_sig in [
        "async fn register_user(",
        "async fn encrypt_user_password_verifier(",
        "pub async fn update_platform_user_password(",
    ] {
        let body = extract_function_body(&main_source, fn_sig);
        assert!(
            body.contains("spawn_blocking") && body.contains("generate_hash("),
            "`{fn_sig}` must offload password hashing to spawn_blocking"
        );
    }

    // Registration normalizes emails and enforces per-session and per-email limits.
    let register_body = extract_function_body(&login_source, "pub async fn register(");
    assert_patterns_in_order(
        register_body,
        &[
            "validate_password(&creds.password)?;",
            "normalize_signup_email(",
            "register_session",
            "register_email",
            "data.register_user(creds.clone()).await",
        ],
    );

    // The shared login resolver atomically reserves a login_attempt slot
    // before any DB lookup, runs dummy password verification for
    // missing/OAuth accounts, and preserves the exact legacy whitespace
    // lookup before the trimmed fallback. Both login routes resolve through
    // it so their account-lookup behavior cannot drift apart.
    let resolver_body = extract_function_body(&login_source, "async fn resolve_login_account");
    assert!(
        resolver_body.contains("dummy_reject(creds.password.clone(), reservation).await"),
        "the login resolver must reject unknown accounts through the dummy-password path"
    );
    assert_patterns_in_order(
        resolver_body,
        &[
            "login_attempt.reserve(login_key)?;",
            "get_user_by_email(raw_email.clone(), project_id)",
            "get_user_by_email(trimmed.to_string(), project_id)",
            "user.password_enc.is_none()",
        ],
    );
    // The shared reject path runs the dummy hash so a missing or OAuth-only
    // account is indistinguishable from a wrong password, and only
    // infrastructure failures refund the reserved slot.
    let dummy_reject_body = extract_function_body(&login_source, "async fn dummy_reject");
    assert!(
        dummy_reject_body.contains("verify_dummy_password("),
        "the dummy reject path must run dummy password verification"
    );
    assert_patterns_in_order(
        dummy_reject_body,
        &[
            "verify_dummy_password(password).await",
            "reservation.release();",
        ],
    );
    for fn_sig in ["async fn login_internal(", "async fn login_v2_internal("] {
        let body = extract_function_body(&login_source, fn_sig);
        assert_patterns_in_order(
            body,
            &[
                "resolve_login_account(&data, &creds, project.id).await?;",
                "reservation.release();",
            ],
        );
    }

    // Protected email, step-up, recovery, and API-key creation routes enforce limits.
    assert!(extract_function_body(
        &protected_source,
        "pub async fn request_new_verification_code("
    )
    .contains("verification_email.check(user.uuid)?;"));
    assert!(
        extract_function_body(&protected_source, "pub async fn initiate_account_deletion(")
            .contains("account_deletion_request.check(user.uuid)?;")
    );
    assert_patterns_in_order(
        extract_function_body(&protected_source, "pub async fn confirm_account_deletion("),
        &[
            "if user.is_guest()",
            "account_deletion_confirm.check(user.uuid)?;",
        ],
    );
    let create_api_key_body =
        extract_function_body(&protected_source, "pub async fn create_api_key(");
    assert_patterns_in_order(
        create_api_key_body,
        &[
            "require_verified_user(&data, &user)?;",
            "api_key_create.check(user.uuid)?;",
            "generate_random_enclave",
            "LimitExceeded",
        ],
    );
    let current_password =
        extract_function_body(&protected_source, "async fn require_current_password(");
    assert_patterns_in_order(
        current_password,
        &[
            "password_stepup.reserve(user.uuid)?;",
            ".authenticate_user(",
            "reservation.release();",
        ],
    );
    for fn_sig in [
        "pub async fn enroll_recovery(",
        "pub async fn rotate_recovery(",
        "pub async fn disable_recovery(",
    ] {
        let body = extract_function_body(&protected_source, fn_sig);
        assert_patterns_in_order(
            body,
            &[
                "recovery_management",
                "check_available(user.uuid)?;",
                "require_current_password(",
                "recovery_management.check(user.uuid)?;",
            ],
        );
    }
}

#[test]
fn storage_and_upstream_oom_bounds_invariants() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let conversations_source =
        fs::read_to_string(manifest_dir.join("src/web/responses/conversations.rs"))
            .expect("conversations.rs should be readable");
    let instructions_source =
        fs::read_to_string(manifest_dir.join("src/web/responses/instructions.rs"))
            .expect("instructions.rs should be readable");
    let projects_source =
        fs::read_to_string(manifest_dir.join("src/web/responses/conversation_projects.rs"))
            .expect("conversation_projects.rs should be readable");
    let handlers_source = fs::read_to_string(manifest_dir.join("src/web/responses/handlers.rs"))
        .expect("handlers.rs should be readable");
    let openai_source = fs::read_to_string(manifest_dir.join("src/web/openai.rs"))
        .expect("openai.rs should be readable");
    let system_one_source = fs::read_to_string(manifest_dir.join("src/web/system_one.rs"))
        .expect("system_one.rs should be readable");

    // H-15: storage routers apply storage_crud rate limiting, pass SQL-level
    // byte budgets, and offload count_tokens to spawn_blocking.
    for (name, src, budget_const) in [
        (
            "conversations.rs",
            &conversations_source,
            "MAX_LIST_RESPONSE_BYTES",
        ),
        (
            "instructions.rs",
            &instructions_source,
            "MAX_INSTRUCTIONS_LIST_BYTES",
        ),
        (
            "conversation_projects.rs",
            &projects_source,
            "MAX_LIST_RESPONSE_BYTES",
        ),
    ] {
        let router_body = extract_function_body(src, "pub fn router(");
        assert!(
            router_body.contains("storage_crud"),
            "{name} router must mount the storage_crud rate limiter"
        );
        assert!(
            src.contains(budget_const),
            "{name} must pass {budget_const} to bound list page bytes in SQL"
        );
    }
    assert!(instructions_source.contains("spawn_blocking(move || count_tokens("));
    assert!(projects_source.contains("spawn_blocking(move || count_tokens("));

    // M-13 & M-17: Responses handlers bound request/tool-call memory, rate-limit
    // /v1/responses/:id* routes, and wait on quiescence instead of 20ms DB polling.
    let responses_router = extract_function_body(&handlers_source, "pub fn router(");
    assert!(responses_router.contains("responses_read"));
    let cancel_body = extract_function_body(&handlers_source, "async fn cancel_response(");
    assert!(cancel_body.contains("execution.wait_for_quiescence()"));
    assert!(!cancel_body.contains("tokio::time::sleep("));
    let tool_calls_body = extract_function_body(&handlers_source, "fn append_streamed_tool_calls(");
    assert!(tool_calls_body.contains("if index != 0"));
    assert!(!tool_calls_body.contains("while tool_calls.len() <= index"));

    // M-14: upstream provider reads and default SSE frames are bounded.
    assert!(openai_source.contains("MAX_DEFAULT_SSE_FRAME_BYTES"));
    assert!(openai_source.contains("bytes_limited(MAX_MODELS_RESPONSE_BYTES)"));
    assert!(openai_source.contains("bytes_limited(MAX_EMBEDDINGS_RESPONSE_BYTES)"));
    assert!(system_one_source.contains("bytes_limited(MAX_SYSTEM_ONE_RESPONSE_BYTES)"));
    assert!(system_one_source.contains("bytes_limited(MAX_SYSTEM_ONE_CALIBRATION_RESPONSE_BYTES)"));
}

#[test]
fn enclave_entropy_hardening_invariants() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let encrypt_source = fs::read_to_string(manifest_dir.join("src/encrypt.rs"))
        .expect("encrypt.rs should be readable");
    let jwt_source =
        fs::read_to_string(manifest_dir.join("src/jwt.rs")).expect("jwt.rs should be readable");
    let main_source =
        fs::read_to_string(manifest_dir.join("src/main.rs")).expect("main.rs should be readable");

    // H-12: request-path entropy generation never panics via `.expect(` and
    // never spawns per-request `kmstool_enclave_cli` subprocesses.
    let gen_random_body =
        extract_function_body(&encrypt_source, "pub async fn generate_random_enclave<");
    assert!(!gen_random_body.contains(".expect("));
    assert!(!gen_random_body.contains("kmstool_enclave_cli"));
    assert!(!gen_random_body.contains("generate_random_bytes_from_enclave"));

    let gen_jwt_body = extract_function_body(&jwt_source, "pub async fn generate_jwt_secret(");
    assert!(!gen_jwt_body.contains(".expect("));
    assert!(!gen_jwt_body.contains("generate_random_bytes_from_enclave"));

    // Boot-time KMS helper enforces concurrency, timeout, and kill_on_drop.
    let kmstool_genrandom_body = extract_function_body(
        &encrypt_source,
        "pub async fn generate_random_bytes_from_enclave(",
    );
    assert!(kmstool_genrandom_body.contains("KMSTOOL_GENRANDOM_SEMAPHORE"));
    assert!(kmstool_genrandom_body.contains("tokio::time::timeout_at("));
    assert!(kmstool_genrandom_body.contains(".kill_on_drop(true)"));

    // Non-local boot performs mandatory NSM seeding and one-shot KMS mixing.
    assert!(main_source.contains("init_enclave_rng_from_nsm()"));
    assert!(main_source.contains("seed_enclave_rng_from_kms("));
}

#[test]
fn sqs_and_aws_credentials_resilience_invariants() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let aws_creds_source = fs::read_to_string(manifest_dir.join("src/aws_credentials.rs"))
        .expect("aws_credentials.rs should be readable");
    let sqs_source =
        fs::read_to_string(manifest_dir.join("src/sqs.rs")).expect("sqs.rs should be readable");

    // M-18: vsock credential fetches run off Tokio async worker threads with an explicit timeout.
    let vsock_fetch_body =
        extract_function_body(&aws_creds_source, "async fn fetch_credentials_from_vsock(");
    assert!(vsock_fetch_body.contains("tokio::task::spawn_blocking("));
    assert!(vsock_fetch_body.contains("tokio::time::timeout_at("));
    assert!(vsock_fetch_body.contains("VSOCK_FETCH_SEMAPHORE"));

    // M-18: SQS uses per-attempt dynamic credentials, explicit TimeoutConfig, bounded
    // pending/in-flight semaphores, and auth-error credential refresh without a 5h client cache.
    assert!(sqs_source.contains("resolve_enclave_credentials"));
    assert!(sqs_source.contains("TimeoutConfig::builder()"));
    assert!(sqs_source.contains("MAX_PENDING_SQS_EVENTS"));
    assert!(sqs_source.contains("MAX_IN_FLIGHT_SQS_SENDS"));
    assert!(sqs_source.contains("invalidate_credentials_on_auth_error"));
    assert!(!sqs_source.contains("CLIENT_MAX_AGE"));
}

#[test]
fn passkey_routes_are_user_only_and_absent_from_the_host_safe_router() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let main_contents =
        fs::read_to_string(manifest_dir.join("src/main.rs")).expect("main should be readable");
    let app_routes = extract_function_body(&main_contents, "fn application_routes");

    // passkey_routes merges into the user-only block, ahead of the shared
    // validate_jwt layer and ahead of every host-safe merge, so a
    // managed_work_host token can never reach a passkey route.
    let passkey_pos = app_routes
        .find("passkey_routes(app_state.clone())")
        .expect("passkey_routes must be mounted in application_routes");
    let jwt_layer_pos = app_routes
        .find(".route_layer(from_fn_with_state(app_state.clone(), validate_jwt))")
        .expect("application_routes must apply the user-only JWT layer");
    let host_safe_pos = app_routes
        .find("protected_host_safe_routes(app_state.clone())")
        .expect("the host-safe protected router must be mounted");
    assert!(
        passkey_pos < jwt_layer_pos && passkey_pos < host_safe_pos,
        "/protected/passkeys/* must sit strictly inside the user-only validate_jwt block"
    );

    // The host-safe protected router must not mount any passkey surface.
    let protected_contents = fs::read_to_string(manifest_dir.join("src/web/protected_routes.rs"))
        .expect("protected routes source should be readable");
    let host_safe_body = extract_function_body(&protected_contents, "pub fn host_safe_router");
    assert!(
        !host_safe_body.contains("passkey"),
        "host_safe_router must never mount /protected/passkeys/* routes"
    );

    // The passkey router wires exactly the ceremony surfaces, each behind
    // its encrypted-request transport layer (the boundary scan enforces the
    // layer itself; this pins the route inventory in one place).
    let passkey_contents = fs::read_to_string(manifest_dir.join("src/web/passkey_routes.rs"))
        .expect("passkey routes source should be readable");
    let passkey_router = extract_function_body(&passkey_contents, "pub fn router");
    for route in [
        "\"/protected/passkeys\"",
        "\"/protected/passkeys/step-up/start\"",
        "\"/protected/passkeys/step-up/finish\"",
        "\"/protected/passkeys/register/start\"",
        "\"/protected/passkeys/register/finish\"",
        "\"/protected/passkeys/:id\"",
    ] {
        assert!(
            passkey_router.contains(route),
            "the passkey router must wire {route}"
        );
    }
    assert_eq!(
        passkey_router.matches(".route(").count(),
        7,
        "the passkey router must serve exactly its ceremony routes (list, step-up start/finish, register start/finish, rename, delete)"
    );
    assert!(
        passkey_router.contains(".route_layer(from_fn(require_durable_user_session))"),
        "the passkey router must enforce a live durable user session across all 7 routes"
    );
}

#[test]
fn passkey_secret_structs_wrap_verifiers_in_zeroizing() {
    for borrowed_type in BORROWED_VERIFIER_TYPES {
        assert!(
            REDACTED_DEBUG_TYPES.contains(borrowed_type),
            "borrowed verifier view `{borrowed_type}` must also be listed in REDACTED_DEBUG_TYPES"
        );
    }

    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut findings = Vec::new();

    for root in LOG_SCAN_ROOTS {
        collect_source_findings_in_path(
            &manifest_dir.join(root),
            manifest_dir,
            collect_verifier_zeroizing_findings,
            &mut findings,
        );
    }

    assert!(
        findings.is_empty(),
        "password verifiers must be Zeroizing-wrapped (or audited borrowed views without derived Debug):\n{}",
        findings.join("\n")
    );
}

#[test]
fn verifier_zeroizing_scanner_flags_unwrapped_owned_and_borrowed_verifiers() {
    let source = r#"
struct PlainOwned {
    verified_password_verifier: String,
}

#[derive(Debug)]
struct DerivedZeroizing {
    verified_password_verifier: Zeroizing<String>,
}

struct UnlistedBorrowed<'a> {
    decrypted_password_verifier: &'a str,
}

#[derive(Debug)]
struct PasswordPasskeyFacts<'a> {
    decrypted_password_verifier: &'a str,
}

enum UnlistedBorrowedEnum<'a> {
    Case { new_verifier: &'a str },
}

#[derive(Debug)]
enum RecoveryResetWrapping<'a> {
    PreservePasskeys { new_verifier: &'a str },
}

struct CleanOwned {
    verified_password_verifier: zeroize::Zeroizing<String>,
    apple_jwt_verifier: Arc<AppleJwtVerifier>,
}

struct CleanBorrowedFacts<'a> {
    unrelated_field: &'a str,
}

mod clean_views {
    struct PasswordPasskeyFacts<'a> {
        decrypted_password_verifier: &'a str,
    }

    enum RecoveryResetWrapping<'a> {
        PreservePasskeys { new_verifier: &'a str },
    }
}
"#;

    let findings = collect_verifier_zeroizing_findings("example.rs", source);

    assert_eq!(findings.len(), 6, "unexpected findings: {findings:#?}");
    for expected in [
        "PlainOwned::verified_password_verifier",
        "DerivedZeroizing::verified_password_verifier",
        "UnlistedBorrowed::decrypted_password_verifier",
        "PasswordPasskeyFacts::decrypted_password_verifier",
        "UnlistedBorrowedEnum::new_verifier",
        "RecoveryResetWrapping::new_verifier",
    ] {
        assert!(
            findings.iter().any(|finding| finding.contains(expected)),
            "expected finding for `{expected}`, got:\n{}",
            findings.join("\n")
        );
    }
}

fn collect_verifier_zeroizing_findings(source_path: &str, source: &str) -> Vec<String> {
    let syntax = syn::parse_file(source)
        .unwrap_or_else(|error| panic!("{source_path} should parse as Rust source: {error}"));
    let mut visitor = VerifierZeroizingVisitor {
        source_path,
        findings: Vec::new(),
    };
    visitor.visit_file(&syntax);
    visitor.findings
}

struct VerifierZeroizingVisitor<'a> {
    source_path: &'a str,
    findings: Vec<String>,
}

impl VerifierZeroizingVisitor<'_> {
    fn check_verifier_fields(
        &mut self,
        item_name: &str,
        item_attrs: &[syn::Attribute],
        fields: &syn::Fields,
    ) {
        let item_derives_debug = derives_debug(item_attrs);
        for field in fields.iter() {
            let Some(field_name) = field.ident.as_ref() else {
                continue;
            };
            if !field_name.to_string().ends_with("verifier") {
                continue;
            }
            // A shared verifier service behind Arc (for example the Apple JWT
            // verifier) is not a password verifier.
            if matches!(&field.ty, syn::Type::Path(type_path)
                if type_path.path.segments.first()
                    .is_some_and(|segment| segment.ident == "Arc"))
            {
                continue;
            }
            if matches!(field.ty, syn::Type::Reference(_)) {
                if item_derives_debug {
                    self.findings.push(format!(
                        "{}: `{item_name}::{field_name}` borrows a password verifier on a type that derives `Debug`",
                        self.source_path
                    ));
                }
                if !BORROWED_VERIFIER_TYPES.contains(&item_name) {
                    self.findings.push(format!(
                        "{}: `{item_name}::{field_name}` borrows a password verifier outside BORROWED_VERIFIER_TYPES",
                        self.source_path
                    ));
                }
                continue;
            }
            let is_zeroizing = matches!(&field.ty, syn::Type::Path(type_path)
                if type_path.path.segments.last()
                    .is_some_and(|segment| segment.ident == "Zeroizing"));
            if !is_zeroizing {
                self.findings.push(format!(
                    "{}: `{item_name}::{field_name}` holds a password verifier outside Zeroizing",
                    self.source_path
                ));
            }
            if item_derives_debug {
                self.findings.push(format!(
                    "{}: `{item_name}::{field_name}` holds a password verifier on a type that derives `Debug`",
                    self.source_path
                ));
            }
        }
    }
}

impl<'ast> Visit<'ast> for VerifierZeroizingVisitor<'_> {
    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        let item_name = item.ident.to_string();
        self.check_verifier_fields(&item_name, &item.attrs, &item.fields);
        visit::visit_item_struct(self, item);
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        let item_name = item.ident.to_string();
        for variant in &item.variants {
            self.check_verifier_fields(&item_name, &item.attrs, &variant.fields);
        }
        visit::visit_item_enum(self, item);
    }
}

#[test]
fn api_key_routes_stay_reachable_for_2fa_sessions_without_passkey_step_up() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let protected_contents = fs::read_to_string(manifest_dir.join("src/web/protected_routes.rs"))
        .expect("protected routes source should be readable");

    // API keys are ordinary authenticated-user storage: the routes live in
    // the user-only protected router, never the host-safe one.
    let user_router = extract_function_body(&protected_contents, "pub fn router");
    let host_safe_router = extract_function_body(&protected_contents, "pub fn host_safe_router");
    for route in ["\"/protected/api-keys\"", "\"/protected/api-keys/:name\""] {
        assert!(
            user_router.contains(route),
            "the user-only protected router must wire {route}"
        );
        assert!(
            !host_safe_router.contains(route),
            "managed_work_host tokens must never reach {route}"
        );
    }

    // Creating an API key must stay a plain authenticated full-user action:
    // no passkey step-up gate, so 2FA sessions keep using it unchanged.
    let create_body = extract_function_body(&protected_contents, "pub async fn create_api_key");
    for forbidden_pattern in [
        "passkey_step_up_for_credential_change",
        "StepUpAction",
        "step_up_token",
        "Passkey2faRequired",
    ] {
        assert!(
            !create_body.contains(forbidden_pattern),
            "API-key creation must not grow a passkey step-up gate via `{forbidden_pattern}`"
        );
    }
    assert!(create_body.contains("require_verified_user(&data, &user)?;"));
    assert!(create_body.contains("api_key_create.check(user.uuid)?;"));
}
