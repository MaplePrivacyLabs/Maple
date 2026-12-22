//! Attribution of a single authenticated operation. The gateway owns the
//! event. Authentication code can supply an account, never read it back or use
//! it as authority. This extension is never stored on the transport session.

use std::{
    convert::Infallible,
    sync::{Arc, OnceLock},
};

use axum::{
    extract::FromRequestParts,
    http::{request::Parts, Extensions, HeaderMap},
};
use uuid::Uuid;

use super::diagnostics::{Outcome, RequestDiagnostics, Stage};
use crate::models::users::User;

pub(super) const TARGET: &str = "opensecret.transport_v2.account";

#[derive(Clone, Copy)]
pub(crate) enum AccountAuth {
    Jwt,
    ApiKey,
    ManagedHost,
    Password,
    PasswordPasskey,
    OAuth,
    NativeHandoff,
    ManagedHandoff,
    Refresh,
    ManagedRefresh,
    PasswordReset,
}

impl AccountAuth {
    fn label(self) -> &'static str {
        match self {
            Self::Jwt => "jwt",
            Self::ApiKey => "api_key",
            Self::ManagedHost => "managed_host",
            Self::Password => "password",
            Self::PasswordPasskey => "password_passkey",
            Self::OAuth => "oauth",
            Self::NativeHandoff => "native_handoff",
            Self::ManagedHandoff => "managed_handoff",
            Self::Refresh => "refresh",
            Self::ManagedRefresh => "managed_refresh",
            Self::PasswordReset => "password_reset",
        }
    }
}

struct Caller {
    uuid: Uuid,
    auth: AccountAuth,
}

/// A fresh, write-once slot per dispatch. It can be absent when callers
/// bypass the gateway, such as tests that exercise the inner router directly.
/// Diagnostics must never reject a request.
#[derive(Clone, Default)]
pub(crate) struct AccountDiagnostic(Option<Arc<OnceLock<Caller>>>);

impl AccountDiagnostic {
    pub(super) fn install(extensions: &mut Extensions) -> Self {
        let diagnostic = Self(Some(Arc::new(OnceLock::new())));
        extensions.insert(diagnostic.clone());
        diagnostic
    }

    pub(crate) fn from_extensions(extensions: &Extensions) -> Self {
        extensions.get::<Self>().cloned().unwrap_or_default()
    }

    /// Call only after *all* checks for the presented credential have passed.
    /// A lookup target, provider subject, or parsed API key is not the caller.
    pub(crate) fn authenticated(&self, user: &User, auth: AccountAuth) {
        if let Some(slot) = &self.0 {
            let _ = slot.set(Caller {
                uuid: user.uuid,
                auth,
            });
        }
    }

    pub(super) fn emit(
        &self,
        request: RequestDiagnostics,
        stage: Stage,
        outcome: Outcome,
        headers: Option<&HeaderMap>,
    ) {
        let Some(caller) = self.0.as_ref().and_then(|slot| slot.get()) else {
            return;
        };
        // Several unrelated failures share 403 or 429. Only expose these
        // fixed categories from the logical response error contract.
        let code = headers
            .and_then(|h| h.get(crate::ERROR_CODE_HEADER))
            .map(|h| h.as_bytes());
        let reason = match (request.inner_status(), code) {
            (Some(403), Some(b"usage_limit_reached")) => Some("usage_limit_reached"),
            (Some(403), Some(b"free_tier_token_limit_exceeded")) => {
                Some("free_tier_token_limit_exceeded")
            }
            (Some(403), Some(b"email_verification_required")) => {
                Some("email_verification_required")
            }
            (Some(429), Some(b"rate_limit_exceeded")) => Some("rate_limit_exceeded"),
            (Some(429 | 503), Some(b"inference_capacity")) => Some("inference_capacity"),
            _ => None,
        };
        tracing::info!(
            target: TARGET,
            kind = "authenticated_operation",
            stage = stage.as_str(),
            route = request.account_route(),
            method = request.method(),
            outcome = outcome.as_str(),
            inner_status = request.inner_status(),
            reason = reason,
            auth = caller.auth.label(),
            user_uuid = %caller.uuid,
            "authenticated transport operation"
        );
    }
}

#[axum::async_trait]
impl<S: Send + Sync> FromRequestParts<S> for AccountDiagnostic {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Infallible> {
        Ok(Self::from_extensions(&parts.extensions))
    }
}
