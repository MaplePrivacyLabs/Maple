//! End-to-end host concurrency, Strict CAS, conditional revision retirement,
//! guarded send admission, receipt recovery, and mixed-version remote enforcement
//! tests against real `LocalBackend`, SQLite store, and receipt dispatch.

use super::*;
use maple_agent::agent::{
    AgentPermissionMode, AgentResolveTaskSettingsRequest, AgentResolveTaskSettingsResult,
    AgentSendDecision, AgentSendMessageRequest, AgentUpdateTaskSettingsRequest,
    AgentUpdateTaskSettingsResult, MessageAction, SendRejectionReason, SettingsPrecondition,
    TaskSettingsPatch, TaskSettingsRejectionReason,
};
use maple_agent::store::{NewTask, TaskKind};
use serde_json::json;

const USER: &str = "concurrency-fixture";

fn directory() -> tempfile::TempDir {
    #[cfg(unix)]
    {
        tempfile::Builder::new()
            .prefix("maple-settings-cas-")
            .tempdir_in("/tmp")
            .unwrap()
    }
    #[cfg(windows)]
    {
        tempfile::tempdir().unwrap()
    }
}

fn seed_task(backend: &LocalBackend, root: &std::path::Path) -> (String, String) {
    let store = backend.store().unwrap();
    let account = store.upsert_account(USER, 1).unwrap();
    store
        .replace_credentials(
            None,
            account,
            backend.remote_api_url(),
            "concurrency-fixture-session",
            1,
            &maple_agent::store::records::CredentialTokens {
                access_token: maple_agent::store::records::SecretString::new(
                    "synthetic-concurrency-token".into(),
                ),
                refresh_token: None,
            },
            1,
        )
        .unwrap();
    backend.reload_open_store().unwrap();
    let task_id = uuid::Uuid::now_v7().to_string();
    store
        .create_task(
            account,
            &NewTask {
                uuid: task_id.clone(),
                project_root: root.to_string_lossy().into(),
                kind: TaskKind::Desktop,
                title: "concurrency fixture".into(),
                provisional: false,
                model: None,
                created_ms: 1,
            },
        )
        .unwrap();
    let incarnation = store.incarnation();
    (task_id, incarnation)
}

#[tokio::test]
async fn two_controllers_racing_update_task_settings_enforce_uniform_strict_cas_for_widening_and_tightening()
 {
    let root = directory();
    let backend = LocalBackend::isolated_for_test(root.path());
    let receipts = Arc::new(receipts::Receipts::new(backend.store().unwrap().clone()));
    let (task_id, incarnation) = seed_task(&backend, root.path());

    // Controller A widens Auto -> FullAccess from base_revision = 0.
    let req_a = AgentUpdateTaskSettingsRequest {
        session_id: task_id.clone(),
        expected_incarnation: incarnation.clone(),
        base_revision: 0,
        operation_id: Some("ctrl-a-1".into()),
        patch: TaskSettingsPatch::permission_mode(AgentPermissionMode::FullAccess),
    };
    let val_a = dispatch_with_receipt(
        &backend,
        Request {
            id: 1,
            method: "update_task_settings".into(),
            send_id: None,
            params: serde_json::to_value((USER, req_a)).unwrap(),
        },
        receipts.clone(),
    )
    .await
    .unwrap();
    let res_a: AgentUpdateTaskSettingsResult = serde_json::from_value(val_a).unwrap();
    match res_a {
        AgentUpdateTaskSettingsResult::Applied { snapshot, session } => {
            assert_eq!(snapshot.incarnation, incarnation);
            assert_eq!(snapshot.revision, 1);
            assert_eq!(
                snapshot.settings.permission_mode,
                AgentPermissionMode::FullAccess
            );
            assert_eq!(session.config_revision, Some(1));
        }
        other => panic!("expected Applied for Controller A, got {other:?}"),
    }

    // Controller B tries to TIGHTEN to ReadOnly using stale base_revision = 0.
    // Uniform Strict CAS must reject with Conflict and authoritative truth —
    // zero special-case permission-downgrade bypass.
    let req_b_stale = AgentUpdateTaskSettingsRequest {
        session_id: task_id.clone(),
        expected_incarnation: incarnation.clone(),
        base_revision: 0,
        operation_id: Some("ctrl-b-stale".into()),
        patch: TaskSettingsPatch::permission_mode(AgentPermissionMode::ReadOnly),
    };
    let val_b = dispatch_with_receipt(
        &backend,
        Request {
            id: 2,
            method: "update_task_settings".into(),
            send_id: None,
            params: serde_json::to_value((USER, req_b_stale)).unwrap(),
        },
        receipts.clone(),
    )
    .await
    .unwrap();
    let res_b: AgentUpdateTaskSettingsResult = serde_json::from_value(val_b).unwrap();
    match res_b {
        AgentUpdateTaskSettingsResult::Conflict {
            reason,
            current,
            session,
        } => {
            assert_eq!(reason, TaskSettingsRejectionReason::RevisionConflict);
            assert_eq!(current.revision, 1);
            assert_eq!(
                current.settings.permission_mode,
                AgentPermissionMode::FullAccess
            );
            assert_eq!(session.permission_mode, AgentPermissionMode::FullAccess);
        }
        other => panic!("expected Conflict for stale Controller B, got {other:?}"),
    }

    // Controller B retries immediately against the returned revision 1 -> succeeds.
    let req_b_fresh = AgentUpdateTaskSettingsRequest {
        session_id: task_id,
        expected_incarnation: incarnation,
        base_revision: 1,
        operation_id: Some("ctrl-b-fresh".into()),
        patch: TaskSettingsPatch::permission_mode(AgentPermissionMode::ReadOnly),
    };
    let val_b2 = dispatch_with_receipt(
        &backend,
        Request {
            id: 3,
            method: "update_task_settings".into(),
            send_id: None,
            params: serde_json::to_value((USER, req_b_fresh)).unwrap(),
        },
        receipts,
    )
    .await
    .unwrap();
    let res_b2: AgentUpdateTaskSettingsResult = serde_json::from_value(val_b2).unwrap();
    match res_b2 {
        AgentUpdateTaskSettingsResult::Applied { snapshot, .. } => {
            assert_eq!(snapshot.revision, 2);
            assert_eq!(
                snapshot.settings.permission_mode,
                AgentPermissionMode::ReadOnly
            );
        }
        other => panic!("expected Applied on fresh retry, got {other:?}"),
    }
}

#[tokio::test]
async fn conditional_retirement_kills_delayed_write_and_preserves_committed_write() {
    let root = directory();
    let backend = LocalBackend::isolated_for_test(root.path());
    let receipts = Arc::new(receipts::Receipts::new(backend.store().unwrap().clone()));
    let (task_id, incarnation) = seed_task(&backend, root.path());

    // Case A: retirement arrives before delayed write -> advances rev 0 -> 1 without
    // changing mode (FullAccess default from create_task), permanently killing
    // the delayed rev-0 ReadOnly write via CAS.
    let retire_req = AgentResolveTaskSettingsRequest {
        session_id: task_id.clone(),
        expected_incarnation: incarnation.clone(),
        lost_base_revision: 0,
        operation_id: Some("lost-op-1".into()),
    };
    let retire_val = dispatch_with_receipt(
        &backend,
        Request {
            id: 1,
            method: "resolve_task_settings_change".into(),
            send_id: None,
            params: serde_json::to_value((USER, retire_req)).unwrap(),
        },
        receipts.clone(),
    )
    .await
    .unwrap();
    let retired: AgentResolveTaskSettingsResult = serde_json::from_value(retire_val).unwrap();
    assert!(retired.retired);
    assert_eq!(retired.snapshot.revision, 1);
    assert_eq!(
        retired.snapshot.settings.permission_mode,
        AgentPermissionMode::FullAccess
    );

    let delayed_write = AgentUpdateTaskSettingsRequest {
        session_id: task_id.clone(),
        expected_incarnation: incarnation.clone(),
        base_revision: 0,
        operation_id: Some("lost-op-1".into()),
        patch: TaskSettingsPatch::permission_mode(AgentPermissionMode::ReadOnly),
    };
    let delayed_val = dispatch_with_receipt(
        &backend,
        Request {
            id: 2,
            method: "update_task_settings".into(),
            send_id: None,
            params: serde_json::to_value((USER, delayed_write)).unwrap(),
        },
        receipts.clone(),
    )
    .await
    .unwrap();
    let delayed_res: AgentUpdateTaskSettingsResult = serde_json::from_value(delayed_val).unwrap();
    assert!(matches!(
        delayed_res,
        AgentUpdateTaskSettingsResult::Conflict {
            reason: TaskSettingsRejectionReason::RevisionConflict,
            current,
            ..
        } if current.revision == 1 && current.settings.permission_mode == AgentPermissionMode::FullAccess
    ));

    // Case B: write commits first (rev 1 -> 2, ReadOnly), then retirement for
    // lost_base_revision = 1 arrives -> retired == false, revision stays 2!
    let committed_write = AgentUpdateTaskSettingsRequest {
        session_id: task_id.clone(),
        expected_incarnation: incarnation.clone(),
        base_revision: 1,
        operation_id: Some("op-2".into()),
        patch: TaskSettingsPatch::permission_mode(AgentPermissionMode::ReadOnly),
    };
    let _ = dispatch_with_receipt(
        &backend,
        Request {
            id: 3,
            method: "update_task_settings".into(),
            send_id: None,
            params: serde_json::to_value((USER, committed_write)).unwrap(),
        },
        receipts.clone(),
    )
    .await
    .unwrap();

    let late_retire = AgentResolveTaskSettingsRequest {
        session_id: task_id,
        expected_incarnation: incarnation,
        lost_base_revision: 1,
        operation_id: Some("op-2".into()),
    };
    let late_retire_val = dispatch_with_receipt(
        &backend,
        Request {
            id: 4,
            method: "resolve_task_settings_change".into(),
            send_id: None,
            params: serde_json::to_value((USER, late_retire)).unwrap(),
        },
        receipts,
    )
    .await
    .unwrap();
    let late_retired: AgentResolveTaskSettingsResult =
        serde_json::from_value(late_retire_val).unwrap();
    assert!(!late_retired.retired);
    assert_eq!(late_retired.snapshot.revision, 2);
    assert_eq!(
        late_retired.snapshot.settings.permission_mode,
        AgentPermissionMode::ReadOnly
    );
}

#[tokio::test]
async fn guarded_send_mismatch_stores_typed_rejected_receipt_and_resolve_seals_missing_id() {
    let root = directory();
    let backend = LocalBackend::isolated_for_test(root.path());
    let receipts = Arc::new(receipts::Receipts::new(backend.store().unwrap().clone()));
    let (task_id, incarnation) = seed_task(&backend, root.path());

    // Advance task settings to rev 1 (ReadOnly).
    let update = AgentUpdateTaskSettingsRequest {
        session_id: task_id.clone(),
        expected_incarnation: incarnation.clone(),
        base_revision: 0,
        operation_id: Some("advance".into()),
        patch: TaskSettingsPatch::permission_mode(AgentPermissionMode::ReadOnly),
    };
    let _ = dispatch_with_receipt(
        &backend,
        Request {
            id: 1,
            method: "update_task_settings".into(),
            send_id: None,
            params: serde_json::to_value((USER, update)).unwrap(),
        },
        receipts.clone(),
    )
    .await
    .unwrap();

    // Reserve a send and persist a typed Ok(AgentSendDecision::Rejected) outcome,
    // then recover it through the real `resolve_send` RPC path.
    let send_id = uuid::Uuid::new_v4().to_string();
    let send_req = AgentSendMessageRequest {
        session_id: task_id.clone(),
        text: "run deploy".into(),
        model: None,
        context_limit: None,
        vision_capable: false,
        steer: false,
        queue_id: None,
        attachments: Vec::new(),
        expected_settings: Some(SettingsPrecondition {
            incarnation: incarnation.clone(),
            revision: 0,
            permission_mode: AgentPermissionMode::Auto,
        }),
        action: Some(MessageAction::Send),
    };
    let params = serde_json::to_value((USER, &send_req)).unwrap();
    assert_eq!(receipts.reserve(&send_id, &params).unwrap(), None);
    let rejected_value = serde_json::to_value(AgentSendDecision::Rejected {
        reason: SendRejectionReason::SettingsMismatch,
        current: maple_agent::agent::TaskSettingsSnapshot {
            incarnation: incarnation.clone(),
            revision: 1,
            settings: maple_agent::agent::TaskSettingsValues {
                permission_mode: AgentPermissionMode::ReadOnly,
            },
        },
    })
    .unwrap();
    finish_admitted_send(
        receipts.clone(),
        USER.into(),
        send_id.clone(),
        Ok(rejected_value.clone()),
    )
    .await
    .unwrap();

    // Real `resolve_send` RPC returns Outcome::Finished(Ok(Rejected)).
    let resolved_val = dispatch_with_receipt(
        &backend,
        Request {
            id: 2,
            method: "resolve_send".into(),
            send_id: None,
            params: json!(send_id),
        },
        receipts.clone(),
    )
    .await
    .unwrap();
    let stored: receipts::Outcome = serde_json::from_value(resolved_val).unwrap();
    assert_eq!(stored, receipts::Outcome::Finished(Ok(rejected_value)));

    // Unseen send_id queried via real `resolve_send` RPC returns Outcome::Missing
    // AND atomically seals the identity so a late send_message cannot reserve it.
    let sealed_id = uuid::Uuid::new_v4().to_string();
    let seal_val = dispatch_with_receipt(
        &backend,
        Request {
            id: 3,
            method: "resolve_send".into(),
            send_id: None,
            params: json!(sealed_id),
        },
        receipts.clone(),
    )
    .await
    .unwrap();
    let seal_outcome: receipts::Outcome = serde_json::from_value(seal_val).unwrap();
    assert_eq!(seal_outcome, receipts::Outcome::Missing);
    let late_send = dispatch_with_receipt(
        &backend,
        Request {
            id: 4,
            method: "send_message".into(),
            send_id: Some(sealed_id),
            params,
        },
        receipts,
    )
    .await;
    assert!(
        late_send.is_err(),
        "late send after resolve_send sealed the identity must be refused"
    );
}

#[tokio::test]
async fn remote_guarded_dispatch_rejects_legacy_permission_setter_and_unguarded_send() {
    let root = directory();
    let backend = LocalBackend::isolated_for_test(root.path());
    let receipts = Arc::new(receipts::Receipts::new(backend.store().unwrap().clone()));
    let (task_id, _) = seed_task(&backend, root.path());

    // Old v7 remote controller calling legacy set_session_permission_mode -> refused
    // with coded "remote-update-required".
    let legacy_err = dispatch_receipt(
        &backend,
        Request {
            id: 1,
            method: "set_session_permission_mode".into(),
            send_id: None,
            params: json!([USER, task_id, "readOnly"]),
        },
        receipts.clone(),
        true,
    )
    .await
    .unwrap_err();
    assert_eq!(legacy_err.code, "remote-update-required");

    // Old v7 remote controller sending unguarded send_message (no expectedSettings) ->
    // refused with coded "remote-update-required" before reserving a receipt.
    let unguarded_send_id = uuid::Uuid::new_v4().to_string();
    let send_err = dispatch_receipt(
        &backend,
        Request {
            id: 2,
            method: "send_message".into(),
            send_id: Some(unguarded_send_id.clone()),
            params: json!([USER, {"sessionId": task_id, "text": "legacy unguarded"}]),
        },
        receipts.clone(),
        true,
    )
    .await
    .unwrap_err();
    assert_eq!(send_err.code, "remote-update-required");
    assert_eq!(
        receipts.outcome(USER, &unguarded_send_id).unwrap(),
        receipts::Outcome::Missing,
        "refused legacy remote send must not reserve a receipt"
    );
}

#[tokio::test]
async fn navigation_bootstrap_and_runtime_status_report_incarnation_and_compacting_sessions() {
    let root = directory();
    let backend = LocalBackend::isolated_for_test(root.path());
    let receipts = Arc::new(receipts::Receipts::new(backend.store().unwrap().clone()));
    let (_task_id, incarnation) = seed_task(&backend, root.path());

    let boot_val = dispatch_with_receipt(
        &backend,
        Request {
            id: 1,
            method: "navigation_bootstrap".into(),
            send_id: None,
            params: json!([USER]),
        },
        receipts.clone(),
    )
    .await
    .unwrap();
    let bootstrap: crate::backend::paging::NavigationBootstrap =
        serde_json::from_value(boot_val).unwrap();
    assert_eq!(
        bootstrap.store_incarnation.as_deref(),
        Some(incarnation.as_str())
    );
    assert!(bootstrap.runtime_status.active_runs.is_empty());
    assert!(bootstrap.runtime_status.compacting_sessions.is_empty());
}
