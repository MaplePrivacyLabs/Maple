mod common;

use std::sync::Arc;

use maple_sdk::{
    managed_host::{Ed25519ManagedHostKey, HostProofAlgorithm, ManagedHostGrantRequest},
    ClientApp, Error, Result,
};
use uuid::Uuid;

fn assert_unauthorized<T>(result: Result<T>, label: &str) {
    match result {
        Err(Error::Api { status: 401, .. }) | Err(Error::Authentication(_)) => {}
        Ok(_) => panic!("expected 401/Authentication error for {label}, got Ok"),
        Err(other) => panic!("expected 401/Authentication error for {label}, got Err({other:?})"),
    }
}

#[tokio::test]
#[ignore = "requires live local OpenSecret via VITE_OPEN_SECRET_API_URL and VITE_TEST_CLIENT_ID"]
async fn live_managed_host_handoff_pop_refresh_revocation_and_logout() -> Result<()> {
    let base_url = std::env::var("VITE_OPEN_SECRET_API_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:31947".to_string());
    let client_id = std::env::var("VITE_TEST_CLIENT_ID")
        .ok()
        .and_then(|id| Uuid::parse_str(&id).ok())
        .expect("VITE_TEST_CLIENT_ID must be set");

    let controller = common::new_test_client(base_url.clone())?.with_client_app(ClientApp::Work);
    controller.perform_attestation_handshake().await?;

    let marker = Uuid::new_v4();
    let email = format!("m1-live-{marker}@opensecret.cloud");
    let password = format!("m1-live-password-{marker}");
    let registered = controller
        .register(
            email.clone(),
            password.clone(),
            client_id,
            Some("M1 Live Test".to_string()),
        )
        .await?;
    assert!(!registered.access_token.is_empty());
    assert!(!registered.refresh_token.is_empty());

    // Second ordinary user session (chat client_app) to exercise /v1/sessions audit & revoke.
    let chat_controller =
        common::new_test_client(base_url.clone())?.with_client_app(ClientApp::Chat);
    chat_controller.perform_attestation_handshake().await?;
    chat_controller
        .login(email.clone(), password.clone(), client_id)
        .await?;

    // Guest prepares a Transport V2 session + Ed25519 host key.
    let guest = common::new_test_client(base_url.clone())?;
    let prepared = guest.prepare_managed_host_handoff().await?;
    let host_key = Arc::new(Ed25519ManagedHostKey::generate()?);
    let host_pubkey_hex = host_key.host_public_key_hex();

    // Controller mints 5-minute handoff grant.
    let grant_resp = controller
        .create_managed_host_grant(ManagedHostGrantRequest {
            target_session_id: prepared.session_id().to_string(),
            target_request_id: prepared.request_id().to_string(),
            host_public_key: host_pubkey_hex.clone(),
            proof_algorithm: HostProofAlgorithm::Ed25519,
            device_name: Some("Live M1 Sandbox".to_string()),
        })
        .await?;
    let host_session_id = grant_resp.session_id;
    let handoff_grant = grant_resp.into_handoff_grant()?;

    // Guest redeems with Ed25519 PoP over live Transport V2.
    let host_auth = guest
        .redeem_managed_host_handoff(prepared, handoff_grant, host_key.clone())
        .await?;
    assert_eq!(host_auth.session_id, host_session_id);
    assert_eq!(host_auth.category, "managed_work_host");
    assert!(guest.is_managed_host_session()?);

    // Allowed managed-host routes succeed.
    let host_user = guest.get_user().await?;
    assert_eq!(host_user.user.id, registered.id);
    let models = guest.get_models().await?;
    assert!(!models.data.is_empty());
    let _catalog = guest.get_model_catalog().await?;

    // User-only routes are strictly denied (401), including GET /v1/remote/devices.
    assert_unauthorized(guest.list_remote_devices().await, "GET /v1/remote/devices");
    assert_unauthorized(
        guest
            .generate_third_party_token(Some("https://billing.example.com".to_string()))
            .await,
        "POST /protected/third_party_token",
    );
    assert_unauthorized(guest.list_managed_hosts().await, "GET /v1/managed-hosts");
    assert_unauthorized(guest.list_sessions().await, "GET /v1/sessions");
    assert_unauthorized(
        guest.revoke_session(host_session_id).await,
        "POST /v1/sessions/:id/revoke",
    );
    assert_unauthorized(
        guest.revoke_other_sessions(false).await,
        "POST /v1/sessions/revoke-others",
    );

    // Live Ed25519 PoP refresh + rotation succeeds.
    let refreshed = guest.refresh_managed_host_token().await?;
    assert!(!refreshed.access_token.is_empty());
    assert!(!refreshed.refresh_token.is_empty());
    let rotated_host_access = refreshed.access_token.clone();
    let host_user_after_refresh = guest.get_user().await?;
    assert_eq!(host_user_after_refresh.user.id, registered.id);

    // Controller audits sessions via GET /v1/sessions (sees work, chat, and managed host),
    // revokes the chat user session individually, and tests revoke-others with and without hosts.
    let all_sessions = controller.list_sessions().await?;
    let current_work = all_sessions
        .sessions
        .iter()
        .find(|s| s.is_current)
        .expect("controller session must be marked is_current");
    assert_eq!(current_work.category, "user");
    assert!(current_work.is_active);
    assert_eq!(current_work.client_app.as_deref(), Some("work"));
    let chat_session = all_sessions
        .sessions
        .iter()
        .find(|s| s.client_app.as_deref() == Some("chat"))
        .expect("chat session must be visible in GET /v1/sessions");
    assert_eq!(chat_session.category, "user");
    assert!(!chat_session.is_current);
    assert!(chat_session.is_active);
    let host_summary = all_sessions
        .sessions
        .iter()
        .find(|s| s.session_id == host_session_id)
        .expect("managed host must be visible in GET /v1/sessions");
    assert_eq!(host_summary.category, "managed_work_host");
    assert!(host_summary.is_active);
    assert_eq!(
        host_summary.client_app.as_deref(),
        Some("managed_work_host")
    );
    assert_eq!(
        host_summary.host_public_key.as_deref(),
        Some(host_pubkey_hex.as_str())
    );

    let revoked_chat = controller.revoke_session(chat_session.session_id).await?;
    assert_eq!(revoked_chat.session_id, chat_session.session_id);
    assert_eq!(revoked_chat.category, "user");
    assert_unauthorized(
        chat_controller.get_user().await,
        "unexpired chat user token after POST /v1/sessions/:id/revoke",
    );

    // Log in a third user session, then revoke other user sessions while keeping managed host alive.
    let extra_controller = common::new_test_client(base_url.clone())?;
    extra_controller.perform_attestation_handshake().await?;
    extra_controller.login(email, password, client_id).await?;
    let rev_others_users = controller.revoke_other_sessions(false).await?;
    assert_eq!(rev_others_users.revoked_user_count, 1);
    assert_eq!(rev_others_users.revoked_managed_host_count, 0);
    assert_eq!(rev_others_users.revoked_count, 1);
    assert_unauthorized(
        extra_controller.get_user().await,
        "extra user session after POST /v1/sessions/revoke-others (include_managed_hosts=false)",
    );
    // Current controller and managed host both stay active.
    assert_eq!(controller.get_user().await?.user.id, registered.id);
    assert_eq!(guest.get_user().await?.user.id, registered.id);

    // Controller lists managed hosts & revokes remaining managed host via revoke_other_sessions(true).
    let listed = controller.list_managed_hosts().await?;
    assert!(listed
        .hosts
        .iter()
        .any(|h| h.session_id == host_session_id && h.host_public_key == host_pubkey_hex));
    let rev_others_all = controller.revoke_other_sessions(true).await?;
    assert_eq!(rev_others_all.revoked_user_count, 0);
    assert_eq!(rev_others_all.revoked_managed_host_count, 1);
    assert_eq!(rev_others_all.revoked_count, 1);
    // Idempotent managed-host revoke still returns 200 OK.
    let revoked = controller.revoke_managed_host(host_session_id).await?;
    assert_eq!(revoked.session_id, host_session_id);

    let probe_revoked_host = common::new_test_client(base_url.clone())?;
    probe_revoked_host.perform_attestation_handshake().await?;
    probe_revoked_host.set_tokens(rotated_host_access, None)?;
    assert_unauthorized(
        probe_revoked_host.get_user().await,
        "unexpired managed-host access token after revoke",
    );

    // Revoked host calling logout() hits 401 on the server and still clears local state cleanly.
    guest.logout().await?;
    assert!(!guest.is_managed_host_session()?);
    assert!(guest.get_tokens()?.is_none());

    // Mint & redeem a second managed host to exercise active managed-host self-logout
    // via POST /auth/managed-host/logout with maple.managed-host.logout.v1 PoP.
    let self_logout_guest = common::new_test_client(base_url.clone())?;
    let prepared_self_logout = self_logout_guest.prepare_managed_host_handoff().await?;
    let self_logout_key = Arc::new(Ed25519ManagedHostKey::generate()?);
    let self_logout_grant = controller
        .create_managed_host_grant(ManagedHostGrantRequest {
            target_session_id: prepared_self_logout.session_id().to_string(),
            target_request_id: prepared_self_logout.request_id().to_string(),
            host_public_key: self_logout_key.host_public_key_hex(),
            proof_algorithm: HostProofAlgorithm::Ed25519,
            device_name: Some("Live M1 Self-Logout Sandbox".to_string()),
        })
        .await?;
    let self_logout_session_id = self_logout_grant.session_id;
    let self_logout_auth = self_logout_guest
        .redeem_managed_host_handoff(
            prepared_self_logout,
            self_logout_grant.into_handoff_grant()?,
            self_logout_key,
        )
        .await?;
    let self_logout_access = self_logout_auth.access_token.clone();
    assert_eq!(self_logout_guest.get_user().await?.user.id, registered.id);

    self_logout_guest.logout().await?;
    assert!(!self_logout_guest.is_managed_host_session()?);
    assert!(self_logout_guest.get_tokens()?.is_none());

    // Self-logged-out managed host is marked inactive in GET /v1/sessions and its
    // unexpired access token is rejected immediately.
    let sessions_after_self_logout = controller.list_sessions().await?;
    let logged_out_host = sessions_after_self_logout
        .sessions
        .iter()
        .find(|s| s.session_id == self_logout_session_id)
        .expect("self-logged-out managed host must remain in session history");
    assert!(!logged_out_host.is_active);
    assert!(logged_out_host.revoked_at.is_some());

    let probe_self_logged_out_host = common::new_test_client(base_url.clone())?;
    probe_self_logged_out_host
        .perform_attestation_handshake()
        .await?;
    probe_self_logged_out_host.set_tokens(self_logout_access, None)?;
    assert_unauthorized(
        probe_self_logged_out_host.get_user().await,
        "unexpired managed-host access token after managed-host logout",
    );

    // Controller logout -> unexpired user access token is rejected immediately.
    let controller_access = controller
        .get_access_token()?
        .expect("controller should have access token");
    controller.logout().await?;

    let probe_logged_out_user = common::new_test_client(base_url)?;
    probe_logged_out_user
        .perform_attestation_handshake()
        .await?;
    probe_logged_out_user.set_tokens(controller_access, None)?;
    assert_unauthorized(
        probe_logged_out_user.get_user().await,
        "unexpired user access token after logout",
    );

    Ok(())
}
