use std::{str::FromStr, sync::Arc};

use axum::{
    extract::State, http::HeaderMap, middleware::from_fn_with_state, response::Response,
    routing::post, Extension, Router,
};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::{
    auth_sessions::DurableUserSession,
    client_app::ClientApp,
    jwt::{
        durable_session_passkey_attribution, issue_durable_user_tokens_with_passkey,
        issue_native_handoff_grant, validate_jwt, validate_native_handoff_grant, AuthContext,
        AuthMethod,
    },
    models::{auth_sessions::UserSessionIssuanceGuard, users::User},
    provider_cache::CacheNamespaceRoot,
    transport_v2::{
        account::{AccountAuth, AccountDiagnostic},
        crypto::SessionId,
        envelope::{Credential, RequestId},
    },
    web::{
        encryption_middleware::{decrypt_request, encrypt_response, Decrypted, TransportSession},
        login_routes::AuthResponse,
    },
    ApiError, AppState,
};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeHandoffGrantRequest {
    native_session_id: String,
    native_request_id: RequestId,
}

#[derive(Serialize)]
struct NativeHandoffGrantResponse<'a> {
    grant: &'a str,
    expires_at: u64,
}

#[derive(Clone, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
struct NativeHandoffRedeemRequest {
    grant: String,
}

pub(crate) fn router(app_state: Arc<AppState>) -> Router<()> {
    let grant = Router::new()
        .route(
            "/auth/native-handoff/grant",
            post(create_native_handoff_grant).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<NativeHandoffGrantRequest>,
            )),
        )
        .route_layer(from_fn_with_state(app_state.clone(), validate_jwt));
    let redeem = Router::new().route(
        "/auth/native-handoff/redeem",
        post(redeem_native_handoff).layer(from_fn_with_state(
            app_state.clone(),
            decrypt_request::<NativeHandoffRedeemRequest>,
        )),
    );
    grant.merge(redeem).with_state(app_state)
}

async fn create_native_handoff_grant(
    State(app_state): State<Arc<AppState>>,
    Extension(session): Extension<TransportSession>,
    Extension(user): Extension<User>,
    Extension(auth_context): Extension<AuthContext>,
    durable_session: Option<Extension<DurableUserSession>>,
    Decrypted(request): Decrypted<NativeHandoffGrantRequest>,
) -> Result<Response, ApiError> {
    let target_session_id =
        SessionId::from_str(&request.native_session_id).map_err(|_| ApiError::BadRequest)?;
    if auth_context.method == AuthMethod::PasswordPasskey && durable_session.is_none() {
        return Err(ApiError::InvalidJwt);
    }
    let mut issued = issue_native_handoff_grant(
        &user,
        &auth_context,
        durable_session.map(|Extension(s)| s.session_id),
        target_session_id,
        request.native_request_id,
        &app_state,
    )?;
    let expires_at =
        u64::try_from(issued.expires_at.timestamp()).map_err(|_| ApiError::InternalServerError)?;
    let response = encrypt_response(
        &app_state,
        &session,
        &NativeHandoffGrantResponse {
            grant: &issued.grant,
            expires_at,
        },
    )
    .await;
    issued.grant.zeroize();
    response
}

async fn redeem_native_handoff(
    State(app_state): State<Arc<AppState>>,
    (headers, account): (HeaderMap, AccountDiagnostic),
    Extension(session): Extension<TransportSession>,
    Extension(request_id): Extension<RequestId>,
    credential: Option<Extension<Credential>>,
    cache_root: Option<Extension<CacheNamespaceRoot>>,
    Decrypted(request): Decrypted<NativeHandoffRedeemRequest>,
) -> Result<Response, ApiError> {
    let session_id = session.session_id();
    if credential.is_some() || cache_root.is_some() {
        return Err(ApiError::BadRequest);
    }

    let (user_id, auth_context, issuing_user_sid, issued_at) =
        validate_native_handoff_grant(&request.grant, session_id, request_id, &app_state)?;
    let user = app_state.auth_user(user_id)?;
    app_state
        .verify_seed_wrap_for_auth_context(&user, &auth_context)
        .map_err(crate::hosted::session_error)?;

    if issuing_user_sid.is_none() && !app_state.config.allow_legacy_stateless_user_tokens {
        return Err(ApiError::InvalidJwt);
    }

    let client_app = ClientApp::from_headers(&headers).map(|app| app.as_str().to_owned());
    // A handoff child inherits the issuing session's passkey attribution (if
    // any) so passkey deletion revokes it like any other passkey-bound session.
    // A passkey-authenticated handoff must never mint an unattributed child.
    let issuing_passkey = match issuing_user_sid {
        Some(sid) => durable_session_passkey_attribution(&app_state, &user, sid)?,
        None => None,
    };
    if auth_context.method == AuthMethod::PasswordPasskey && issuing_passkey.is_none() {
        return Err(ApiError::InvalidJwt);
    }
    if auth_context.method != AuthMethod::PasswordPasskey && issuing_passkey.is_some() {
        return Err(ApiError::InvalidJwt);
    }
    let (_sid, access_token, refresh_token) = issue_durable_user_tokens_with_passkey(
        &user,
        &auth_context,
        &app_state,
        client_app,
        UserSessionIssuanceGuard::NativeHandoff {
            issuing_user_sid,
            allow_legacy_without_sid: app_state.config.allow_legacy_stateless_user_tokens,
            issued_at,
        },
        issuing_passkey,
    )?;
    account.authenticated(&user, AccountAuth::NativeHandoff);
    encrypt_response(
        &app_state,
        &session,
        &AuthResponse {
            id: user.uuid,
            email: user.email,
            access_token: access_token.token,
            refresh_token: refresh_token.token,
        },
    )
    .await
}
