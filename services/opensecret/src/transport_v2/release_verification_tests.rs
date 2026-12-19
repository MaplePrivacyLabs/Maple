// Included in gateway::tests to exercise x-maple-release-verification handling
// across the real encrypted Transport V2 gateway boundary.

fn seal_request_with_headers(
    client: &SessionSecrets,
    request_id: RequestId,
    target: &str,
    headers: Vec<LogicalHeader>,
) -> Vec<u8> {
    let envelope = RequestEnvelope::new(
        request_id,
        None,
        None,
        "GET".into(),
        target.into(),
        headers,
        None,
    )
    .unwrap();
    client
        .encrypt_request(request_id, &envelope.encode().unwrap())
        .unwrap()
}

async fn send_sealed_request(
    router: &Router<()>,
    session: &TestSession,
    request_id: RequestId,
    record: Vec<u8>,
) -> Vec<ResponseRecord> {
    let response = router
        .clone()
        .oneshot(outer_request(
            session.server.id(),
            &session.routing_key,
            record,
        ))
        .await
        .unwrap();
    decrypt_records(&session.client, request_id, response).await
}

fn header_inspection_application(dispatches: &Arc<AtomicUsize>) -> Router<()> {
    Router::new().route(
        "/inspect-release-verification",
        any({
            let dispatches = Arc::clone(dispatches);
            move |request: Request<Body>| {
                let dispatches = Arc::clone(&dispatches);
                async move {
                    dispatches.fetch_add(1, Ordering::SeqCst);
                    assert!(
                        request
                            .headers()
                            .get_all(&RELEASE_VERIFICATION_HEADER_NAME)
                            .iter()
                            .next()
                            .is_none(),
                        "inner handler must never observe x-maple-release-verification"
                    );
                    let saw_other_header = request
                        .headers()
                        .get("x-logical")
                        .and_then(|value| value.to_str().ok())
                        == Some("keep-me");
                    if saw_other_header {
                        (StatusCode::OK, "kept-other-header")
                    } else {
                        (StatusCode::OK, "inspected")
                    }
                }
            }
        }),
    )
}

#[test]
fn take_release_verification_report_strips_mixed_case_duplicates_and_non_utf8() {
    let mut empty = HeaderMap::new();
    empty.insert("x-logical", HeaderValue::from_static("present"));
    assert_eq!(take_release_verification_report(&mut empty), None);
    assert_eq!(empty.get("x-logical").unwrap(), "present");

    let mut mixed_case = HeaderMap::new();
    let mixed_name = HeaderName::from_bytes(b"X-Maple-Release-Verification").unwrap();
    mixed_case.insert(
        mixed_name,
        HeaderValue::from_static(
            "outcome=pass; source=embedded; reason=none; sdk=ts/4.4; app=chat; platform=ios",
        ),
    );
    mixed_case.insert("x-logical", HeaderValue::from_static("present"));
    let report = take_release_verification_report(&mut mixed_case).unwrap();
    assert_eq!(
        report,
        ReleaseVerificationReport::parse(
            "outcome=pass; source=embedded; reason=none; sdk=ts/4.4; app=chat; platform=ios"
        )
    );
    assert!(mixed_case.get(&RELEASE_VERIFICATION_HEADER_NAME).is_none());
    assert_eq!(mixed_case.get("x-logical").unwrap(), "present");

    let mut duplicate = HeaderMap::new();
    duplicate.append(
        HeaderName::from_bytes(b"x-maple-release-verification").unwrap(),
        HeaderValue::from_static(
            "outcome=pass; source=embedded; reason=none; sdk=ts/4.4; app=chat; platform=ios",
        ),
    );
    duplicate.append(
        HeaderName::from_bytes(b"X-Maple-Release-Verification").unwrap(),
        HeaderValue::from_static(
            "outcome=fallback; source=fetched; reason=bundle-timeout; sdk=ts/4.4; app=chat; platform=ios",
        ),
    );
    assert_eq!(
        take_release_verification_report(&mut duplicate),
        Some(ReleaseVerificationReport::other())
    );
    assert!(duplicate.is_empty());

    let mut non_utf8 = HeaderMap::new();
    non_utf8.insert(
        RELEASE_VERIFICATION_HEADER_NAME,
        HeaderValue::from_bytes(&[0x80, 0xff]).unwrap(),
    );
    assert_eq!(
        take_release_verification_report(&mut non_utf8),
        Some(ReleaseVerificationReport::other())
    );
    assert!(non_utf8.is_empty());
}

#[tokio::test]
async fn release_verification_header_is_stripped_and_recorded_once_per_session() {
    let first_session = test_session(0x71);
    let second_session = test_session(0x72);
    let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(4).unwrap()));
    sessions.insert(Arc::clone(&first_session.server)).unwrap();
    sessions.insert(Arc::clone(&second_session.server)).unwrap();

    let dispatches = Arc::new(AtomicUsize::new(0));
    let diagnostics = Arc::new(Diagnostics::for_test());
    let router = request_router_with_diagnostics(
        header_inspection_application(&dispatches),
        sessions,
        Arc::clone(&diagnostics),
    );

    let pass_header =
        "outcome=pass; source=embedded; reason=none; sdk=ts/4.4; app=chat; platform=ios";
    let fallback_header = "outcome=fallback; source=fetched; reason=bundle-fetch-failed; sdk=rust/5.1; app=work; platform=rust";
    let pass_report = ReleaseVerificationReport::parse(pass_header);
    let fallback_report = ReleaseVerificationReport::parse(fallback_header);

    // Request 1 on first_session has no header: latch remains available for a later request.
    let req1_id = RequestId::from_bytes([0x71; 16]);
    let req1 = seal_request_with_headers(
        &first_session.client,
        req1_id,
        "/inspect-release-verification",
        vec![],
    );
    let records = send_sealed_request(&router, &first_session, req1_id, req1).await;
    assert!(matches!(&records[0], ResponseRecord::Start(start) if start.status() == 200));
    assert_eq!(diagnostics.release_verification_total(&pass_report), 0);

    // Request 2 on first_session carries the pass header alongside a normal header.
    let req2_id = RequestId::from_bytes([0x72; 16]);
    let req2 = seal_request_with_headers(
        &first_session.client,
        req2_id,
        "/inspect-release-verification",
        vec![
            LogicalHeader::new("x-logical".into(), "keep-me".into()).unwrap(),
            LogicalHeader::new(RELEASE_VERIFICATION_HEADER.into(), pass_header.into()).unwrap(),
        ],
    );
    let records = send_sealed_request(&router, &first_session, req2_id, req2).await;
    assert!(matches!(&records[0], ResponseRecord::Start(start) if start.status() == 200));
    assert!(matches!(
        &records[1],
        ResponseRecord::Chunk(body) if body.as_ref() == b"kept-other-header"
    ));
    assert_eq!(diagnostics.release_verification_total(&pass_report), 1);

    // Request 3 on the same session carries a different header: still stripped, not recorded.
    let req3_id = RequestId::from_bytes([0x73; 16]);
    let req3 = seal_request_with_headers(
        &first_session.client,
        req3_id,
        "/inspect-release-verification",
        vec![
            LogicalHeader::new(RELEASE_VERIFICATION_HEADER.into(), fallback_header.into()).unwrap(),
        ],
    );
    let records = send_sealed_request(&router, &first_session, req3_id, req3).await;
    assert!(matches!(&records[0], ResponseRecord::Start(start) if start.status() == 200));
    assert_eq!(diagnostics.release_verification_total(&pass_report), 1);
    assert_eq!(diagnostics.release_verification_total(&fallback_report), 0);

    // A separate session records its own report independently.
    let req4_id = RequestId::from_bytes([0x74; 16]);
    let req4 = seal_request_with_headers(
        &second_session.client,
        req4_id,
        "/inspect-release-verification",
        vec![
            LogicalHeader::new(RELEASE_VERIFICATION_HEADER.into(), fallback_header.into()).unwrap(),
        ],
    );
    let records = send_sealed_request(&router, &second_session, req4_id, req4).await;
    assert!(matches!(&records[0], ResponseRecord::Start(start) if start.status() == 200));
    assert_eq!(diagnostics.release_verification_total(&fallback_report), 1);
    assert_eq!(dispatches.load(Ordering::SeqCst), 4);

    let (_, logs) = crate::log_redaction::capture_info_logs(async {
        diagnostics.emit_aggregate();
    })
    .await;
    assert!(
        logs.contains(
            r#"kind="release_verification_aggregate" outcome="pass" source="embedded" reason="none" sdk="ts/4.4" app="chat" platform="ios" window=1 total=1"#
        ),
        "{logs}"
    );
    assert!(
        logs.contains(
            r#"kind="release_verification_aggregate" outcome="fallback" source="fetched" reason="bundle-fetch-failed" sdk="rust/5.1" app="work" platform="rust" window=1 total=1"#
        ),
        "{logs}"
    );
}

#[tokio::test]
async fn release_verification_duplicate_and_malformed_headers_collapse_without_failing_requests() {
    let dup_session = test_session(0x75);
    let garbage_session = test_session(0x76);
    let mixed_case_session = test_session(0x77);
    let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(4).unwrap()));
    sessions.insert(Arc::clone(&dup_session.server)).unwrap();
    sessions
        .insert(Arc::clone(&garbage_session.server))
        .unwrap();
    sessions
        .insert(Arc::clone(&mixed_case_session.server))
        .unwrap();

    let dispatches = Arc::new(AtomicUsize::new(0));
    let diagnostics = Arc::new(Diagnostics::for_test());
    let router = request_router_with_diagnostics(
        header_inspection_application(&dispatches),
        sessions,
        Arc::clone(&diagnostics),
    );

    // Two copies of x-maple-release-verification: both stripped, request succeeds, collapses to other.
    let dup_id = RequestId::from_bytes([0x75; 16]);
    let dup_record = seal_request_with_headers(
        &dup_session.client,
        dup_id,
        "/inspect-release-verification",
        vec![
            LogicalHeader::new(
                RELEASE_VERIFICATION_HEADER.into(),
                "outcome=pass; source=embedded; reason=none; sdk=ts/4.4; app=chat; platform=ios"
                    .into(),
            )
            .unwrap(),
            LogicalHeader::new(
                RELEASE_VERIFICATION_HEADER.into(),
                "outcome=fallback; source=fetched; reason=bundle-timeout; sdk=ts/4.4; app=chat; platform=ios"
                    .into(),
            )
            .unwrap(),
        ],
    );
    let records = send_sealed_request(&router, &dup_session, dup_id, dup_record).await;
    assert!(matches!(&records[0], ResponseRecord::Start(start) if start.status() == 200));

    // Oversized garbage header: stripped, request succeeds, collapses to other.
    let garbage_id = RequestId::from_bytes([0x76; 16]);
    let oversized_value = format!("garbage={}", "x".repeat(1024));
    let garbage_record = seal_request_with_headers(
        &garbage_session.client,
        garbage_id,
        "/inspect-release-verification",
        vec![LogicalHeader::new(RELEASE_VERIFICATION_HEADER.into(), oversized_value).unwrap()],
    );
    let records = send_sealed_request(&router, &garbage_session, garbage_id, garbage_record).await;
    assert!(matches!(&records[0], ResponseRecord::Start(start) if start.status() == 200));
    assert_eq!(
        diagnostics.release_verification_total(&ReleaseVerificationReport::other()),
        2
    );
    assert_eq!(dispatches.load(Ordering::SeqCst), 2);

    // Mixed-case logical header name in raw envelope JSON is rejected at envelope decode
    // and never reaches inner handlers.
    let mixed_id = RequestId::from_bytes([0x77; 16]);
    let raw_metadata = r#"{"version":2,"credential":null,"cache_namespace_root":null,"method":"GET","target":"/inspect-release-verification","headers":[{"name":"X-Maple-Release-Verification","value":"outcome=pass; source=embedded; reason=none; sdk=ts/4.4; app=chat; platform=ios"}],"body_present":false}"#;
    let mut raw_envelope = Vec::new();
    raw_envelope.extend_from_slice(&(raw_metadata.len() as u32).to_be_bytes());
    raw_envelope.extend_from_slice(raw_metadata.as_bytes());
    let mixed_record = mixed_case_session
        .client
        .encrypt_request(mixed_id, &raw_envelope)
        .unwrap();
    let records = send_sealed_request(&router, &mixed_case_session, mixed_id, mixed_record).await;
    assert!(matches!(&records[0], ResponseRecord::Start(start) if start.status() == 400));
    assert_eq!(dispatches.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn release_verification_outer_http_header_is_ignored() {
    let test = test_session(0x78);
    let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(2).unwrap()));
    sessions.insert(Arc::clone(&test.server)).unwrap();

    let dispatches = Arc::new(AtomicUsize::new(0));
    let diagnostics = Arc::new(Diagnostics::for_test());
    let router = request_router_with_diagnostics(
        header_inspection_application(&dispatches),
        sessions,
        Arc::clone(&diagnostics),
    );

    let pass_header =
        "outcome=pass; source=embedded; reason=none; sdk=ts/4.4; app=chat; platform=desktop";
    let pass_report = ReleaseVerificationReport::parse(pass_header);

    // Outer HTTP header alone must neither reach inner handlers nor claim the session latch.
    let first_id = RequestId::from_bytes([0x78; 16]);
    let first_record = seal_request_with_headers(
        &test.client,
        first_id,
        "/inspect-release-verification",
        vec![],
    );
    let mut first_request = outer_request(test.server.id(), &test.routing_key, first_record);
    first_request.headers_mut().insert(
        RELEASE_VERIFICATION_HEADER_NAME,
        HeaderValue::from_static(pass_header),
    );
    let records = decrypt_records(
        &test.client,
        first_id,
        router.clone().oneshot(first_request).await.unwrap(),
    )
    .await;
    assert!(matches!(&records[0], ResponseRecord::Start(start) if start.status() == 200));
    assert_eq!(diagnostics.release_verification_total(&pass_report), 0);

    // Subsequent inner encrypted header on the same session still succeeds and records.
    let second_id = RequestId::from_bytes([0x79; 16]);
    let second_record = seal_request_with_headers(
        &test.client,
        second_id,
        "/inspect-release-verification",
        vec![LogicalHeader::new(RELEASE_VERIFICATION_HEADER.into(), pass_header.into()).unwrap()],
    );
    let records = send_sealed_request(&router, &test, second_id, second_record).await;
    assert!(matches!(&records[0], ResponseRecord::Start(start) if start.status() == 200));
    assert_eq!(diagnostics.release_verification_total(&pass_report), 1);
    assert_eq!(dispatches.load(Ordering::SeqCst), 2);
}
