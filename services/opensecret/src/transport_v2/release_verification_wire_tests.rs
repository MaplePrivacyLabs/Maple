// Included in gateway::tests. Both SDK suites generate and check these fixtures
// with their real formatters; the gateway checks what survives on the wire.

use crate::transport_v2::diagnostics::{ReleaseVerificationOutcome, ReleaseVerificationSdk};

#[derive(serde::Deserialize)]
struct SdkWireFixture {
    name: String,
    headers: Vec<String>,
}

#[tokio::test]
async fn release_verification_sdk_wire_contract_holds_against_gateway() {
    let sdk = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdk");
    if !sdk.is_dir() {
        eprintln!(
            "skipping release-verification wire-contract test: no SDK tree in standalone build"
        );
        return;
    }
    // Each SDK keeps its fixture where its own suite reads it: the TS tests
    // under sdk/test/fixtures/, the Rust crate under rust/tests/fixtures/.
    let fixture_specs = [
        ("ts/", "test/fixtures/release-verification-headers/ts.json"),
        (
            "rust/",
            "rust/tests/fixtures/release-verification-headers.json",
        ),
    ];

    let mut loaded_fixtures = Vec::with_capacity(fixture_specs.len());
    for (family, fixture_path) in fixture_specs {
        let path = sdk.join(fixture_path);
        let bytes = std::fs::read(&path)
            .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()));
        let fixture: SdkWireFixture = serde_json::from_slice(&bytes)
            .unwrap_or_else(|error| panic!("invalid fixture {}: {error}", path.display()));
        assert_eq!(fixture.name, RELEASE_VERIFICATION_HEADER);
        assert!(!fixture.headers.is_empty(), "empty fixture: {fixture_path}");
        loaded_fixtures.push((family, fixture));
    }

    let total_headers: usize = loaded_fixtures
        .iter()
        .map(|(_, fixture)| fixture.headers.len())
        .sum();
    // One session per header, so the store must hold both fixtures' worth.
    let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(total_headers).unwrap()));
    let dispatches = Arc::new(AtomicUsize::new(0));
    let diagnostics = Arc::new(Diagnostics::for_test());
    let router = request_router_with_diagnostics(
        header_inspection_application(&dispatches),
        Arc::clone(&sessions),
        Arc::clone(&diagnostics),
    );

    let mut expected_lines = Vec::with_capacity(total_headers);
    let mut sent = 0usize;
    for (family, fixture) in loaded_fixtures {
        for header in fixture.headers {
            // Each report needs its own session (the latch is once per
            // session) and a marker unique across both fixtures.
            let marker = u8::try_from(sent).unwrap();
            let session = test_session(marker);
            sessions.insert(Arc::clone(&session.server)).unwrap();
            let request_id = RequestId::from_bytes([marker; 16]);
            let logical_header = LogicalHeader::new(fixture.name.clone(), header.clone()).unwrap();
            let record = seal_request_with_headers(
                &session.client,
                request_id,
                "/inspect-release-verification",
                vec![logical_header],
            );
            let records = send_sealed_request(&router, &session, request_id, record).await;
            assert!(matches!(&records[0], ResponseRecord::Start(start) if start.status() == 200));
            sent += 1;

            let report = ReleaseVerificationReport::parse(&header);
            let ReleaseVerificationSdk::Tracked(label) = &report.sdk else {
                panic!("SDK label collapsed to other: {header}");
            };
            assert!(label.starts_with(family), "{header}");
            assert_ne!(
                report.outcome,
                ReleaseVerificationOutcome::Other,
                "outcome collapsed to other: {header}"
            );
            let outcome = report.outcome.as_str();
            let source = report.source.as_str();
            let reason = report.reason.as_str();
            let app = report.app.as_str();
            let platform = report.platform.as_str();
            assert_eq!(
                header,
                format!(
                    "outcome={outcome}; source={source}; reason={reason}; sdk={label}; app={app}; platform={platform}"
                ),
                "parsed fields differ from the SDK header"
            );
            assert_eq!(
                diagnostics.release_verification_total(&report),
                1,
                "{header}"
            );
            expected_lines.push(format!(
                r#"kind="release_verification_aggregate" outcome="{outcome}" source="{source}" reason="{reason}" sdk="{label}" app="{app}" platform="{platform}" window=1 total=1"#
            ));
        }
    }

    assert_eq!(dispatches.load(Ordering::SeqCst), sent);
    assert_eq!(
        diagnostics.release_verification_total(&ReleaseVerificationReport::other()),
        0,
        "a real SDK header collapsed to other"
    );
    let (_, logs) = crate::log_redaction::capture_info_logs(async {
        diagnostics.emit_aggregate();
    })
    .await;
    assert_eq!(
        logs.matches(r#"kind="release_verification_aggregate""#)
            .count(),
        expected_lines.len()
    );
    for line in expected_lines {
        assert!(logs.contains(&line), "missing aggregate: {line}");
    }
}
