//! Real HTTP smoke client, invoked only by scripts/test-recovery-flow.sh. It
//! opens a V3 session and sends Transport V2 requests through it.
//! Local mock attestation and a disposable email-proof fixture are intentional;
//! this is not an SDK or Nitro attestation verifier.
use crate::{
    db::{setup_test_db, DBConnection},
    models::{
        org_projects::OrgProject,
        password_reset::{NewPasswordResetRequest, PasswordResetRequest},
        users::User,
    },
    seed_wrapping::password_reset_code_mac,
    transport_v2::{
        crypto::SessionSecrets,
        envelope::{Credential, CredentialKind, LogicalHeader, RequestEnvelope, RequestId},
        framing::ResponseRecord,
        handshake_v3::test_client::ClientHello,
    },
};
use base64::{engine::general_purpose::STANDARD, Engine};
use diesel::{ExpressionMethods, OptionalExtension, QueryDsl, RunQueryDsl};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

struct Client {
    http: reqwest::Client,
    url: String,
    secrets: SessionSecrets,
    routing: String,
}

impl Client {
    async fn connect(url: String) -> Self {
        let parsed = reqwest::Url::parse(&url).expect("local URL required");
        assert_eq!(parsed.scheme(), "http");
        assert_eq!(parsed.host_str(), Some("127.0.0.1"));
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap();
        let challenge = crate::encrypt::generate_random::<32>();
        let routing = STANDARD.encode(challenge);
        let client_hello = ClientHello::new(challenge);
        let response = http
            .post(format!("{url}/v3/session"))
            .header("content-type", "application/json")
            .header("x-opensecret-routing-key", &routing)
            .body(client_hello.request_body.clone())
            .send()
            .await
            .expect("session HTTP request");
        assert_eq!(response.status().as_u16(), 200, "session status");
        let response: Value = response.json().await.unwrap();
        assert_eq!(response["version"], 3, "session version");
        let server_hello = STANDARD
            .decode(response["server_hello"].as_str().unwrap())
            .unwrap();
        let cose: serde_cbor::Value = serde_cbor::from_slice(
            &STANDARD
                .decode(response["attestation_document"].as_str().unwrap())
                .unwrap(),
        )
        .unwrap();
        let serde_cbor::Value::Array(cose) = cose else {
            panic!("local mock COSE array required")
        };
        let serde_cbor::Value::Bytes(payload) = &cose[2] else {
            panic!("COSE payload required")
        };
        let serde_cbor::Value::Map(document) = serde_cbor::from_slice(payload).unwrap() else {
            panic!("attestation map required")
        };
        let field = |name: &str| document.get(&serde_cbor::Value::Text(name.into())).unwrap();
        let bytes_field = |name: &str| match field(name) {
            serde_cbor::Value::Bytes(bytes) => bytes.clone(),
            _ => panic!("attestation bytes required"),
        };
        assert!(bytes_field("nonce") == challenge, "challenge binding");
        assert!(
            *field("public_key") == serde_cbor::Value::Null,
            "a V3 attestation carries no public key"
        );
        let session = client_hello.finish(&server_hello);
        assert!(
            bytes_field("user_data") == session.attestation_user_data,
            "transcript binding"
        );
        let secrets = session.secrets;
        assert!(
            response["session_id"].as_str().unwrap() == secrets.session_id().to_string(),
            "session binding"
        );
        Self {
            http,
            url,
            secrets,
            routing,
        }
    }

    async fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        token: Option<&str>,
        expected: u16,
    ) -> Value {
        self.raw(
            method,
            path,
            body.map(|v| v.to_string().into_bytes()),
            token.map(|t| Credential::new(CredentialKind::Bearer, t.into()).unwrap()),
            expected,
        )
        .await
    }

    async fn refresh(&self, refresh_token: &str) -> Value {
        self.raw(
            "POST",
            "/refresh",
            None,
            Some(Credential::new(CredentialKind::Resumption, refresh_token.into()).unwrap()),
            200,
        )
        .await
    }

    async fn call_with_headers(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        token: Option<&str>,
        expected: u16,
    ) -> (Value, Vec<(String, String)>) {
        self.raw_with_headers(
            method,
            path,
            body.map(|v| v.to_string().into_bytes()),
            token.map(|t| Credential::new(CredentialKind::Bearer, t.into()).unwrap()),
            expected,
        )
        .await
    }

    async fn raw(
        &self,
        method: &str,
        path: &str,
        body: Option<Vec<u8>>,
        credential: Option<Credential>,
        expected: u16,
    ) -> Value {
        self.raw_with_headers(method, path, body, credential, expected)
            .await
            .0
    }

    async fn raw_with_headers(
        &self,
        method: &str,
        path: &str,
        body: Option<Vec<u8>>,
        credential: Option<Credential>,
        expected: u16,
    ) -> (Value, Vec<(String, String)>) {
        let id = RequestId::random();
        let envelope = RequestEnvelope::new(
            id,
            credential,
            None,
            method.into(),
            path.into(),
            vec![LogicalHeader::new("content-type".into(), "application/json".into()).unwrap()],
            body,
        )
        .unwrap();
        let sealed = self
            .secrets
            .encrypt_request(id, &envelope.encode().unwrap())
            .unwrap();
        let response = self
            .http
            .post(format!("{}/v2/request", self.url))
            .header("content-type", "application/octet-stream")
            .header("x-session-id", self.secrets.session_id().to_string())
            .header("x-opensecret-routing-key", &self.routing)
            .body(sealed)
            .send()
            .await
            .expect("encrypted HTTP request");
        assert_eq!(
            response.status().as_u16(),
            200,
            "outer carrier status for {method} {path}"
        );
        assert_eq!(
            response.headers()["content-type"],
            "application/octet-stream"
        );
        let bytes = response.bytes().await.unwrap();
        assert!(bytes.len() < 1024 * 1024, "bounded smoke response");
        let mut remaining = bytes.as_ref();
        let mut status = None;
        let mut response_headers = Vec::new();
        let mut ended = false;
        let mut plaintext = Vec::new();
        let mut sequence = 0;
        while !remaining.is_empty() {
            assert!(!ended && remaining.len() >= 4, "framing/terminal order");
            let length = u32::from_be_bytes(remaining[..4].try_into().unwrap()) as usize;
            assert!(length <= remaining.len() - 4, "complete frame");
            let opened = self
                .secrets
                .decrypt_response(id, sequence, &remaining[4..4 + length])
                .unwrap();
            match ResponseRecord::decode(&opened).unwrap() {
                ResponseRecord::Start(head) => {
                    assert!(status.is_none() && sequence == 0);
                    status = Some(head.status());
                    response_headers = head
                        .headers()
                        .iter()
                        .map(|h| (h.name().to_ascii_lowercase(), h.value().to_owned()))
                        .collect();
                }
                ResponseRecord::Chunk(chunk) => {
                    assert!(status.is_some());
                    plaintext.extend_from_slice(&chunk);
                }
                ResponseRecord::End => {
                    assert!(status.is_some());
                    ended = true;
                }
                ResponseRecord::Error { .. } => {
                    panic!("unexpected authenticated transport failure")
                }
            }
            sequence += 1;
            remaining = &remaining[4 + length..];
        }
        assert!(ended, "authenticated terminal record required");
        assert_eq!(
            status,
            Some(expected),
            "logical status for {method} {path} (body={})",
            String::from_utf8_lossy(&plaintext)
        );
        let value = serde_json::from_slice(&plaintext).unwrap_or(Value::Null);
        if expected == 400 {
            assert!(
                value == json!({"status":400,"message":"Bad Request"}),
                "sanitized error for {path}"
            );
        }
        if expected == 500 {
            assert!(
                value == json!({"status":500,"message":"Internal server error"}),
                "sanitized storage error for {path}"
            );
        }
        (value, response_headers)
    }
}

struct Fixture {
    db: Arc<dyn DBConnection + Send + Sync>,
    project: OrgProject,
    user: User,
    root: Vec<u8>,
    secrets: Vec<String>,
    requests_sent: usize,
}

impl Fixture {
    // Exercise real initiation, including its email cap. The remaining recovery
    // scenarios use local proof rows once that cap prevents creating a request.
    // No email credentials are used; every proof uses a known random code MAC.
    async fn proof(&mut self, client: &Client) -> Value {
        use crate::models::schema::password_reset_requests as r;
        let secret = Uuid::new_v4().to_string();
        // The persisted MAC binds the issued uppercase code. A lowercase
        // UUID would never match the normalized value submitted over HTTP.
        let code = crate::generate_alphanumeric_code();
        let hash = crate::generate_reset_hash(secret.clone());
        client
            .call(
                "POST",
                "/password-reset/request",
                Some(json!({
                    "email":self.user.email,"hashed_secret":hash,"client_id":self.project.client_id
                })),
                None,
                200,
            )
            .await;
        self.requests_sent += 1;
        let conn = &mut self.db.get_pool().get().unwrap();
        let row = r::table
            .filter(r::user_id.eq(self.user.uuid))
            .filter(r::hashed_secret.eq(&hash))
            .first::<PasswordResetRequest>(conn)
            .optional()
            .expect("reset request lookup should succeed");
        let mac =
            password_reset_code_mac(&self.root, self.project.id, self.user.uuid, &code).unwrap();
        let row = if self.requests_sent <= 5 {
            row.expect("an admitted initiation must create the reset row")
        } else {
            assert!(
                row.is_none(),
                "throttled initiation must not create a reset row"
            );
            NewPasswordResetRequest::new(self.user.uuid, hash, mac.to_vec(), 24)
                .insert(conn)
                .expect("local recovery proof fixture should insert")
        };
        assert_eq!(
            diesel::update(
                r::table
                    .filter(r::id.eq(row.id))
                    .filter(r::user_id.eq(self.user.uuid))
            )
            .set(r::encrypted_code.eq(mac.to_vec()))
            .execute(conn)
            .unwrap(),
            1
        );
        self.secrets.extend([secret.clone(), code.clone()]);
        json!({"email":self.user.email,"alphanumeric_code":code,"plaintext_secret":secret,"client_id":self.project.client_id})
    }

    fn remember(&mut self, value: &Value) {
        for key in ["recovery_code", "access_token", "refresh_token", "mnemonic"] {
            if let Some(secret) = value[key].as_str() {
                self.secrets.push(secret.into());
            }
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.db.delete_user(&self.user);
    }
}

fn complete(proof: &Value, password: &str, code: &str) -> Value {
    json!({"proof":proof,"new_password":password,"mode":{"preserve":{"recovery_code":code}}})
}

#[tokio::test]
#[ignore = "explicit loopback HTTP smoke; run scripts/test-recovery-flow.sh"]
async fn encrypted_account_flow() {
    crate::http_client::install_crypto_provider()
        .expect("failed to configure a Rustls aws-lc-rs crypto provider");
    let url = std::env::var("RECOVERY_SMOKE_URL").expect("use the smoke script");
    let database_url =
        std::env::var("RECOVERY_SMOKE_DATABASE_URL").expect("disposable database required");
    let database = reqwest::Url::parse(&database_url).unwrap();
    assert_eq!(database.host_str(), Some("127.0.0.1"));
    assert!(database.path().starts_with("/opensecret_recovery_"));
    let root = hex::decode(std::env::var("ENCLAVE_SECRET_MOCK").unwrap()).unwrap();
    let db = setup_test_db(database_url);
    let conn = &mut db.get_pool().get().unwrap();
    use crate::models::schema::org_projects;
    let project = org_projects::table
        .filter(org_projects::status.eq("active"))
        .order(org_projects::id.asc())
        .first::<OrgProject>(conn)
        .unwrap();
    let client = Client::connect(url).await;
    let email = format!("recovery-smoke-{}@local.test", Uuid::new_v4());
    let password = format!("Recovery-smoke-{}", Uuid::new_v4());
    let next_password = format!("Recovery-next-{}", Uuid::new_v4());
    let auth = client
        .call(
            "POST",
            "/register",
            Some(json!({"email":email,"password":password,
        "client_id":project.client_id,"name":"Recovery smoke"})),
            None,
            200,
        )
        .await;
    let user = db.get_user_by_email(email.clone(), project.id).unwrap();
    let mut fixture = Fixture {
        db,
        project,
        user,
        root,
        secrets: vec![password.clone(), next_password.clone()],
        requests_sent: 0,
    };
    fixture.remember(&auth);
    let old_token = auth["access_token"].as_str().unwrap();
    let old_refresh = auth["refresh_token"].as_str().unwrap();
    let base = "/protected/recovery-code";
    let options = "/password-reset/v2/options";
    let completion = "/password-reset/v2/complete";
    let status = client.call("GET", base, None, Some(old_token), 200).await;
    assert!(status == json!({"enrolled":false,"issued_at":null,"last_used_at":null,"use_count":0}));
    for (method, path, body) in [
        ("GET", base, None),
        (
            "POST",
            "/protected/recovery-code/enroll",
            Some(json!({"current_password":password})),
        ),
        (
            "POST",
            "/protected/recovery-code/rotate",
            Some(json!({"current_password":password})),
        ),
        ("DELETE", base, Some(json!({"current_password":password}))),
    ] {
        client.call(method, path, body.clone(), None, 401).await;
        client
            .raw(
                method,
                path,
                body.clone().map(|b| b.to_string().into_bytes()),
                Some(
                    Credential::new(CredentialKind::ApiKey, "test-not-a-user-jwt".into()).unwrap(),
                ),
                401,
            )
            .await;
        if method != "GET" {
            client
                .call(
                    method,
                    path,
                    Some(json!({"current_password":"wrong"})),
                    Some(old_token),
                    401,
                )
                .await;
            for invalid in [
                json!({}),
                json!({"current_password":null}),
                json!({"current_password":42}),
            ] {
                client
                    .call(method, path, Some(invalid), Some(old_token), 400)
                    .await;
            }
        }
    }
    client
        .call(
            "POST",
            "/protected/recovery-code/rotate",
            Some(json!({"current_password":password})),
            Some(old_token),
            400,
        )
        .await;
    let enroll = client
        .call(
            "POST",
            "/protected/recovery-code/enroll",
            Some(json!({"current_password":password})),
            Some(old_token),
            200,
        )
        .await;
    fixture.remember(&enroll);
    let code = enroll["recovery_code"].as_str().unwrap();
    assert!(crate::recovery_code::RecoveryCode::parse(code).is_ok());
    client
        .call(
            "POST",
            "/protected/recovery-code/enroll",
            Some(json!({"current_password":password})),
            Some(old_token),
            409,
        )
        .await;
    assert_eq!(
        client.call("GET", base, None, Some(old_token), 200).await["enrolled"],
        true
    );
    let data = format!("private-recovery-marker-{}", Uuid::new_v4());
    fixture.secrets.push(data.clone());
    // The KV API is retired; user instructions are the live user-key
    // encrypted store that the destructive reset clears.
    let instruction = client
        .call(
            "POST",
            "/v1/instructions",
            Some(json!({"name":"recovery-smoke","prompt":data})),
            Some(old_token),
            200,
        )
        .await;
    let instruction_path = format!("/v1/instructions/{}", instruction["id"].as_str().unwrap());
    let private = client
        .call("GET", "/protected/private_key", None, Some(old_token), 200)
        .await;
    fixture.remember(&private);
    println!("PASS registration, JWT/API-key boundaries, password step-up, enrollment and encrypted storage");

    let proof = fixture.proof(&client).await;
    let expired = fixture.proof(&client).await;
    use crate::models::schema::password_reset_requests as reset_rows;
    diesel::update(
        reset_rows::table
            .filter(reset_rows::user_id.eq(fixture.user.uuid))
            .filter(reset_rows::hashed_secret.eq(crate::generate_reset_hash(
                expired["plaintext_secret"].as_str().unwrap().into(),
            ))),
    )
    .set(reset_rows::expiration_time.eq(chrono::Utc::now() - chrono::Duration::seconds(1)))
    .execute(conn)
    .unwrap();
    client
        .call("POST", options, Some(json!({"proof":expired})), None, 400)
        .await;
    client
        .call(
            "POST",
            completion,
            Some(complete(&expired, &next_password, code)),
            None,
            400,
        )
        .await;
    for raw in [b"{".to_vec(), b"null".to_vec(), b"[]".to_vec(),
        format!("{{\"proof\":{},\"new_password\":\"one\",\"new_password\":\"two\",\"mode\":{{\"destructive\":{{\"acknowledge_data_loss\":true}}}}}}", proof).into_bytes()] {
        client.raw("POST",completion,Some(raw),None,400).await;
    }
    for _ in 0..2 {
        assert!(
            client
                .call("POST", options, Some(json!({"proof":proof})), None, 200)
                .await
                == json!({"recovery_enrolled":true,"passkeys_enrolled":false,"destructive_reset_available":true})
        );
    }
    for key in [
        "email",
        "alphanumeric_code",
        "plaintext_secret",
        "client_id",
    ] {
        let mut bad = proof.clone();
        bad[key] = json!(if key == "client_id" {
            Uuid::new_v4().to_string()
        } else {
            "wrong@local.test".into()
        });
        client
            .call("POST", options, Some(json!({"proof":bad})), None, 400)
            .await;
        client
            .call(
                "POST",
                completion,
                Some(complete(&bad, &next_password, code)),
                None,
                400,
            )
            .await;
    }
    for invalid in [
        "".into(),
        "MPLRC1-bad".into(),
        format!("MPLRC1{}é{}", "0".repeat(51), "0".repeat(7)),
        " ".repeat(257),
        format!(
            "{}{}",
            &code[..code.len() - 1],
            if code.ends_with('0') { "1" } else { "0" }
        ),
    ] {
        client
            .call(
                "POST",
                completion,
                Some(complete(&proof, &next_password, &invalid)),
                None,
                400,
            )
            .await;
        client
            .call("POST", options, Some(json!({"proof":proof})), None, 200)
            .await;
    }
    for mode in [
        json!(null),
        json!({"preserve":{}}),
        json!({"destructive":{"acknowledge_data_loss":false}}),
        json!({"destructive":{"acknowledge_data_loss":"true"}}),
        json!({"destructive":{"acknowledge_data_loss":true,"recovery_code":code}}),
        json!({"preserve":{"recovery_code":code},"destructive":{"acknowledge_data_loss":true}}),
    ] {
        client
            .call(
                "POST",
                completion,
                Some(json!({"proof":proof,"new_password":next_password,"mode":mode})),
                None,
                400,
            )
            .await;
    }
    for value in [json!(code), json!(""), json!(null), json!(42), json!({})] {
        let mut legacy = proof.clone();
        legacy["new_password"] = json!(next_password);
        legacy["recovery_code"] = value;
        client
            .call("POST", "/password-reset/confirm", Some(legacy), None, 400)
            .await;
    }
    let wrap = fixture
        .db
        .get_recovery_wrap(fixture.user.uuid)
        .unwrap()
        .unwrap();
    // Invalid stored sizes are server integrity failures, not recovery guesses.
    // Exercise their encrypted error contract and verify the same proof remains
    // usable once the test fixture is restored.
    use crate::models::schema::user_seed_wrappings as wraps;
    for (hash, seed) in [
        (vec![0u8; 31], wrap.seed_enc.clone()),
        (vec![0u8; 33], wrap.seed_enc.clone()),
        (wrap.credential_lookup_hash.clone(), vec![0u8; 27]),
        (wrap.credential_lookup_hash.clone(), vec![0u8; 244]),
    ] {
        diesel::update(wraps::table.find(wrap.id))
            .set((
                wraps::credential_lookup_hash.eq(&hash),
                wraps::seed_enc.eq(&seed),
            ))
            .execute(conn)
            .unwrap();
        client
            .call("POST", options, Some(json!({"proof":proof})), None, 500)
            .await;
        client
            .call(
                "POST",
                completion,
                Some(complete(&proof, &next_password, code)),
                None,
                500,
            )
            .await;
        client.call("GET", base, None, Some(old_token), 500).await;
        client
            .call(
                "POST",
                "/protected/recovery-code/enroll",
                Some(json!({"current_password":password})),
                Some(old_token),
                500,
            )
            .await;
        client
            .call(
                "POST",
                "/protected/recovery-code/rotate",
                Some(json!({"current_password":password})),
                Some(old_token),
                500,
            )
            .await;
        let current_user = fixture.db.get_user_by_uuid(fixture.user.uuid).unwrap();
        assert!(
            current_user.password_enc == fixture.user.password_enc,
            "storage error must not change the password"
        );
        let still_stored = wraps::table
            .find(wrap.id)
            .first::<crate::models::user_seed_wrappings::UserSeedWrapping>(conn)
            .unwrap();
        assert!(
            still_stored.seed_enc == seed && still_stored.credential_lookup_hash == hash,
            "storage error must not mutate recovery state"
        );
    }
    diesel::update(wraps::table.find(wrap.id))
        .set((
            wraps::credential_lookup_hash.eq(&wrap.credential_lookup_hash),
            wraps::seed_enc.eq(&wrap.seed_enc),
        ))
        .execute(conn)
        .unwrap();
    client
        .call("POST", options, Some(json!({"proof":proof})), None, 200)
        .await;
    println!("PASS invalid stored sizes return encrypted server errors without consuming proof or mutating credentials");
    let sibling = fixture.proof(&client).await;
    let recovered = client
        .call(
            "POST",
            completion,
            Some(complete(
                &proof,
                &next_password,
                &code.to_ascii_lowercase().replace('-', " "),
            )),
            None,
            200,
        )
        .await;
    fixture.remember(&recovered);
    let token = recovered["access_token"].as_str().unwrap();
    for used in [&proof, &sibling] {
        client
            .call("POST", options, Some(json!({"proof":used})), None, 400)
            .await;
        client
            .call(
                "POST",
                completion,
                Some(complete(used, &next_password, code)),
                None,
                400,
            )
            .await;
    }
    client.call("GET", base, None, Some(old_token), 401).await;
    client
        .raw(
            "POST",
            "/refresh",
            None,
            Some(Credential::new(CredentialKind::Resumption, old_refresh.into()).unwrap()),
            401,
        )
        .await;
    let refreshed = client
        .raw(
            "POST",
            "/refresh",
            None,
            Some(
                Credential::new(
                    CredentialKind::Resumption,
                    recovered["refresh_token"].as_str().unwrap().into(),
                )
                .unwrap(),
            ),
            200,
        )
        .await;
    fixture.remember(&refreshed);
    client
        .call(
            "POST",
            "/login",
            Some(json!({"email":email,"password":password,"client_id":fixture.project.client_id})),
            None,
            401,
        )
        .await;
    let login = client.call("POST","/login",Some(json!({"email":email,"password":next_password,"client_id":fixture.project.client_id})),None,200).await;
    fixture.remember(&login);
    assert!(
        client
            .call("GET", "/protected/private_key", None, Some(token), 200)
            .await
            == private,
        "seed identity preserved"
    );
    assert!(
        client
            .call("GET", &instruction_path, None, Some(token), 200)
            .await["prompt"]
            == json!(data),
        "encrypted data readable"
    );
    let after = fixture
        .db
        .get_recovery_wrap(fixture.user.uuid)
        .unwrap()
        .unwrap();
    assert!(
        wrap.id == after.id && wrap.seed_enc == after.seed_enc,
        "recovery wrap unchanged"
    );
    assert_eq!(
        after.recovery_use_count,
        wrap.recovery_use_count + 1,
        "the preserving reset must be counted as a use"
    );
    assert!(
        after.recovery_last_used_at.is_some(),
        "the preserving reset must stamp the last-used time"
    );
    println!("PASS proof permutations, malformed/checksum/Unicode codes, explicit modes, legacy guard, preserving reset and token lifecycle");

    // A trailing newline is character noise, not a file-body extraction request.
    let newline_proof = fixture.proof(&client).await;
    let newline_reset = client
        .call(
            "POST",
            completion,
            Some(complete(
                &newline_proof,
                &next_password,
                &format!("{code}\n"),
            )),
            None,
            200,
        )
        .await;
    fixture.remember(&newline_reset);
    println!("PASS trailing-newline recovery completion");

    // A new HTTP session proves re-entry and that no client-local continuation is required.
    let client = Client::connect(client.url.clone()).await;
    let proof = fixture.proof(&client).await;
    let reused = client
        .call(
            "POST",
            completion,
            Some(complete(&proof, &next_password, code)),
            None,
            200,
        )
        .await;
    fixture.remember(&reused);
    let token = reused["access_token"].as_str().unwrap();
    let rotated = client
        .call(
            "POST",
            "/protected/recovery-code/rotate",
            Some(json!({"current_password":next_password})),
            Some(token),
            200,
        )
        .await;
    fixture.remember(&rotated);
    let new_code = rotated["recovery_code"].as_str().unwrap();
    assert!(new_code != code);
    let wrong_proof = fixture.proof(&client).await;
    let good_proof = fixture.proof(&client).await;
    client
        .call(
            "POST",
            completion,
            Some(complete(&wrong_proof, &next_password, code)),
            None,
            400,
        )
        .await;
    client
        .call(
            "POST",
            options,
            Some(json!({"proof":wrong_proof})),
            None,
            400,
        )
        .await;
    client
        .call(
            "POST",
            options,
            Some(json!({"proof":good_proof})),
            None,
            200,
        )
        .await;
    let reset = client
        .call(
            "POST",
            completion,
            Some(complete(&good_proof, &next_password, new_code)),
            None,
            200,
        )
        .await;
    fixture.remember(&reset);
    let token = reset["access_token"].as_str().unwrap();
    for _ in 0..2 {
        client
            .call(
                "DELETE",
                base,
                Some(json!({"current_password":next_password})),
                Some(token),
                200,
            )
            .await;
    }
    assert_eq!(
        client.call("GET", base, None, Some(token), 200).await["enrolled"],
        false
    );
    let proof = fixture.proof(&client).await;
    client
        .call(
            "POST",
            completion,
            Some(complete(&proof, &next_password, new_code)),
            None,
            400,
        )
        .await;
    assert_eq!(
        client
            .call("POST", options, Some(json!({"proof":proof})), None, 200)
            .await["recovery_enrolled"],
        false
    );
    // Re-enroll, then choose explicit destruction: code and encrypted data must disappear.
    let reenrolled = client
        .call(
            "POST",
            "/protected/recovery-code/enroll",
            Some(json!({"current_password":next_password})),
            Some(token),
            200,
        )
        .await;
    fixture.remember(&reenrolled);
    let destroyed = client
        .call(
            "POST",
            completion,
            Some(json!({"proof":proof,"new_password":password,
        "mode":{"destructive":{"acknowledge_data_loss":true}}})),
            None,
            200,
        )
        .await;
    fixture.remember(&destroyed);
    let token = destroyed["access_token"].as_str().unwrap();
    assert_eq!(
        client.call("GET", base, None, Some(token), 200).await["enrolled"],
        false
    );
    assert!(
        client
            .call("GET", "/protected/private_key", None, Some(token), 200)
            .await
            != private
    );
    assert!(fixture
        .db
        .get_recovery_wrap(fixture.user.uuid)
        .unwrap()
        .is_none());
    use crate::models::schema::user_instructions;
    assert_eq!(
        user_instructions::table
            .filter(user_instructions::user_id.eq(fixture.user.uuid))
            .count()
            .get_result::<i64>(conn)
            .unwrap(),
        0
    );
    client.call("POST",completion,Some(json!({"proof":proof,"new_password":password,"mode":{"destructive":{"acknowledge_data_loss":true}}})),None,400).await;
    println!("PASS code reuse, rotation, selected-proof consumption, disable/re-enroll, destructive cleanup and replay");

    // The old-client one-shot payload still works without recovery material,
    // even for an enrolled account, and remains deliberately destructive.
    let legacy_enroll = client
        .call(
            "POST",
            "/protected/recovery-code/enroll",
            Some(json!({"current_password":password})),
            Some(token),
            200,
        )
        .await;
    fixture.remember(&legacy_enroll);
    let mut legacy = fixture.proof(&client).await;
    legacy["new_password"] = json!(next_password);
    client
        .call("POST", "/password-reset/confirm", Some(legacy), None, 200)
        .await;
    let login = client.call("POST","/login",Some(json!({"email":email,"password":next_password,"client_id":fixture.project.client_id})),None,200).await;
    fixture.remember(&login);
    assert_eq!(
        client
            .call("GET", base, None, login["access_token"].as_str(), 200)
            .await["enrolled"],
        false
    );
    println!("PASS legacy destructive reset compatibility for enrolled users");

    if let Ok(path) = std::env::var("RECOVERY_SMOKE_LOG") {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let log = std::fs::read_to_string(path).expect("owned backend log");
        for secret in &fixture.secrets {
            assert!(
                secret.len() >= 8 && !log.contains(secret),
                "sensitive value appeared in backend log"
            );
        }
        assert!(!log.contains("panicked at"), "backend panic in smoke run");
        println!("PASS runtime log scan for generated credentials, codes, tokens and private data");
    }
}

/// Real two-binary rolling-upgrade rehearsal driven against live local
/// `origin/master` and candidate `opensecret` processes sharing one disposable
/// PostgreSQL database.
#[tokio::test]
#[ignore = "requires live local binaries configured via COMPAT_* env vars"]
async fn two_binary_rolling_upgrade_rehearsal() {
    use crate::models::schema::org_projects;
    use crate::passkeys::test_authenticator::{SoftwareAuthenticator, SoftwareCurve};

    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let phase = std::env::var("COMPAT_PHASE").expect("COMPAT_PHASE required");
    let db_url = std::env::var("COMPAT_DATABASE_URL").expect("COMPAT_DATABASE_URL required");
    let root = hex::decode(std::env::var("ENCLAVE_SECRET_MOCK").expect("ENCLAVE_SECRET_MOCK"))
        .expect("hex ENCLAVE_SECRET_MOCK");
    let db = setup_test_db(db_url);
    let project = {
        let conn = &mut db.get_pool().get().unwrap();
        org_projects::table
            .filter(org_projects::status.eq("active"))
            .order(org_projects::id.asc())
            .first::<OrgProject>(conn)
            .expect("active project")
    };

    let make_reset_proof = |user_id: Uuid, email: &str| -> Value {
        let code = crate::generate_alphanumeric_code();
        let secret = Uuid::new_v4().to_string();
        let mac = password_reset_code_mac(&root, project.id, user_id, &code).unwrap();
        db.create_password_reset_request(NewPasswordResetRequest::new(
            user_id,
            crate::generate_reset_hash(secret.clone()),
            mac.to_vec(),
            1,
        ))
        .unwrap();
        json!({
            "email": email,
            "alphanumeric_code": code,
            "plaintext_secret": secret,
            "client_id": project.client_id,
        })
    };

    let assert_first_enroll_closed = |headers: &[(String, String)]| {
        assert!(
            headers.iter().any(|(name, val)| {
                name == crate::ERROR_CODE_HEADER
                    && val == crate::PASSKEY_FIRST_ENROLLMENT_DISABLED_ERROR_CODE
            }),
            "expected x-opensecret-error-code: passkey_first_enrollment_disabled, got {headers:?}"
        );
    };

    if phase == "mixed_closed" {
        let master_url = std::env::var("COMPAT_MASTER_URL").expect("COMPAT_MASTER_URL");
        let cand_url =
            std::env::var("COMPAT_CANDIDATE_CLOSED_URL").expect("COMPAT_CANDIDATE_CLOSED_URL");

        let health_check = |url: String| async move {
            reqwest::Client::builder()
                .no_proxy()
                .build()
                .unwrap()
                .get(format!("{url}/health-check"))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        };
        let health = health_check(cand_url.clone()).await;
        assert_eq!(health["status"], "pass");
        assert_eq!(health["in_flight_first_enrollments"], 0);
        // The drain counter ships with passkeys, so its absence proves the
        // master endpoint really runs the older binary.
        let master_health = health_check(master_url.clone()).await;
        assert_eq!(master_health["status"], "pass");
        assert!(
            master_health.get("in_flight_first_enrollments").is_none(),
            "COMPAT_MASTER_URL must serve an origin/master binary: {master_health}"
        );

        let master = Client::connect(master_url).await;
        let cand = Client::connect(cand_url).await;

        // User A registered on origin/master: refresh & use across both servers.
        let email_a = format!("compat-a-{}@example.com", Uuid::new_v4());
        let pw_a1 = format!("CompatA1!{}", Uuid::new_v4().simple());
        let pw_a2 = format!("CompatA2!{}", Uuid::new_v4().simple());
        let pw_a3 = format!("CompatA3!{}", Uuid::new_v4().simple());
        let reg_a = master
            .call(
                "POST",
                "/register",
                Some(json!({
                    "name": "Compat A",
                    "email": email_a,
                    "password": pw_a1,
                    "client_id": project.client_id,
                })),
                None,
                200,
            )
            .await;
        let user_a_id = Uuid::parse_str(reg_a["id"].as_str().unwrap()).unwrap();
        cand.call(
            "GET",
            "/protected/user",
            None,
            reg_a["access_token"].as_str(),
            200,
        )
        .await;
        let ref_a_cand = cand.refresh(reg_a["refresh_token"].as_str().unwrap()).await;
        master
            .call(
                "GET",
                "/protected/user",
                None,
                ref_a_cand["access_token"].as_str(),
                200,
            )
            .await;
        let ref_a_master = master
            .refresh(ref_a_cand["refresh_token"].as_str().unwrap())
            .await;
        cand.call(
            "GET",
            "/protected/user",
            None,
            ref_a_master["access_token"].as_str(),
            200,
        )
        .await;

        // Enroll recovery on master, preserving reset on candidate, destructive reset on master.
        let rec_a = master
            .call(
                "POST",
                "/protected/recovery-code/enroll",
                Some(json!({ "current_password": pw_a1 })),
                ref_a_master["access_token"].as_str(),
                200,
            )
            .await;
        let code_a = rec_a["recovery_code"].as_str().unwrap();
        let proof_a1 = make_reset_proof(user_a_id, &email_a);
        let pres_a = cand
            .call(
                "POST",
                "/password-reset/v2/complete",
                Some(json!({
                    "proof": proof_a1,
                    "new_password": pw_a2,
                    "mode": { "preserve": { "recovery_code": code_a } },
                })),
                None,
                200,
            )
            .await;
        master
            .call(
                "GET",
                "/protected/user",
                None,
                pres_a["access_token"].as_str(),
                200,
            )
            .await;
        let proof_a2 = make_reset_proof(user_a_id, &email_a);
        let dest_a = master
            .call(
                "POST",
                "/password-reset/v2/complete",
                Some(json!({
                    "proof": proof_a2,
                    "new_password": pw_a3,
                    "mode": { "destructive": { "acknowledge_data_loss": true } },
                })),
                None,
                200,
            )
            .await;
        cand.call(
            "GET",
            "/protected/user",
            None,
            dest_a["access_token"].as_str(),
            200,
        )
        .await;
        println!("PASS mixed_closed User A (master -> candidate cross-refresh + both reset modes)");

        // User B registered on candidate: refresh & password change across both servers,
        // and verify first passkey enrollment is rejected closed.
        let email_b = format!("compat-b-{}@example.com", Uuid::new_v4());
        let pw_b1 = format!("CompatB1!{}", Uuid::new_v4().simple());
        let pw_b2 = format!("CompatB2!{}", Uuid::new_v4().simple());
        let pw_b3 = format!("CompatB3!{}", Uuid::new_v4().simple());
        let reg_b = cand
            .call(
                "POST",
                "/register",
                Some(json!({
                    "name": "Compat B",
                    "email": email_b,
                    "password": pw_b1,
                    "client_id": project.client_id,
                })),
                None,
                200,
            )
            .await;
        let user_b_id = Uuid::parse_str(reg_b["id"].as_str().unwrap()).unwrap();
        let (_, closed_headers) = cand
            .call_with_headers(
                "POST",
                "/protected/passkeys/register/start",
                Some(json!({ "current_password": pw_b1, "label": "Blocked Key" })),
                reg_b["access_token"].as_str(),
                503,
            )
            .await;
        assert_first_enroll_closed(&closed_headers);

        let ref_b_master = master
            .refresh(reg_b["refresh_token"].as_str().unwrap())
            .await;
        cand.call(
            "GET",
            "/protected/user",
            None,
            ref_b_master["access_token"].as_str(),
            200,
        )
        .await;
        let chg_b = cand
            .call(
                "POST",
                "/protected/change_password",
                Some(json!({ "current_password": pw_b1, "new_password": pw_b2 })),
                ref_b_master["access_token"].as_str(),
                200,
            )
            .await;
        master
            .call(
                "GET",
                "/protected/user",
                None,
                chg_b["access_token"].as_str(),
                200,
            )
            .await;
        let rec_b = cand
            .call(
                "POST",
                "/protected/recovery-code/enroll",
                Some(json!({ "current_password": pw_b2 })),
                chg_b["access_token"].as_str(),
                200,
            )
            .await;
        let code_b = rec_b["recovery_code"].as_str().unwrap();
        let proof_b1 = make_reset_proof(user_b_id, &email_b);
        let pres_b = master
            .call(
                "POST",
                "/password-reset/v2/complete",
                Some(json!({
                    "proof": proof_b1,
                    "new_password": pw_b3,
                    "mode": { "preserve": { "recovery_code": code_b } },
                })),
                None,
                200,
            )
            .await;
        cand.call(
            "GET",
            "/protected/user",
            None,
            pres_b["access_token"].as_str(),
            200,
        )
        .await;
        let proof_b2 = make_reset_proof(user_b_id, &email_b);
        let dest_b = cand
            .call(
                "POST",
                "/password-reset/v2/complete",
                Some(json!({
                    "proof": proof_b2,
                    "new_password": pw_b1,
                    "mode": { "destructive": { "acknowledge_data_loss": true } },
                })),
                None,
                200,
            )
            .await;
        master
            .call(
                "GET",
                "/protected/user",
                None,
                dest_b["access_token"].as_str(),
                200,
            )
            .await;
        println!(
            "PASS mixed_closed User B (candidate -> master cross-refresh, change_password, gate 503, both reset modes)"
        );
    } else if phase == "post_drain_rollout" {
        let open_url =
            std::env::var("COMPAT_CANDIDATE_OPEN_URL").expect("COMPAT_CANDIDATE_OPEN_URL");
        let closed_url =
            std::env::var("COMPAT_CANDIDATE_CLOSED_URL").expect("COMPAT_CANDIDATE_CLOSED_URL");

        let open = Client::connect(open_url).await;
        let closed = Client::connect(closed_url.clone()).await;

        // Enroll User C with passkey + recovery on candidate while gate is open.
        let email_c = format!("compat-c-{}@example.com", Uuid::new_v4());
        let pw_c1 = format!("CompatC1!{}", Uuid::new_v4().simple());
        let pw_c2 = format!("CompatC2!{}", Uuid::new_v4().simple());
        let reg_c = open
            .call(
                "POST",
                "/register",
                Some(json!({
                    "name": "Compat C",
                    "email": email_c,
                    "password": pw_c1,
                    "client_id": project.client_id,
                })),
                None,
                200,
            )
            .await;
        let user_c_id = Uuid::parse_str(reg_c["id"].as_str().unwrap()).unwrap();
        let start_c = open
            .call(
                "POST",
                "/protected/passkeys/register/start",
                Some(json!({ "current_password": pw_c1, "label": "Rehearsal Key" })),
                reg_c["access_token"].as_str(),
                200,
            )
            .await;
        let authn =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        let reg_cred = authn.registration_response_json(
            start_c["public_key_options"]["challenge"].as_str().unwrap(),
        );
        let fin_c = open
            .call(
                "POST",
                "/protected/passkeys/register/finish",
                Some(json!({
                    "challenge_id": start_c["challenge_id"],
                    "credential": reg_cred,
                })),
                reg_c["access_token"].as_str(),
                200,
            )
            .await;
        let pk_token = fin_c["access_token"].as_str().unwrap();

        let su_start = open
            .call(
                "POST",
                "/protected/passkeys/step-up/start",
                Some(json!({ "action": "recovery_enroll", "current_password": pw_c1 })),
                Some(pk_token),
                200,
            )
            .await;
        let su_cred = authn.assertion_response_json(
            su_start["public_key_options"]["challenge"]
                .as_str()
                .unwrap(),
            Some(user_c_id.as_bytes()),
        );
        let su_fin = open
            .call(
                "POST",
                "/protected/passkeys/step-up/finish",
                Some(json!({
                    "challenge_id": su_start["challenge_id"],
                    "credential": su_cred,
                })),
                Some(pk_token),
                200,
            )
            .await;
        let rec_c = open
            .call(
                "POST",
                "/protected/recovery-code/enroll",
                Some(json!({
                    "current_password": pw_c1,
                    "step_up_token": su_fin["step_up_token"],
                })),
                Some(pk_token),
                200,
            )
            .await;
        let code_c = rec_c["recovery_code"].as_str().unwrap();

        // Now verify the compatible reader/writer rollback build (gate CLOSED):
        // 1. New ordinary User D cannot start first enrollment.
        let email_d = format!("compat-d-{}@example.com", Uuid::new_v4());
        let pw_d = format!("CompatD1!{}", Uuid::new_v4().simple());
        let reg_d = closed
            .call(
                "POST",
                "/register",
                Some(json!({
                    "name": "Compat D",
                    "email": email_d,
                    "password": pw_d,
                    "client_id": project.client_id,
                })),
                None,
                200,
            )
            .await;
        let (_, closed_hdrs) = closed
            .call_with_headers(
                "POST",
                "/protected/passkeys/register/start",
                Some(json!({ "current_password": pw_d, "label": "Blocked Rollback Key" })),
                reg_d["access_token"].as_str(),
                503,
            )
            .await;
        assert_first_enroll_closed(&closed_hdrs);

        // 2. Enrolled User C retains passkey login and recovery on rollback build.
        let login_c = closed
            .call(
                "POST",
                "/login/v2",
                Some(json!({
                    "email": email_c,
                    "password": pw_c1,
                    "client_id": project.client_id,
                })),
                None,
                200,
            )
            .await;
        let assert_cred = authn.assertion_response_json(
            login_c["public_key_options"]["challenge"].as_str().unwrap(),
            Some(user_c_id.as_bytes()),
        );
        let logged_in = closed
            .call(
                "POST",
                "/login/v2/passkey/finish",
                Some(json!({
                    "challenge_id": login_c["challenge_id"],
                    "credential": assert_cred,
                })),
                None,
                200,
            )
            .await;
        closed
            .call(
                "GET",
                "/protected/passkeys",
                None,
                logged_in["access_token"].as_str(),
                200,
            )
            .await;

        let proof_c = make_reset_proof(user_c_id, &email_c);
        closed
            .call(
                "POST",
                "/password-reset/v2/complete",
                Some(json!({
                    "proof": proof_c,
                    "new_password": pw_c2,
                    "mode": { "recover_passkeys": { "recovery_code": code_c } },
                    "allow_tokenless_completion": true,
                })),
                None,
                200,
            )
            .await;
        closed
            .call(
                "POST",
                "/login/v2",
                Some(json!({
                    "email": email_c,
                    "password": pw_c2,
                    "client_id": project.client_id,
                })),
                None,
                200,
            )
            .await;
        let health: Value = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("{closed_url}/health-check"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(health["in_flight_first_enrollments"], 0);
        println!("PASS post_drain_rollout (candidate enrollment + rollback passkey login, recovery, and closed gate)");
    } else {
        panic!("unknown COMPAT_PHASE: {phase}");
    }
}
