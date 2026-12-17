// Included in gateway::tests. Wire-contract tests for the
// `x-maple-release-verification` header: they rebuild the exact header strings
// the TypeScript and Rust SDK producers format — from the SDKs' own sources
// and version files, not hand-written look-alikes — and drive them through the
// real encrypted gateway, so neither SDK can drift from the gateway's parser
// without a failing test.
//
// The SDK tree sits outside this crate, so its files are read relative to the
// manifest directory. The standalone `services/opensecret` build (the enclave
// flake filters the source to this directory) has no `sdk/` tree; there these
// tests skip with a note. In the monorepo — local development and the os-rust
// CI lane — the sources are always present and the contract is enforced.

use std::path::{Path, PathBuf};

use crate::transport_v2::diagnostics::ReleaseVerificationSdk;

/// One SDK's side of the wire contract, read from its real sources.
struct SdkWireFormat {
    /// The logical header name the SDK sends and the gateway strips.
    header: String,
    /// Wire field order, from the producer's own formatting code.
    fields: Vec<String>,
    /// The producer's segment separator.
    separator: String,
    /// `<family>/<major>.<minor>` from the package's published version.
    sdk_label: String,
    /// Failure categories named in the SDK's own sources.
    categories: Vec<String>,
}

impl SdkWireFormat {
    /// The exact string this SDK's producer formats for one settled report.
    fn report(&self, outcome: &str, source: &str, reason: &str, app: &str) -> String {
        let values = [
            ("outcome", outcome),
            ("source", source),
            ("reason", reason),
            ("sdk", self.sdk_label.as_str()),
            ("app", app),
        ];
        self.fields
            .iter()
            .map(|field| {
                let value = values
                    .iter()
                    .find(|(name, _)| name == field)
                    .unwrap_or_else(|| panic!("unexpected report field {field}"))
                    .1;
                format!("{field}={value}")
            })
            .collect::<Vec<_>>()
            .join(&self.separator)
    }
}

/// The monorepo's `sdk/` tree, when this checkout has one.
fn sdk_tree() -> Option<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdk");
    let is_monorepo = root.join("package.json").is_file();
    if !is_monorepo {
        eprintln!(
            "skipping release-verification wire-contract tests: {} has no sdk package",
            root.display()
        );
        return None;
    }
    Some(root)
}

/// A file from the SDK tree. A partially checked-out tree is a broken
/// contract, not a skip, so it panics rather than staying silent.
fn read_sdk_source(path: &Path) -> String {
    std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()))
}

/// The TypeScript SDK's side: `formatReleaseVerificationReport` in
/// `reportHeader.ts`, the documented categories in `types.ts`, and the
/// package version its label is built from.
fn ts_wire_format(sdk: &Path) -> SdkWireFormat {
    let package_json = read_sdk_source(&sdk.join("package.json"));
    let types = read_sdk_source(&sdk.join("src/lib/releaseEvidence/types.ts"));
    let report_header = read_sdk_source(&sdk.join("src/lib/releaseEvidence/reportHeader.ts"));

    let (fields, separator) = ts_report_fields(&report_header)
        .expect("reportHeader.ts must format the report fields in a template array");
    SdkWireFormat {
        header: assigned_string_literal(&report_header, "RELEASE_VERIFICATION_HEADER")
            .expect("reportHeader.ts must name the report header")
            .to_owned(),
        fields,
        separator,
        sdk_label: wire_sdk_label("ts", &ts_package_version(&package_json)),
        categories: quoted_hyphenated_literals(&types),
    }
}

/// The Rust SDK's side: `format_release_verification_header` and the failure
/// categories `mod.rs` itself defines, plus the crate version its label is
/// built from.
fn rust_wire_format(sdk: &Path) -> SdkWireFormat {
    let cargo_toml = read_sdk_source(&sdk.join("rust/Cargo.toml"));
    let release_verification = read_sdk_source(&sdk.join("rust/src/release_verification/mod.rs"));

    let (fields, separator) = rust_report_fields(&release_verification)
        .expect("mod.rs must format the report header with named fields");
    let header = assigned_string_literal(&release_verification, "RELEASE_VERIFICATION_HEADER")
        .expect("mod.rs must name the report header");
    SdkWireFormat {
        header: header.to_owned(),
        fields,
        separator,
        sdk_label: wire_sdk_label("rust", rust_crate_version(&cargo_toml)),
        // The header-name constant is the one quoted hyphenated literal that
        // is not a failure category.
        categories: quoted_hyphenated_literals(&release_verification)
            .into_iter()
            .filter(|literal| literal != header)
            .collect(),
    }
}

/// The wire fields and separator `reportHeader.ts` formats, read from its
/// template array: [`outcome=${...}`, `source=${...}`, ...].join("; ").
fn ts_report_fields(report_header: &str) -> Option<(Vec<String>, String)> {
    let mut fields = Vec::new();
    let mut rest = report_header;
    while let Some(open) = rest.find('`') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find('`') else { break };
        let member = &rest[..close];
        rest = &rest[close + 1..];
        let Some((field, interpolation)) = member.split_once('=') else {
            continue;
        };
        let is_report_field = interpolation.starts_with("${")
            && !field.is_empty()
            && field.bytes().all(|byte| byte.is_ascii_lowercase());
        if is_report_field {
            fields.push(field.to_owned());
        }
    }
    let join = &report_header[report_header.find(".join(\"")? + ".join(\"".len()..];
    Some((fields, join.split('"').next()?.to_owned()))
}

/// The wire fields and separator of the Rust producer's format literal
/// (`outcome={outcome}; source={source}; ...`), read from its named arguments.
fn rust_report_fields(release_verification: &str) -> Option<(Vec<String>, String)> {
    let mut rest = release_verification;
    let literal = loop {
        let open = rest.find("format!(\"")? + "format!(\"".len();
        rest = &rest[open..];
        let close = rest.find('"')?;
        let literal = &rest[..close];
        if literal.starts_with("outcome=") {
            break literal;
        }
        rest = &rest[close..];
    };

    let mut fields = Vec::new();
    let mut separator = String::new();
    // `outcome={outcome}` and `; source={source}` pieces, split at each `}`.
    for piece in literal.split('}') {
        let Some(open) = piece.rfind('{') else {
            continue;
        };
        let field = &piece[open + 1..];
        let prefix = piece[..open].strip_suffix(&format!("{field}="))?;
        if !fields.is_empty() {
            // The first field has no leading separator; the second names it
            // and the rest must repeat it.
            if separator.is_empty() {
                separator = prefix.to_owned();
            } else if prefix != separator {
                return None;
            }
        }
        fields.push(field.to_owned());
    }
    Some((fields, separator))
}

/// The string literal assigned to `name`, such as the header-name constants
/// both SDKs declare.
fn assigned_string_literal<'a>(source: &'a str, name: &str) -> Option<&'a str> {
    let after = source.split(name).nth(1)?;
    let open = after.find('"')? + 1;
    let literal = &after[open..];
    Some(&literal[..literal.find('"')?])
}

/// Quoted lowercase-hyphenated literals: how both SDKs spell the failure
/// categories their own sources name (for example "bundle-fetch-failed").
/// Scanning the producers' sources keeps this contract honest without
/// duplicating their tables here.
fn quoted_hyphenated_literals(source: &str) -> Vec<String> {
    let mut literals = Vec::new();
    let mut rest = source;
    while let Some(open) = rest.find('"') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find('"') else { break };
        let candidate = &rest[..close];
        rest = &rest[close + 1..];
        let is_category = candidate.contains('-')
            && !candidate.starts_with('-')
            && !candidate.ends_with('-')
            && candidate.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
            });
        let is_new = is_category && !literals.iter().any(|seen| seen == candidate);
        if is_new {
            literals.push(candidate.to_owned());
        }
    }
    literals
}

/// The published version of the TypeScript SDK package.
fn ts_package_version(package_json: &str) -> String {
    let package: serde_json::Value = serde_json::from_str(package_json)
        .expect("sdk/package.json must be valid JSON");
    package
        .get("version")
        .and_then(serde_json::Value::as_str)
        .expect("sdk/package.json must carry a version")
        .to_owned()
}

/// The `[package]` version of the Rust SDK crate, the value its
/// `CARGO_PKG_VERSION` label is built from.
fn rust_crate_version(cargo_toml: &str) -> &str {
    let package = cargo_toml
        .split("[package]")
        .nth(1)
        .and_then(|package| package.split("\n[").next())
        .expect("sdk/rust/Cargo.toml must have a [package] section");
    let version_line = package
        .lines()
        .find(|line| line.starts_with("version = \""))
        .expect("sdk/rust/Cargo.toml must carry a package version");
    version_line
        .split('"')
        .nth(1)
        .expect("the version line must quote the version")
}

/// `<family>/<major>.<minor>` from the package's published version, the way
/// both producers build their label. A version that stops parsing as a label
/// fails the tracked-label assertion in the contract test below.
fn wire_sdk_label(family: &str, version: &str) -> String {
    let mut parts = version.split('.');
    let major = parts.next().unwrap_or_default();
    let minor = parts.next().unwrap_or_default();
    format!("{family}/{major}.{minor}")
}

/// The bundle source a real SDK reports alongside each failure category: no
/// source when no bundle was ever looked up, the bundle being verified when a
/// trust-root refresh fails, and the fetched bundle otherwise.
fn failure_source(category: &str) -> &'static str {
    match category {
        "observation-timeout" | "statement-measurement-mismatch" => "none",
        "trust-refresh-failed" => "embedded",
        _ => "fetched",
    }
}

/// One sealed request carrying `header`, on a session of its own: the
/// once-per-session latch admits only the first report a session sends.
async fn send_release_verification_header(
    router: &Router<()>,
    session: &TestSession,
    marker: u8,
    header: &str,
) {
    let request_id = RequestId::from_bytes([marker; 16]);
    let record = seal_request_with_headers(
        &session.client,
        request_id,
        "/inspect-release-verification",
        vec![LogicalHeader::new(RELEASE_VERIFICATION_HEADER.into(), header.into()).unwrap()],
    );
    let records = send_sealed_request(router, session, request_id, record).await;
    assert!(matches!(&records[0], ResponseRecord::Start(start) if start.status() == 200));
}

#[test]
fn release_verification_sdk_wire_contract_holds_against_gateway() {
    let Some(sdk) = sdk_tree() else { return };
    let ts = ts_wire_format(&sdk);
    let rust = rust_wire_format(&sdk);

    for (family, sdk) in [("ts", &ts), ("rust", &rust)] {
        // Both producers must speak the five-key wire format the gateway
        // parses, under the same logical header name.
        assert_eq!(sdk.header, RELEASE_VERIFICATION_HEADER, "{family} header name");
        assert_eq!(
            sdk.fields,
            ["outcome", "source", "reason", "sdk", "app"],
            "{family} report fields"
        );
        assert_eq!(sdk.separator, "; ", "{family} report separator");

        // The version label must survive as a tracked label, not `other`.
        let pass =
            ReleaseVerificationReport::parse(&sdk.report("pass", "embedded", "none", "chat"));
        assert_eq!(
            pass.sdk,
            ReleaseVerificationSdk::Tracked(sdk.sdk_label.clone()),
            "{family} label"
        );

        // Every failure category the SDK's own sources name must keep its own
        // name through the gateway's allowlist: one that collapsed to `other`
        // would be invisible in CloudWatch aggregates.
        for category in &sdk.categories {
            let fail =
                ReleaseVerificationReport::parse(&sdk.report("fail", "fetched", category, "chat"));
            assert_eq!(
                fail.reason.as_str(),
                category,
                "{family} category {category} collapsed"
            );
        }
    }
}

#[tokio::test]
async fn release_verification_real_sdk_pass_headers_record_without_other_collapses() {
    let Some(sdk) = sdk_tree() else { return };
    let ts = ts_wire_format(&sdk);
    let rust = rust_wire_format(&sdk);

    let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(64).unwrap()));
    let dispatches = Arc::new(AtomicUsize::new(0));
    let diagnostics = Arc::new(Diagnostics::for_test());
    let router = request_router_with_diagnostics(
        header_inspection_application(&dispatches),
        Arc::clone(&sessions),
        Arc::clone(&diagnostics),
    );

    // Every real pass shape: each bundle source the SDKs report, with every
    // app token including the unset-app `other`.
    let sources = ["embedded", "cache", "fetched"];
    let apps = ["chat", "work", "proxy", "other"];
    let mut expected_lines = Vec::new();
    let mut marker = 0x80u8;
    for (family, sdk) in [("ts", &ts), ("rust", &rust)] {
        for source in sources {
            for app in apps {
                let session = test_session(marker);
                sessions.insert(Arc::clone(&session.server)).unwrap();
                let header = sdk.report("pass", source, "none", app);
                send_release_verification_header(&router, &session, marker, &header).await;

                // The gateway must record exactly this report: any field the
                // allowlists collapsed to `other` makes the exact lookup miss.
                let report = ReleaseVerificationReport::parse(&header);
                assert_eq!(report.outcome.as_str(), "pass", "{family} {header}");
                assert_eq!(report.source.as_str(), source, "{family} {header}");
                assert_eq!(report.reason.as_str(), "none", "{family} {header}");
                assert_eq!(
                    report.sdk,
                    ReleaseVerificationSdk::Tracked(sdk.sdk_label.clone()),
                    "{family} {header}"
                );
                assert_eq!(report.app.as_str(), app, "{family} {header}");
                assert_eq!(
                    diagnostics.release_verification_total(&report),
                    1,
                    "{family} {header}"
                );
                expected_lines.push(format!(
                    r#"kind="release_verification_aggregate" outcome="pass" source="{source}" reason="none" sdk="{}" app="{app}" window=1 total=1"#,
                    sdk.sdk_label
                ));
                marker += 1;
            }
        }
    }

    assert_eq!(dispatches.load(Ordering::SeqCst), 24);
    assert_eq!(
        diagnostics.release_verification_total(&ReleaseVerificationReport::other()),
        0,
        "a real SDK pass shape collapsed to other"
    );

    let (_, logs) = crate::log_redaction::capture_info_logs(async {
        diagnostics.emit_aggregate();
    })
    .await;
    for line in expected_lines {
        assert!(logs.contains(&line), "missing aggregate line {line} in {logs}");
    }
}

#[tokio::test]
async fn release_verification_real_sdk_failure_headers_record_without_other_collapses() {
    let Some(sdk) = sdk_tree() else { return };
    let ts = ts_wire_format(&sdk);
    let rust = rust_wire_format(&sdk);

    let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(32).unwrap()));
    let dispatches = Arc::new(AtomicUsize::new(0));
    let diagnostics = Arc::new(Diagnostics::for_test());
    let router = request_router_with_diagnostics(
        header_inspection_application(&dispatches),
        Arc::clone(&sessions),
        Arc::clone(&diagnostics),
    );

    // One header per failure category each SDK's own sources name, in the
    // bundle-source shape a real client reports for that category, including
    // the `trust-refresh-failed` fold.
    let mut expected_lines = Vec::new();
    let mut marker = 0xC0u8;
    for (family, sdk) in [("ts", &ts), ("rust", &rust)] {
        for category in &sdk.categories {
            let session = test_session(marker);
            sessions.insert(Arc::clone(&session.server)).unwrap();
            let header = sdk.report("fail", failure_source(category), category, "work");
            send_release_verification_header(&router, &session, marker, &header).await;

            let report = ReleaseVerificationReport::parse(&header);
            assert_eq!(report.outcome.as_str(), "fail", "{family} {header}");
            assert_eq!(
                report.source.as_str(),
                failure_source(category),
                "{family} {header}"
            );
            assert_eq!(report.reason.as_str(), category, "{family} {header}");
            assert_eq!(
                report.sdk,
                ReleaseVerificationSdk::Tracked(sdk.sdk_label.clone()),
                "{family} {header}"
            );
            assert_eq!(report.app.as_str(), "work", "{family} {header}");
            assert_eq!(
                diagnostics.release_verification_total(&report),
                1,
                "{family} {header}"
            );
            expected_lines.push(format!(
                r#"kind="release_verification_aggregate" outcome="fail" source="{}" reason="{category}" sdk="{}" app="work" window=1 total=1"#,
                failure_source(category),
                sdk.sdk_label
            ));
            marker += 1;
        }
    }

    let expected_failures = ts.categories.len() + rust.categories.len();
    assert_eq!(dispatches.load(Ordering::SeqCst), expected_failures);
    assert_eq!(
        diagnostics.release_verification_total(&ReleaseVerificationReport::other()),
        0,
        "a real SDK failure shape collapsed to other"
    );

    let (_, logs) = crate::log_redaction::capture_info_logs(async {
        diagnostics.emit_aggregate();
    })
    .await;
    for line in expected_lines {
        assert!(logs.contains(&line), "missing aggregate line {line} in {logs}");
    }
}
