//! Hosted platform administration is intentionally limited to the Maple owner.
//! Match the route that Axum actually selected (including the HTTP method),
//! not user-supplied path prefixes or the outer transport URL.
use super::common::OrgResponse;
use crate::{models::platform_users::PlatformUser, ApiError, AppMode, AppState, DBError};
use axum::{
    extract::{MatchedPath, Request, State},
    http::Method,
    middleware::{from_fn, Next},
    response::Response,
    routing::{post, MethodRouter},
    Extension,
};
use std::sync::Arc;
use uuid::Uuid;

/// Provisioning is available only to the standalone Local development server.
/// Keep the route shape and existing JWT / 404 behavior on the enclave without
/// mounting a handler that can consume an invite or create a tenant or account.
pub(super) fn local_provisioning_post(
    mode: &AppMode,
    local: impl FnOnce() -> MethodRouter<Arc<AppState>>,
) -> MethodRouter<Arc<AppState>> {
    if mode == &AppMode::Local {
        return local();
    }
    post(|| async { ApiError::NotFound }).layer(from_fn(
        crate::web::encryption_middleware::decrypt_request::<()>,
    ))
}

fn public_route(method: &Method, path: &str) -> bool {
    method == Method::POST
        && matches!(
            path,
            "/platform/login"
                | "/platform/refresh"
                | "/platform/logout"
                | "/platform/password-reset/request"
                | "/platform/password-reset/confirm"
        )
}

fn owner_route(method: &Method, path: &str) -> bool {
    match *method {
        Method::GET => matches!(
            path,
            "/platform/me"
                | "/platform/orgs"
                | "/platform/orgs/:org_id/projects"
                | "/platform/orgs/:org_id/projects/:project_id"
                | "/platform/orgs/:org_id/projects/:project_id/secrets"
                | "/platform/orgs/:org_id/projects/:project_id/settings/email"
                | "/platform/orgs/:org_id/projects/:project_id/settings/oauth"
        ),
        Method::PUT => path == "/platform/orgs/:org_id/projects/:project_id/settings/email",
        Method::POST => path == "/platform/change-password",
        _ => false,
    }
}

pub(super) async fn public_access(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if state.app_mode != AppMode::Local {
        let path = request
            .extensions()
            .get::<MatchedPath>()
            .ok_or(ApiError::NotFound)?
            .as_str();
        if !public_route(request.method(), path)
            || !matches!(state.app_mode, AppMode::Dev | AppMode::Prod)
            || state.hosted.is_none()
        {
            return Err(ApiError::NotFound);
        }
        // No trusted client IP exists inside the transport. Share one small
        // hosted budget irrespective of whether the submitted email exists.
        state.rate_limits.platform_public.check(Uuid::nil())?;
        if path == "/platform/login" {
            state.rate_limits.platform_login.check(Uuid::nil())?;
        }
    }
    Ok(next.run(request).await)
}

pub(super) async fn owner_access(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<PlatformUser>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if state.app_mode != AppMode::Local {
        let path = request
            .extensions()
            .get::<MatchedPath>()
            .ok_or(ApiError::NotFound)?
            .as_str();
        if !owner_route(request.method(), path) {
            return Err(ApiError::NotFound);
        }
        state.rate_limits.platform_requests.check(user.uuid)?;
        if !is_owner_or_local(&state, user.uuid)? {
            return Err(ApiError::Unauthorized);
        }
    }
    Ok(next.run(request).await)
}

pub(crate) fn is_owner_or_local(state: &AppState, user: Uuid) -> Result<bool, DBError> {
    match (&state.app_mode, state.hosted) {
        (AppMode::Local, _) => Ok(true),
        (AppMode::Dev | AppMode::Prod, Some(maple)) => {
            state.db.is_verified_platform_owner(user, maple.org_id)
        }
        _ => Ok(false),
    }
}

pub(super) fn organizations(state: &AppState, user: Uuid) -> Result<Vec<OrgResponse>, ApiError> {
    let orgs = state
        .db
        .platform_organizations(user, state.hosted.map(|m| m.org_id))?;
    if let Some(maple) = state.hosted {
        if !matches!(orgs.as_slice(), [org] if org.uuid == maple.org_uuid && org.name == "OpenSecret")
        {
            return Err(ApiError::NotFound);
        }
    }
    Ok(orgs
        .into_iter()
        .map(|org| OrgResponse {
            id: org.uuid,
            name: org.name,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_builds_platform_provisioning_handlers() {
        for mode in [
            AppMode::Dev,
            AppMode::Prod,
            AppMode::Preview,
            AppMode::Custom("custom".into()),
            AppMode::Local,
        ] {
            let mut built = false;
            let _ = local_provisioning_post(&mode, || {
                built = true;
                post(|| async {})
            });
            assert_eq!(built, mode == AppMode::Local);
        }
    }

    #[test]
    fn platform_allowlist_separates_public_and_owner_routes_and_rejects_unknowns() {
        for path in [
            "/platform/login",
            "/platform/logout",
            "/platform/refresh",
            "/platform/password-reset/request",
            "/platform/password-reset/confirm",
        ] {
            assert!(public_route(&Method::POST, path));
            assert!(!owner_route(&Method::POST, path));
            assert!(!public_route(&Method::GET, path));
        }
        for path in [
            "/platform/register",
            "/platform/verify-email/:code",
            "/platform/accept_invite/:code",
            "/platform/request_verification",
            "/platform/orgs/:org_id/invites",
            "/platform/orgs/:org_id/memberships",
            "/platform/orgs/:org_id/memberships/:user_id",
            "/platform/orgs/:org_id/projects/:project_id/secrets/:key_name",
            "/platform/future",
        ] {
            for method in [
                Method::POST,
                Method::GET,
                Method::PUT,
                Method::PATCH,
                Method::DELETE,
                Method::HEAD,
            ] {
                assert!(!owner_route(&method, path));
                assert!(!public_route(&method, path));
            }
        }
        for path in [
            "/platform/me",
            "/platform/orgs",
            "/platform/orgs/:org_id/projects",
            "/platform/orgs/:org_id/projects/:project_id",
            "/platform/orgs/:org_id/projects/:project_id/secrets",
            "/platform/orgs/:org_id/projects/:project_id/settings/oauth",
        ] {
            assert!(owner_route(&Method::GET, path));
            for method in [
                Method::POST,
                Method::PUT,
                Method::PATCH,
                Method::DELETE,
                Method::HEAD,
            ] {
                assert!(!owner_route(&method, path));
            }
        }
        let email = "/platform/orgs/:org_id/projects/:project_id/settings/email";
        assert!(owner_route(&Method::GET, email));
        assert!(owner_route(&Method::PUT, email));
        assert!(!public_route(&Method::PUT, email));
        assert!(owner_route(&Method::POST, "/platform/change-password"));
    }
}
