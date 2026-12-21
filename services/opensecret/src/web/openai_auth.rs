use crate::jwt::{
    authenticate_managed_host_access_token, peek_signed_token_audience,
    validate_access_token_for_auth_with_iat, verify_durable_user_session, AuthContext,
    TRANSPORT_V2_MANAGED_HOST_ACCESS, TRANSPORT_V2_USER_ACCESS,
};
use crate::transport_v2::account::{AccountAuth, AccountDiagnostic};
use crate::transport_v2::envelope::{Credential, CredentialKind};
use crate::web::encryption_middleware::TransportSession;
use crate::ApiError;
use axum::{
    body::Body,
    extract::State,
    http::Request,
    middleware::Next,
    response::{IntoResponse, Response},
};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMethod {
    Jwt,
    ApiKey { public_id: Uuid },
    ManagedWorkHost,
}

impl AuthMethod {
    pub const fn is_api_key(self) -> bool {
        matches!(self, Self::ApiKey { .. })
    }

    pub const fn api_key_id(self) -> Option<Uuid> {
        match self {
            Self::ApiKey { public_id } => Some(public_id),
            Self::Jwt | Self::ManagedWorkHost => None,
        }
    }
}

#[derive(Clone, Copy)]
enum PresentedCredential<'a> {
    ApiKey(&'a str),
    Bearer(&'a str),
}

pub async fn validate_openai_auth(
    State(data): State<Arc<crate::AppState>>,
    mut req: Request<Body>,
    next: Next,
) -> Response {
    // Credentials arrive only inside the Transport V2 envelope. A request
    // that did not come through the gateway has no transport session, and
    // outer HTTP headers are never read.
    if req.extensions().get::<TransportSession>().is_none() {
        return ApiError::InvalidJwt.into_response();
    }
    let presented = match req.extensions().get::<Credential>() {
        Some(credential) if credential.kind() == CredentialKind::ApiKey => {
            PresentedCredential::ApiKey(credential.value())
        }
        Some(credential) if credential.kind() == CredentialKind::Bearer => {
            PresentedCredential::Bearer(credential.value())
        }
        _ => return ApiError::InvalidJwt.into_response(),
    };

    let token = match presented {
        PresentedCredential::ApiKey(api_key) => match Uuid::parse_str(api_key) {
            Ok(api_key_uuid) => {
                let mut hasher = Sha256::new();
                hasher.update(api_key_uuid.to_string().as_bytes());
                let key_hash = format!("{:x}", hasher.finalize());
                match data.db.get_user_by_api_key_hash(&key_hash) {
                    Ok(Some((user, public_id))) => {
                        if !data.allows_project(user.project_id) {
                            return ApiError::Unauthorized.into_response();
                        }
                        AccountDiagnostic::from_extensions(req.extensions())
                            .authenticated(&user, AccountAuth::ApiKey);
                        req.extensions_mut().insert(user);
                        req.extensions_mut()
                            .insert(AuthMethod::ApiKey { public_id });
                        return next.run(req).await;
                    }
                    Ok(None) => {
                        tracing::debug!("API key not found in database");
                        return ApiError::Unauthorized.into_response();
                    }
                    Err(e) => {
                        tracing::error!("Database error during API key lookup: {:?}", e);
                        return ApiError::InternalServerError.into_response();
                    }
                }
            }
            Err(_) => return ApiError::Unauthorized.into_response(),
        },
        PresentedCredential::Bearer(token) => token,
    };

    if peek_signed_token_audience(token, &data)
        .is_ok_and(|aud| aud == TRANSPORT_V2_MANAGED_HOST_ACCESS)
    {
        let allowed_path = matches!(
            req.uri().path(),
            "/v1/models"
                | "/v1/models/catalog"
                | "/v1/chat/completions"
                | "/v1/embeddings"
                | "/v1/audio/speech"
                | "/v1/audio/transcriptions"
        );
        if !allowed_path {
            return ApiError::InvalidJwt.into_response();
        }
        return match authenticate_managed_host_access_token(&data, token).await {
            Ok((user, managed_host)) => {
                req.extensions_mut().insert(managed_host);
                AccountDiagnostic::from_extensions(req.extensions())
                    .authenticated(&user, AccountAuth::ManagedHost);
                req.extensions_mut().insert(user);
                req.extensions_mut().insert(AuthMethod::ManagedWorkHost);
                next.run(req).await
            }
            Err(err) => err.into_response(),
        };
    }

    let (claims, issued_at, access_token_expired) =
        match validate_access_token_for_auth_with_iat(token, &data, TRANSPORT_V2_USER_ACCESS) {
            Ok(validation) => validation,
            Err(_) => return ApiError::InvalidJwt.into_response(),
        };

    let auth_context = match AuthContext::from_claims(&claims) {
        Ok(auth_context) => auth_context,
        Err(_) => return ApiError::InvalidJwt.into_response(),
    };

    let user_uuid: Uuid = match Uuid::parse_str(&claims.sub) {
        Ok(uuid) => uuid,
        Err(e) => {
            tracing::error!("Error parsing user uuid: {:?}", e);
            return ApiError::InvalidJwt.into_response();
        }
    };

    let user = match data.auth_user(user_uuid) {
        Ok(user) => user,
        Err(err) => return err.into_response(),
    };

    if user.project_id != auth_context.project_id {
        tracing::error!("JWT auth context project does not match user project");
        return ApiError::InvalidJwt.into_response();
    }

    if let Err(e) = data.verify_seed_wrap_for_auth_context(&user, &auth_context) {
        return crate::hosted::session_error(e).into_response();
    }

    let durable_session = match verify_durable_user_session(&data, &user, &claims, issued_at) {
        Ok(durable_session) => durable_session,
        Err(err) => return err.into_response(),
    };

    if access_token_expired {
        return ApiError::AccessTokenExpired.into_response();
    }

    if let Some(durable_session) = durable_session {
        req.extensions_mut().insert(durable_session);
    }
    req.extensions_mut().insert(auth_context);
    AccountDiagnostic::from_extensions(req.extensions()).authenticated(&user, AccountAuth::Jwt);
    req.extensions_mut().insert(user);
    req.extensions_mut().insert(AuthMethod::Jwt);
    next.run(req).await
}

/// Strictly rejects `managed_work_host` tokens on routes that accept only
/// ordinary user JWTs or user API keys (for example `POST /v1/systemone`).
pub async fn reject_managed_work_host(req: Request<Body>, next: Next) -> Response {
    if req
        .extensions()
        .get::<AuthMethod>()
        .is_some_and(|method| *method == AuthMethod::ManagedWorkHost)
        || req
            .extensions()
            .get::<crate::auth_sessions::ManagedHostContext>()
            .is_some()
    {
        return ApiError::InvalidJwt.into_response();
    }
    next.run(req).await
}

/// Authenticate the dedicated models route when current OpenAI credentials
/// are present. The route's attested encryption session is validated
/// independently by its encryption middleware.
pub async fn validate_optional_openai_auth(
    state: State<Arc<crate::AppState>>,
    req: Request<Body>,
    next: Next,
) -> Response {
    if req.extensions().get::<Credential>().is_none() {
        return next.run(req).await;
    }

    validate_openai_auth(state, req, next).await
}
