//! Server-side email verification policy for routes that can spend provider money.
//!
//! Password registration returns a session before the email challenge is
//! completed. Check the current database row on every spending request so an
//! existing session or API key cannot bypass the verification requirement.
use crate::{db::DBError, models::users::User, ApiError, AppState};
use axum::{
    extract::{Request, State},
    middleware::Next,
    response::{IntoResponse, Response},
    Extension,
};
use std::sync::Arc;
use tracing::error;

/// Runs inside JWT/API-key authentication and before a provider-backed handler.
pub(crate) async fn require_verified_spending(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    request: Request,
    next: Next,
) -> Response {
    match require_verified_user(&state, &user) {
        Ok(()) => next.run(request).await,
        Err(error) => error.into_response(),
    }
}

pub(crate) fn require_verified_user(state: &AppState, user: &User) -> Result<(), ApiError> {
    enforce_email_verification(user.get_email().is_some(), || {
        state
            .db
            .get_email_verification_by_user_id(user.uuid)
            .map(|verification| verification.is_verified)
    })
}

fn enforce_email_verification<F>(has_email: bool, lookup: F) -> Result<(), ApiError>
where
    F: FnOnce() -> Result<bool, DBError>,
{
    // Guest accounts have no email challenge. Their existing plan and quota
    // policy remains responsible for any spending they are allowed to do.
    if !has_email {
        return Ok(());
    }

    match lookup() {
        Ok(true) => Ok(()),
        Ok(false) | Err(DBError::EmailVerificationNotFound) => {
            Err(ApiError::EmailVerificationRequired)
        }
        Err(_) => {
            error!("Email verification lookup failed for spending authorization");
            Err(ApiError::InternalServerError)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::enforce_email_verification;
    use crate::{db::DBError, ApiError};
    use axum::{http::StatusCode, response::IntoResponse};

    #[test]
    fn guest_does_not_need_an_email_challenge() {
        assert!(
            enforce_email_verification(false, || panic!("guest must not query verification"))
                .is_ok()
        );
    }

    #[test]
    fn email_account_requires_a_current_verified_row() {
        assert!(enforce_email_verification(true, || Ok(true)).is_ok());
        assert!(matches!(
            enforce_email_verification(true, || Ok(false)),
            Err(ApiError::EmailVerificationRequired)
        ));
        assert!(matches!(
            enforce_email_verification(true, || Err(DBError::EmailVerificationNotFound)),
            Err(ApiError::EmailVerificationRequired)
        ));
    }

    #[test]
    fn lookup_failure_does_not_grant_spending_access() {
        assert!(matches!(
            enforce_email_verification(true, || Err(DBError::ConnectionError)),
            Err(ApiError::InternalServerError)
        ));
    }

    #[test]
    fn verification_denial_has_a_stable_client_response() {
        let response = ApiError::EmailVerificationRequired.into_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            response.headers()["x-opensecret-error-code"],
            "email_verification_required"
        );
    }
}
