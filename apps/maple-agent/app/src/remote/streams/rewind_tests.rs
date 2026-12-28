use super::tests::{command, endpoints, refusal_code, request, response};
use super::*;
use crate::remote::update::{
    PeerInfo, ProtocolInfo, RemoteUpdateStatus, RunningApplication, TASK_REWIND_CAPABILITY,
};
use maple_agent::agent::AgentRewound;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};

fn rewind(id: u64) -> Command {
    Command {
        id,
        method: Method::RewindSession,
        send_id: None,
        params: json!(["account", "task", 4, 12]),
    }
}

fn current_host() -> PeerInfo {
    PeerInfo {
        protocol: ProtocolInfo::current(),
        running: RunningApplication::current(),
        update: RemoteUpdateStatus::default(),
    }
}

#[tokio::test]
async fn rewind_returns_the_prompt_and_preserves_a_host_refusal() {
    let (a, b, connection, server) = endpoints().await;
    let client = Client::new(connection);
    let prompt = AgentRewound {
        text: "Try this again".into(),
    };
    let host = async {
        let (probe, mut tx) = request(&server).await;
        assert_eq!(probe.method, Method::PeerInfo);
        response(&mut tx, probe.id, json!(current_host())).await;
        let (call, mut tx) = request(&server).await;
        assert_eq!(call.method, Method::RewindSession);
        assert_eq!(call.params, rewind(1).params);
        response(&mut tx, call.id, json!(prompt)).await;

        let (next, mut tx) = request(&server).await;
        assert_eq!(next.method, Method::RewindSession);
        let busy = crate::backend::HostFailure::new("rewind-busy", "Task is busy");
        reply(
            &mut tx,
            &Message::Response {
                id: next.id,
                result: Err(busy.message.clone()),
                failure: Some(busy),
            },
        )
        .await
        .unwrap();
    };
    let viewer = async {
        let reply = client.call(rewind(1), async { Ok(()) }).await.unwrap();
        let Message::Response {
            result: Ok(value),
            failure: None,
            ..
        } = reply
        else {
            panic!("expected the rewound prompt");
        };
        assert_eq!(
            serde_json::from_value::<AgentRewound>(value).unwrap(),
            prompt
        );
        let busy = client.call(rewind(2), async { Ok(()) }).await.unwrap();
        assert_eq!(refusal_code(busy), "rewind-busy");
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(host, viewer);
    })
    .await
    .unwrap();
    a.close().await;
    b.close().await;
}

/// The next stream after discovery must be the marker, even when the
/// viewer learned that this host could rewind.
async fn refused_rewind(info: serde_json::Value, expected: &str) {
    let (a, b, connection, server) = endpoints().await;
    let client = Client::new(connection);
    let revoked = AtomicBool::new(false);
    let host = async {
        let (probe, mut tx) = request(&server).await;
        assert_eq!(probe.method, Method::PeerInfo);
        revoked.store(true, Ordering::SeqCst);
        response(&mut tx, probe.id, info).await;
        let (marker, mut tx) = request(&server).await;
        assert_eq!(marker.method, Method::ListTasks);
        response(&mut tx, marker.id, json!([])).await;
    };
    let viewer = async {
        let result = client
            .call(rewind(1), async {
                assert!(revoked.load(Ordering::SeqCst));
                Err("grant revoked".into())
            })
            .await;
        match result {
            Ok(message) => assert_eq!(refusal_code(message), expected),
            Err(reason) => assert_eq!(reason, expected),
        }
        client
            .call(command(2, Method::ListTasks), async { Ok(()) })
            .await
            .unwrap();
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(host, viewer);
    })
    .await
    .unwrap();
    a.close().await;
    b.close().await;
}

#[tokio::test]
async fn an_older_host_never_receives_rewind() {
    let mut host = current_host();
    host.protocol
        .capabilities
        .retain(|cap| cap != TASK_REWIND_CAPABILITY);
    refused_rewind(json!(host), "remote-rewind-unsupported").await;
}

#[tokio::test]
async fn failed_discovery_never_sends_rewind() {
    refused_rewind(json!({"malformed": true}), "remote-rewind-unconfirmed").await;
}

#[tokio::test]
async fn revocation_during_discovery_prevents_rewind() {
    refused_rewind(json!(current_host()), "grant revoked").await;
}
