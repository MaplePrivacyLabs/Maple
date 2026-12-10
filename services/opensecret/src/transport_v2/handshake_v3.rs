//! Server-side V3 session handshake (`POST /v3/session` body handling).
//!
//! Pure transformation from the raw client hello request body bytes (plus
//! fresh randomness inside the selected key exchange) to the exact
//! `server_hello` JSON bytes, Nitro attestation `user_data`, and derived
//! Transport V2 session secrets. HTTP framing, the routing-key header, Nitro
//! attestation, and session storage live in `super::gateway`.

use std::{collections::HashSet, fmt, marker::PhantomData};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{de, Deserialize, Deserializer, Serialize};

use super::{
    crypto::{
        derive_v3_session, v3_attestation_user_data, v3_transcript_hash, SessionSecrets,
        HANDSHAKE_CHALLENGE_BYTES,
    },
    key_exchange::{KeyExchange, KeyExchangeError, SharedSecret, X25519MlKem768},
};

pub(crate) const VERSION: u8 = 3;

const MIN_KEY_SHARES: usize = 1;
const MAX_KEY_SHARES: usize = 4;

/// Why a V3 client hello got no answer, with no detail beyond that.
///
/// The gateway answers every `Rejected` with the same plain `400` and every
/// `Internal` with the same `503`, so neither carries a reason that could leak
/// to callers.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub(crate) enum HandshakeError {
    #[error("transport-v3 handshake rejected")]
    Rejected,
    #[error("transport-v3 handshake failed inside the enclave")]
    Internal,
}

impl From<KeyExchangeError> for HandshakeError {
    fn from(error: KeyExchangeError) -> Self {
        match error {
            KeyExchangeError::ShareLength
            | KeyExchangeError::EncapsulationKey
            | KeyExchangeError::NonContributoryKey => Self::Rejected,
            KeyExchangeError::MlKem => Self::Internal,
        }
    }
}

#[derive(Debug)]
pub(crate) struct HandshakeAnswer {
    pub(crate) challenge: [u8; HANDSHAKE_CHALLENGE_BYTES],
    pub(crate) server_hello: Vec<u8>,
    pub(crate) attestation_user_data: Vec<u8>,
    pub(crate) secrets: SessionSecrets,
}

/// Wrapper requiring a JSON object rather than a positional JSON array.
///
/// Serde's derived `Deserialize` for structs accepts sequences as well as maps;
/// delegating from `visit_map` keeps `deny_unknown_fields` and duplicate-key
/// checks while rejecting arrays.
#[derive(Debug)]
struct JsonObject<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for JsonObject<T> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct ObjectVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> de::Visitor<'de> for ObjectVisitor<T> {
            type Value = JsonObject<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: de::MapAccess<'de>,
            {
                let value = T::deserialize(de::value::MapAccessDeserializer::new(map))?;
                Ok(JsonObject(value))
            }
        }

        deserializer.deserialize_map(ObjectVisitor(PhantomData))
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClientHello {
    version: u8,
    challenge: String,
    key_shares: Vec<JsonObject<KeyShareEntry>>,
    #[serde(default, rename = "extensions")]
    _extensions: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyShareEntry {
    key_exchange: String,
    key_share: String,
}

#[derive(Serialize)]
struct ServerHello<'a> {
    key_exchange: &'a str,
    key_share: String,
}

/// Everything between reading the `/v3/session` body and asking for the
/// attestation document. `routing_key` is the outer header's value; a
/// challenge that differs from it is rejected before any key exchange work.
pub(crate) fn answer_client_hello(
    request_body: &[u8],
    routing_key: &[u8; HANDSHAKE_CHALLENGE_BYTES],
) -> Result<HandshakeAnswer, HandshakeError> {
    let JsonObject(client_hello): JsonObject<ClientHello> =
        serde_json::from_slice(request_body).map_err(|_| HandshakeError::Rejected)?;

    if client_hello.version != VERSION {
        return Err(HandshakeError::Rejected);
    }

    let challenge = decode_canonical_challenge(&client_hello.challenge)?;
    let matches_routing_key = challenge == *routing_key;
    if !matches_routing_key {
        return Err(HandshakeError::Rejected);
    }

    let key_shares: Vec<KeyShareEntry> = client_hello
        .key_shares
        .into_iter()
        .map(|JsonObject(entry)| entry)
        .collect();
    validate_key_share_list(&key_shares)?;

    let chosen_entry = select_supported_entry(&key_shares)?;
    let (key_exchange, server_share, shared_secret) =
        run_server_exchange::<X25519MlKem768>(&chosen_entry.key_share)?;

    finish_handshake(
        request_body,
        challenge,
        key_exchange,
        &server_share,
        shared_secret.as_bytes(),
    )
}

fn validate_key_share_list(entries: &[KeyShareEntry]) -> Result<(), HandshakeError> {
    let has_valid_count = (MIN_KEY_SHARES..=MAX_KEY_SHARES).contains(&entries.len());
    if !has_valid_count {
        return Err(HandshakeError::Rejected);
    }

    let mut seen_names = HashSet::with_capacity(entries.len());
    for entry in entries {
        let is_unique = seen_names.insert(entry.key_exchange.as_str());
        if !is_unique {
            return Err(HandshakeError::Rejected);
        }
    }

    Ok(())
}

fn select_supported_entry(entries: &[KeyShareEntry]) -> Result<&KeyShareEntry, HandshakeError> {
    entries
        .iter()
        .find(|entry| entry.key_exchange == X25519MlKem768::NAME)
        .ok_or(HandshakeError::Rejected)
}

fn run_server_exchange<K: KeyExchange>(
    encoded_client_share: &str,
) -> Result<(&'static str, Vec<u8>, SharedSecret), HandshakeError> {
    let client_share = decode_canonical_base64(encoded_client_share, K::CLIENT_SHARE_BYTES)?;
    let (server_share, shared_secret) = K::server_respond(&client_share)?;
    debug_assert_eq!(server_share.len(), K::SERVER_SHARE_BYTES);
    Ok((K::NAME, server_share, shared_secret))
}

fn format_server_hello(key_exchange: &str, server_share: &[u8]) -> Result<Vec<u8>, HandshakeError> {
    let payload = ServerHello {
        key_exchange,
        key_share: STANDARD.encode(server_share),
    };
    serde_json::to_vec(&payload).map_err(|_| HandshakeError::Internal)
}

fn finish_handshake(
    request_body: &[u8],
    challenge: [u8; HANDSHAKE_CHALLENGE_BYTES],
    key_exchange: &str,
    server_share: &[u8],
    shared_secret: &[u8],
) -> Result<HandshakeAnswer, HandshakeError> {
    let server_hello = format_server_hello(key_exchange, server_share)?;

    // Only an oversized request body can fail here; `server_hello` is small.
    let transcript_hash =
        v3_transcript_hash(request_body, &server_hello).map_err(|_| HandshakeError::Rejected)?;
    let attestation_user_data = v3_attestation_user_data(&transcript_hash);
    let secrets = derive_v3_session(&challenge, shared_secret, &transcript_hash)
        .map_err(|_| HandshakeError::Internal)?;

    Ok(HandshakeAnswer {
        challenge,
        server_hello,
        attestation_user_data,
        secrets,
    })
}

fn decode_canonical_challenge(
    encoded: &str,
) -> Result<[u8; HANDSHAKE_CHALLENGE_BYTES], HandshakeError> {
    let decoded = decode_canonical_base64(encoded, HANDSHAKE_CHALLENGE_BYTES)?;
    decoded.try_into().map_err(|_| HandshakeError::Rejected)
}

fn decode_canonical_base64(encoded: &str, expected_len: usize) -> Result<Vec<u8>, HandshakeError> {
    let decoded = STANDARD
        .decode(encoded.as_bytes())
        .map_err(|_| HandshakeError::Rejected)?;
    if decoded.len() != expected_len {
        return Err(HandshakeError::Rejected);
    }
    if STANDARD.encode(&decoded) != encoded {
        return Err(HandshakeError::Rejected);
    }
    Ok(decoded)
}

/// The client half of the V3 handshake, for the backend's own tests and its
/// recovery smoke client. The SDKs carry the client half real clients use.
#[cfg(test)]
pub(crate) mod test_client {
    use super::*;

    use crate::transport_v2::key_exchange::X25519MlKem768ClientState;

    /// A client hello offering one `X25519MLKEM768` share, with the private
    /// state needed to finish the handshake.
    pub(crate) struct ClientHello {
        pub(crate) challenge: [u8; HANDSHAKE_CHALLENGE_BYTES],
        pub(crate) request_body: Vec<u8>,
        state: X25519MlKem768ClientState,
    }

    /// What the client derives from the enclave's `server_hello`.
    pub(crate) struct ClientSession {
        pub(crate) secrets: SessionSecrets,
        pub(crate) attestation_user_data: Vec<u8>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ServerHelloFields {
        key_exchange: String,
        key_share: String,
    }

    impl ClientHello {
        pub(crate) fn new(challenge: [u8; HANDSHAKE_CHALLENGE_BYTES]) -> Self {
            let (share, state) = X25519MlKem768::client_start().expect("client key shares");
            let request_body = serde_json::json!({
                "version": VERSION,
                "challenge": STANDARD.encode(challenge),
                "key_shares": [{
                    "key_exchange": X25519MlKem768::NAME,
                    "key_share": STANDARD.encode(share),
                }],
            })
            .to_string()
            .into_bytes();
            Self {
                challenge,
                request_body,
                state,
            }
        }

        /// Derives the session from `server_hello` as the enclave wrote it,
        /// before Base64.
        pub(crate) fn finish(self, server_hello: &[u8]) -> ClientSession {
            let fields: ServerHelloFields =
                serde_json::from_slice(server_hello).expect("server_hello is strict JSON");
            assert_eq!(
                fields.key_exchange,
                X25519MlKem768::NAME,
                "the enclave answered with the offered key exchange"
            );
            let server_share = STANDARD
                .decode(fields.key_share)
                .expect("server key share is Base64");
            let shared_secret = X25519MlKem768::client_finish(self.state, &server_share)
                .expect("client finishes the key exchange");

            let transcript_hash =
                v3_transcript_hash(&self.request_body, server_hello).expect("transcript hashes");
            let secrets =
                derive_v3_session(&self.challenge, shared_secret.as_bytes(), &transcript_hash)
                    .expect("client derives the session");
            ClientSession {
                secrets,
                attestation_user_data: v3_attestation_user_data(&transcript_hash),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::transport_v2::{
        crypto::X25519_PUBLIC_KEY_BYTES,
        envelope::{RequestId, REQUEST_ID_BYTES},
        key_exchange::{
            generate_deterministic_exchange, X25519MlKem768ClientState, ML_KEM_768_PUBLIC_KEY_BYTES,
        },
    };

    const TEST_CHALLENGE: [u8; HANDSHAKE_CHALLENGE_BYTES] = [0x11; HANDSHAKE_CHALLENGE_BYTES];
    const FIXTURE_ML_KEM_SEED: [u8; 64] = [0xa1; 64];
    const FIXTURE_ENCAPSULATION_SEED: [u8; 32] = [0x5c; 32];
    const FIXTURE_CLIENT_X25519_SECRET: [u8; 32] = [0xc3; 32];
    const FIXTURE_SERVER_X25519_SECRET: [u8; 32] = [0x3c; 32];

    #[derive(Debug, Deserialize, Eq, PartialEq)]
    struct SessionFixture {
        challenge: String,
        ml_kem_seed: String,
        encapsulation_seed: String,
        client_x25519_secret: String,
        server_x25519_secret: String,
        ml_kem_secret_key: String,
        request_body: String,
        server_hello: String,
        transcript_hash: String,
        user_data: String,
        ml_kem_shared_secret: String,
        x25519_shared_secret: String,
        shared_secret: String,
        session_id: String,
        request_key: String,
        response_key: String,
    }

    impl SessionFixture {
        fn load() -> Self {
            serde_json::from_str(include_str!("testdata/v3_session.json"))
                .expect("v3_session fixture parses")
        }

        fn generated() -> Self {
            let exchange = generate_deterministic_exchange(
                FIXTURE_ML_KEM_SEED,
                FIXTURE_ENCAPSULATION_SEED,
                FIXTURE_CLIENT_X25519_SECRET,
                FIXTURE_SERVER_X25519_SECRET,
            );
            let request_body = valid_request_body(&TEST_CHALLENGE, &exchange.client_share);
            let answer = finish_handshake(
                request_body.as_bytes(),
                TEST_CHALLENGE,
                X25519MlKem768::NAME,
                &exchange.server_share,
                &exchange.shared_secret,
            )
            .expect("deterministic handshake finishes");
            let transcript_hash = v3_transcript_hash(request_body.as_bytes(), &answer.server_hello)
                .expect("transcript hashes");
            let server_hello =
                String::from_utf8(answer.server_hello).expect("server_hello is UTF-8");

            Self {
                challenge: hex::encode(TEST_CHALLENGE),
                ml_kem_seed: hex::encode(FIXTURE_ML_KEM_SEED),
                encapsulation_seed: hex::encode(FIXTURE_ENCAPSULATION_SEED),
                client_x25519_secret: hex::encode(FIXTURE_CLIENT_X25519_SECRET),
                server_x25519_secret: hex::encode(FIXTURE_SERVER_X25519_SECRET),
                ml_kem_secret_key: hex::encode(exchange.ml_kem_secret_key),
                request_body,
                server_hello,
                transcript_hash: hex::encode(transcript_hash),
                user_data: hex::encode(answer.attestation_user_data),
                ml_kem_shared_secret: hex::encode(exchange.ml_kem_shared_secret),
                x25519_shared_secret: hex::encode(exchange.x25519_shared_secret),
                shared_secret: hex::encode(exchange.shared_secret),
                session_id: answer.secrets.session_id().to_string(),
                request_key: hex::encode(answer.secrets.request_key_bytes()),
                response_key: hex::encode(answer.secrets.response_key_bytes()),
            }
        }
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ParsedServerHello {
        key_exchange: String,
        key_share: String,
    }

    fn valid_client_share() -> (Vec<u8>, X25519MlKem768ClientState) {
        X25519MlKem768::client_start().expect("client start")
    }

    fn request_body_with_entries(challenge: &str, entries: &[(&str, &str)]) -> String {
        let key_shares: Vec<serde_json::Value> = entries
            .iter()
            .map(|(name, share)| {
                serde_json::json!({
                    "key_exchange": name,
                    "key_share": share,
                })
            })
            .collect();
        serde_json::json!({
            "version": VERSION,
            "challenge": challenge,
            "key_shares": key_shares,
        })
        .to_string()
    }

    fn valid_request_body(challenge: &[u8; HANDSHAKE_CHALLENGE_BYTES], share: &[u8]) -> String {
        let encoded_challenge = STANDARD.encode(challenge);
        let encoded_share = STANDARD.encode(share);
        format!(
            r#"{{"version":3,"challenge":"{encoded_challenge}","key_shares":[{{"key_exchange":"X25519MLKEM768","key_share":"{encoded_share}"}}]}}"#
        )
    }

    fn parse_server_hello(bytes: &[u8]) -> ParsedServerHello {
        serde_json::from_slice(bytes).expect("server_hello is valid JSON")
    }

    #[test]
    fn client_and_server_complete_handshake_and_exchange_records() {
        let (client_share, client_state) = valid_client_share();
        let request_body = valid_request_body(&TEST_CHALLENGE, &client_share);

        let answer = answer_client_hello(request_body.as_bytes(), &TEST_CHALLENGE)
            .expect("valid client hello succeeds");
        assert_eq!(answer.challenge, TEST_CHALLENGE);

        let server_hello = parse_server_hello(&answer.server_hello);
        assert_eq!(server_hello.key_exchange, X25519MlKem768::NAME);
        let server_share = STANDARD
            .decode(server_hello.key_share.as_bytes())
            .expect("server share decodes");
        assert_eq!(server_share.len(), X25519MlKem768::SERVER_SHARE_BYTES);

        let client_secret =
            X25519MlKem768::client_finish(client_state, &server_share).expect("client finish");
        let transcript_hash = v3_transcript_hash(request_body.as_bytes(), &answer.server_hello)
            .expect("transcript hashes");
        assert_eq!(
            answer.attestation_user_data,
            v3_attestation_user_data(&transcript_hash)
        );

        let client_secrets =
            derive_v3_session(&TEST_CHALLENGE, client_secret.as_bytes(), &transcript_hash)
                .expect("client session derives");
        assert_eq!(client_secrets.session_id(), answer.secrets.session_id());
        assert_eq!(
            client_secrets.request_key_bytes(),
            answer.secrets.request_key_bytes()
        );
        assert_eq!(
            client_secrets.response_key_bytes(),
            answer.secrets.response_key_bytes()
        );

        let request_id = RequestId::from_bytes([0x55; REQUEST_ID_BYTES]);
        let encrypted_request = client_secrets
            .encrypt_request(request_id, b"hello from v3 client")
            .expect("client encrypts request");
        let (decoded_id, plaintext_request) = answer
            .secrets
            .decrypt_request(&encrypted_request)
            .expect("server decrypts request");
        assert_eq!(decoded_id, request_id);
        assert_eq!(plaintext_request, b"hello from v3 client");

        let mut sealer = answer
            .secrets
            .response_sealer(request_id)
            .expect("server creates response sealer");
        let encrypted_response = sealer
            .seal_next(b"hello from v3 enclave")
            .expect("server seals response");
        let plaintext_response = client_secrets
            .decrypt_response(request_id, 0, &encrypted_response)
            .expect("client decrypts response");
        assert_eq!(plaintext_response, b"hello from v3 enclave");
    }

    #[test]
    fn server_hello_uses_exact_compact_json_field_order() {
        let (client_share, _state) = valid_client_share();
        let request_body = valid_request_body(&TEST_CHALLENGE, &client_share);

        let answer = answer_client_hello(request_body.as_bytes(), &TEST_CHALLENGE)
            .expect("handshake succeeds");
        let text = std::str::from_utf8(&answer.server_hello).expect("server_hello is UTF-8");

        let prefix = r#"{"key_exchange":"X25519MLKEM768","key_share":""#;
        let suffix = r#""}"#;
        let encoded_share = text
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(suffix))
            .expect("server_hello matches exact compact JSON layout");
        let decoded_share = STANDARD
            .decode(encoded_share.as_bytes())
            .expect("server share is valid Base64");
        assert_eq!(decoded_share.len(), X25519MlKem768::SERVER_SHARE_BYTES);
        assert_eq!(STANDARD.encode(&decoded_share), encoded_share);
    }

    #[test]
    fn unknown_key_exchange_is_skipped_without_decoding_its_share() {
        let (client_share, client_state) = valid_client_share();
        let encoded_challenge = STANDARD.encode(TEST_CHALLENGE);
        let encoded_share = STANDARD.encode(&client_share);
        let request_body = request_body_with_entries(
            &encoded_challenge,
            &[
                ("UNKNOWN", "!!not base64!!"),
                (X25519MlKem768::NAME, &encoded_share),
            ],
        );

        let answer = answer_client_hello(request_body.as_bytes(), &TEST_CHALLENGE)
            .expect("handshake succeeds");
        let server_hello = parse_server_hello(&answer.server_hello);
        assert_eq!(server_hello.key_exchange, X25519MlKem768::NAME);

        let server_share = STANDARD
            .decode(server_hello.key_share.as_bytes())
            .expect("server share decodes");
        let client_secret =
            X25519MlKem768::client_finish(client_state, &server_share).expect("client finish");
        let transcript_hash = v3_transcript_hash(request_body.as_bytes(), &answer.server_hello)
            .expect("transcript hashes");
        let client_secrets =
            derive_v3_session(&TEST_CHALLENGE, client_secret.as_bytes(), &transcript_hash)
                .expect("client session derives");
        assert_eq!(client_secrets.session_id(), answer.secrets.session_id());
    }

    #[test]
    fn transcript_hash_covers_exact_request_body_bytes_including_whitespace() {
        let (client_share, client_state) = valid_client_share();
        let compact_body = valid_request_body(&TEST_CHALLENGE, &client_share);
        let padded_body = format!("  {compact_body}\n");

        let answer = answer_client_hello(padded_body.as_bytes(), &TEST_CHALLENGE)
            .expect("padded body succeeds");

        let raw_hash = v3_transcript_hash(padded_body.as_bytes(), &answer.server_hello)
            .expect("transcript hashes");
        let compact_hash = v3_transcript_hash(compact_body.as_bytes(), &answer.server_hello)
            .expect("transcript hashes");
        assert_ne!(raw_hash, compact_hash);
        assert_eq!(
            answer.attestation_user_data,
            v3_attestation_user_data(&raw_hash)
        );
        assert_ne!(
            answer.attestation_user_data,
            v3_attestation_user_data(&compact_hash)
        );

        let server_hello = parse_server_hello(&answer.server_hello);
        let server_share = STANDARD
            .decode(server_hello.key_share.as_bytes())
            .expect("server share decodes");
        let client_secret =
            X25519MlKem768::client_finish(client_state, &server_share).expect("client finish");
        let raw_secrets = derive_v3_session(&TEST_CHALLENGE, client_secret.as_bytes(), &raw_hash)
            .expect("session derives from the raw transcript hash");
        let compact_secrets =
            derive_v3_session(&TEST_CHALLENGE, client_secret.as_bytes(), &compact_hash)
                .expect("session derives from the compact transcript hash");
        assert_eq!(raw_secrets.session_id(), answer.secrets.session_id());
        assert_ne!(compact_secrets.session_id(), answer.secrets.session_id());
    }

    #[test]
    fn extensions_object_is_accepted_and_omitted_from_server_hello() {
        let (client_share, _state) = valid_client_share();
        let encoded_challenge = STANDARD.encode(TEST_CHALLENGE);
        let encoded_share = STANDARD.encode(&client_share);
        let body = format!(
            r#"{{"version":3,"challenge":"{encoded_challenge}","key_shares":[{{"key_exchange":"X25519MLKEM768","key_share":"{encoded_share}"}}],"extensions":{{"future":1}}}}"#
        );

        let answer = answer_client_hello(body.as_bytes(), &TEST_CHALLENGE)
            .expect("extensions object accepted");
        let server_hello_text =
            std::str::from_utf8(&answer.server_hello).expect("server_hello is UTF-8");
        assert!(!server_hello_text.contains("extensions"));
        let expected_hash =
            v3_transcript_hash(body.as_bytes(), &answer.server_hello).expect("transcript hashes");
        assert_eq!(
            answer.attestation_user_data,
            v3_attestation_user_data(&expected_hash)
        );
    }

    #[test]
    fn non_object_extensions_are_rejected() {
        let (client_share, _state) = valid_client_share();
        let encoded_challenge = STANDARD.encode(TEST_CHALLENGE);
        let encoded_share = STANDARD.encode(&client_share);

        for invalid_extensions in ["[]", "null", "1", r#""text""#, "true"] {
            let body = format!(
                r#"{{"version":3,"challenge":"{encoded_challenge}","key_shares":[{{"key_exchange":"X25519MLKEM768","key_share":"{encoded_share}"}}],"extensions":{invalid_extensions}}}"#
            );
            assert_eq!(
                answer_client_hello(body.as_bytes(), &TEST_CHALLENGE).unwrap_err(),
                HandshakeError::Rejected,
                "extensions={invalid_extensions} must fail"
            );
        }
    }

    #[test]
    fn rejects_a_challenge_that_differs_from_the_routing_key() {
        let (client_share, _state) = valid_client_share();
        let body = valid_request_body(&TEST_CHALLENGE, &client_share);
        let other_routing_key = [0x22; HANDSHAKE_CHALLENGE_BYTES];
        assert_eq!(
            answer_client_hello(body.as_bytes(), &other_routing_key).unwrap_err(),
            HandshakeError::Rejected
        );
    }

    #[test]
    fn only_ml_kem_library_failures_count_as_internal() {
        for (error, expected) in [
            (KeyExchangeError::ShareLength, HandshakeError::Rejected),
            (KeyExchangeError::EncapsulationKey, HandshakeError::Rejected),
            (
                KeyExchangeError::NonContributoryKey,
                HandshakeError::Rejected,
            ),
            (KeyExchangeError::MlKem, HandshakeError::Internal),
        ] {
            assert_eq!(HandshakeError::from(error), expected);
        }
    }

    #[test]
    fn rejects_wrong_version() {
        let (client_share, _state) = valid_client_share();
        let encoded_challenge = STANDARD.encode(TEST_CHALLENGE);
        let encoded_share = STANDARD.encode(&client_share);
        let body = format!(
            r#"{{"version":2,"challenge":"{encoded_challenge}","key_shares":[{{"key_exchange":"X25519MLKEM768","key_share":"{encoded_share}"}}]}}"#
        );
        assert_eq!(
            answer_client_hello(body.as_bytes(), &TEST_CHALLENGE).unwrap_err(),
            HandshakeError::Rejected
        );
    }

    #[test]
    fn rejects_missing_required_fields() {
        let (client_share, _state) = valid_client_share();
        let encoded_challenge = STANDARD.encode(TEST_CHALLENGE);
        let encoded_share = STANDARD.encode(&client_share);

        let cases = [
            (
                "missing version",
                format!(
                    r#"{{"challenge":"{encoded_challenge}","key_shares":[{{"key_exchange":"X25519MLKEM768","key_share":"{encoded_share}"}}]}}"#
                ),
            ),
            (
                "missing challenge",
                format!(
                    r#"{{"version":3,"key_shares":[{{"key_exchange":"X25519MLKEM768","key_share":"{encoded_share}"}}]}}"#
                ),
            ),
            (
                "missing key_shares",
                format!(r#"{{"version":3,"challenge":"{encoded_challenge}"}}"#),
            ),
            (
                "missing key_exchange in entry",
                format!(
                    r#"{{"version":3,"challenge":"{encoded_challenge}","key_shares":[{{"key_share":"{encoded_share}"}}]}}"#
                ),
            ),
            (
                "missing key_share in entry",
                format!(
                    r#"{{"version":3,"challenge":"{encoded_challenge}","key_shares":[{{"key_exchange":"X25519MLKEM768"}}]}}"#
                ),
            ),
        ];

        for (label, body) in cases {
            assert_eq!(
                answer_client_hello(body.as_bytes(), &TEST_CHALLENGE).unwrap_err(),
                HandshakeError::Rejected,
                "{label} must fail"
            );
        }
    }

    #[test]
    fn rejects_unknown_top_level_and_entry_fields() {
        let (client_share, _state) = valid_client_share();
        let encoded_challenge = STANDARD.encode(TEST_CHALLENGE);
        let encoded_share = STANDARD.encode(&client_share);

        let unknown_top_level = format!(
            r#"{{"version":3,"challenge":"{encoded_challenge}","key_shares":[{{"key_exchange":"X25519MLKEM768","key_share":"{encoded_share}"}}],"extra":1}}"#
        );
        let unknown_in_entry = format!(
            r#"{{"version":3,"challenge":"{encoded_challenge}","key_shares":[{{"key_exchange":"X25519MLKEM768","key_share":"{encoded_share}","extra":1}}]}}"#
        );

        assert_eq!(
            answer_client_hello(unknown_top_level.as_bytes(), &TEST_CHALLENGE).unwrap_err(),
            HandshakeError::Rejected
        );
        assert_eq!(
            answer_client_hello(unknown_in_entry.as_bytes(), &TEST_CHALLENGE).unwrap_err(),
            HandshakeError::Rejected
        );
    }

    #[test]
    fn rejects_repeated_fields() {
        let (client_share, _state) = valid_client_share();
        let encoded_challenge = STANDARD.encode(TEST_CHALLENGE);
        let encoded_share = STANDARD.encode(&client_share);

        let cases = [
            (
                "repeated version",
                format!(
                    r#"{{"version":3,"version":3,"challenge":"{encoded_challenge}","key_shares":[{{"key_exchange":"X25519MLKEM768","key_share":"{encoded_share}"}}]}}"#
                ),
            ),
            (
                "repeated extensions",
                format!(
                    r#"{{"version":3,"challenge":"{encoded_challenge}","key_shares":[{{"key_exchange":"X25519MLKEM768","key_share":"{encoded_share}"}}],"extensions":{{}},"extensions":{{}}}}"#
                ),
            ),
            (
                "repeated entry field",
                format!(
                    r#"{{"version":3,"challenge":"{encoded_challenge}","key_shares":[{{"key_exchange":"X25519MLKEM768","key_exchange":"X25519MLKEM768","key_share":"{encoded_share}"}}]}}"#
                ),
            ),
        ];

        for (label, body) in cases {
            assert_eq!(
                answer_client_hello(body.as_bytes(), &TEST_CHALLENGE).unwrap_err(),
                HandshakeError::Rejected,
                "{label} must fail"
            );
        }
    }

    #[test]
    fn rejects_invalid_challenge_length_and_non_canonical_base64() {
        let (client_share, _state) = valid_client_share();
        let encoded_share = STANDARD.encode(&client_share);

        let challenge_31 = STANDARD.encode([0x11; HANDSHAKE_CHALLENGE_BYTES - 1]);
        let challenge_33 = STANDARD.encode([0x11; HANDSHAKE_CHALLENGE_BYTES + 1]);
        let canonical = STANDARD.encode(TEST_CHALLENGE);
        let unpadded = canonical.trim_end_matches('=').to_string();
        // Flip a non-zero trailing bit before the '=' padding on a 32-byte value.
        let mut non_zero_trailing_bits = canonical.clone();
        assert!(non_zero_trailing_bits.ends_with("E="));
        non_zero_trailing_bits.replace_range(non_zero_trailing_bits.len() - 2.., "F=");
        let with_whitespace = format!(" {canonical}");

        for (label, bad_challenge) in [
            ("31 bytes", challenge_31),
            ("33 bytes", challenge_33),
            ("unpadded Base64", unpadded),
            ("non-zero trailing bits", non_zero_trailing_bits),
            ("leading whitespace", with_whitespace),
        ] {
            let body = request_body_with_entries(
                &bad_challenge,
                &[(X25519MlKem768::NAME, &encoded_share)],
            );
            assert_eq!(
                answer_client_hello(body.as_bytes(), &TEST_CHALLENGE).unwrap_err(),
                HandshakeError::Rejected,
                "challenge case '{label}' must fail"
            );
        }
    }

    #[test]
    fn rejects_invalid_key_share_list_size_and_duplicates() {
        let (client_share, _state) = valid_client_share();
        let encoded_challenge = STANDARD.encode(TEST_CHALLENGE);
        let encoded_share = STANDARD.encode(&client_share);

        let empty_list = request_body_with_entries(&encoded_challenge, &[]);
        let five_entries = request_body_with_entries(
            &encoded_challenge,
            &[
                (X25519MlKem768::NAME, &encoded_share),
                ("UNKNOWN_1", "a"),
                ("UNKNOWN_2", "b"),
                ("UNKNOWN_3", "c"),
                ("UNKNOWN_4", "d"),
            ],
        );
        let duplicate_supported = request_body_with_entries(
            &encoded_challenge,
            &[
                (X25519MlKem768::NAME, &encoded_share),
                (X25519MlKem768::NAME, &encoded_share),
            ],
        );
        let duplicate_unknown = request_body_with_entries(
            &encoded_challenge,
            &[
                (X25519MlKem768::NAME, &encoded_share),
                ("UNKNOWN", "a"),
                ("UNKNOWN", "b"),
            ],
        );
        let only_unknown = request_body_with_entries(
            &encoded_challenge,
            &[("UNKNOWN_1", "a"), ("UNKNOWN_2", "b")],
        );

        for (label, body) in [
            ("empty list", empty_list),
            ("five entries", five_entries),
            ("duplicate supported name", duplicate_supported),
            ("duplicate unknown name", duplicate_unknown),
            ("only unknown names", only_unknown),
        ] {
            assert_eq!(
                answer_client_hello(body.as_bytes(), &TEST_CHALLENGE).unwrap_err(),
                HandshakeError::Rejected,
                "key_shares case '{label}' must fail"
            );
        }
    }

    #[test]
    fn accepts_four_unique_entries_when_one_is_supported() {
        let (client_share, _state) = valid_client_share();
        let encoded_challenge = STANDARD.encode(TEST_CHALLENGE);
        let encoded_share = STANDARD.encode(&client_share);
        let four_entries = request_body_with_entries(
            &encoded_challenge,
            &[
                ("UNKNOWN_1", "!!not base64!!"),
                ("UNKNOWN_2", ""),
                ("UNKNOWN_3", "still-ignored"),
                (X25519MlKem768::NAME, &encoded_share),
            ],
        );

        assert!(answer_client_hello(four_entries.as_bytes(), &TEST_CHALLENGE).is_ok());
    }

    #[test]
    fn rejects_chosen_share_with_wrong_length_or_non_canonical_base64() {
        let (client_share, _state) = valid_client_share();
        let encoded_challenge = STANDARD.encode(TEST_CHALLENGE);

        let too_short = STANDARD.encode(&client_share[..X25519MlKem768::CLIENT_SHARE_BYTES - 1]);
        let mut extended = client_share.clone();
        extended.push(0x42);
        let too_long = STANDARD.encode(&extended);

        let canonical = STANDARD.encode(&client_share);
        let unpadded = canonical.trim_end_matches('=').to_string();
        let with_whitespace = format!("{canonical}\n");

        // 1216 bytes leaves 4 unused trailing bits before "==", so the canonical
        // character at len - 3 is one of 'A', 'Q', 'g', or 'w'; adding 1 flips
        // bit 0 of the trailing padding without changing the decoded byte value.
        assert!(canonical.ends_with("=="));
        let mut non_canonical_trailing = canonical.into_bytes();
        let last_data_index = non_canonical_trailing.len() - 3;
        assert!(matches!(
            non_canonical_trailing[last_data_index],
            b'A' | b'Q' | b'g' | b'w'
        ));
        non_canonical_trailing[last_data_index] += 1;
        let non_canonical_trailing =
            String::from_utf8(non_canonical_trailing).expect("ASCII Base64");

        for (label, bad_share) in [
            ("too short", too_short),
            ("too long", too_long),
            ("unpadded Base64", unpadded),
            ("trailing newline", with_whitespace),
            ("non-zero trailing bits", non_canonical_trailing),
        ] {
            let body = request_body_with_entries(
                &encoded_challenge,
                &[(X25519MlKem768::NAME, &bad_share)],
            );
            assert_eq!(
                answer_client_hello(body.as_bytes(), &TEST_CHALLENGE).unwrap_err(),
                HandshakeError::Rejected,
                "chosen share case '{label}' must fail"
            );
        }
    }

    #[test]
    fn rejects_chosen_share_with_invalid_ml_kem_key_or_zero_x25519_key() {
        let (client_share, _state) = valid_client_share();

        let mut unreduced_ml_kem = client_share.clone();
        unreduced_ml_kem[..3].fill(0xff);
        let bad_ml_kem_body = valid_request_body(&TEST_CHALLENGE, &unreduced_ml_kem);
        assert_eq!(
            answer_client_hello(bad_ml_kem_body.as_bytes(), &TEST_CHALLENGE).unwrap_err(),
            HandshakeError::Rejected
        );

        let mut zero_x25519 = client_share;
        zero_x25519[ML_KEM_768_PUBLIC_KEY_BYTES..].fill(0);
        assert_eq!(
            zero_x25519.len() - ML_KEM_768_PUBLIC_KEY_BYTES,
            X25519_PUBLIC_KEY_BYTES
        );
        let bad_x25519_body = valid_request_body(&TEST_CHALLENGE, &zero_x25519);
        assert_eq!(
            answer_client_hello(bad_x25519_body.as_bytes(), &TEST_CHALLENGE).unwrap_err(),
            HandshakeError::Rejected
        );
    }

    #[test]
    fn bad_chosen_entry_fails_without_trying_later_entries() {
        let encoded_challenge = STANDARD.encode(TEST_CHALLENGE);
        let body = request_body_with_entries(
            &encoded_challenge,
            &[
                (X25519MlKem768::NAME, "not-valid-base64"),
                ("LATER_UNKNOWN", "ignored"),
            ],
        );
        assert_eq!(
            answer_client_hello(body.as_bytes(), &TEST_CHALLENGE).unwrap_err(),
            HandshakeError::Rejected
        );
    }

    #[test]
    fn rejects_wrong_field_types() {
        let (client_share, _state) = valid_client_share();
        let encoded_challenge = STANDARD.encode(TEST_CHALLENGE);
        let encoded_share = STANDARD.encode(&client_share);

        let cases = [
            (
                "version as string",
                format!(
                    r#"{{"version":"3","challenge":"{encoded_challenge}","key_shares":[{{"key_exchange":"X25519MLKEM768","key_share":"{encoded_share}"}}]}}"#
                ),
            ),
            (
                "challenge as number",
                format!(
                    r#"{{"version":3,"challenge":123,"key_shares":[{{"key_exchange":"X25519MLKEM768","key_share":"{encoded_share}"}}]}}"#
                ),
            ),
            (
                "key_shares as object",
                format!(r#"{{"version":3,"challenge":"{encoded_challenge}","key_shares":{{}}}}"#),
            ),
            (
                "key_exchange as number",
                format!(
                    r#"{{"version":3,"challenge":"{encoded_challenge}","key_shares":[{{"key_exchange":1,"key_share":"{encoded_share}"}}]}}"#
                ),
            ),
            (
                "key_share as null",
                format!(
                    r#"{{"version":3,"challenge":"{encoded_challenge}","key_shares":[{{"key_exchange":"X25519MLKEM768","key_share":null}}]}}"#
                ),
            ),
            (
                "top-level client hello as array",
                format!(
                    r#"[3,"{encoded_challenge}",[{{"key_exchange":"X25519MLKEM768","key_share":"{encoded_share}"}}]]"#
                ),
            ),
            (
                "top-level client hello as array with extensions",
                format!(
                    r#"[3,"{encoded_challenge}",[{{"key_exchange":"X25519MLKEM768","key_share":"{encoded_share}"}}],{{}}]"#
                ),
            ),
            (
                "key_shares entry as array",
                format!(
                    r#"{{"version":3,"challenge":"{encoded_challenge}","key_shares":[["X25519MLKEM768","{encoded_share}"]]}}"#
                ),
            ),
            (
                "top-level and key_shares entry both as arrays",
                format!(r#"[3,"{encoded_challenge}",[["X25519MLKEM768","{encoded_share}"]]]"#),
            ),
            (
                "unknown key_shares entry as array beside valid entry",
                format!(
                    r#"{{"version":3,"challenge":"{encoded_challenge}","key_shares":[["UNKNOWN","ignored"],{{"key_exchange":"X25519MLKEM768","key_share":"{encoded_share}"}}]}}"#
                ),
            ),
        ];

        for (label, body) in cases {
            assert_eq!(
                answer_client_hello(body.as_bytes(), &TEST_CHALLENGE).unwrap_err(),
                HandshakeError::Rejected,
                "{label} must fail"
            );
        }
    }

    #[test]
    fn committed_fixture_matches_regeneration() {
        let committed = SessionFixture::load();
        let generated = SessionFixture::generated();
        assert_eq!(committed, generated);
    }

    #[test]
    fn production_functions_reproduce_fixture_derived_values() {
        let fixture = SessionFixture::load();
        let challenge: [u8; HANDSHAKE_CHALLENGE_BYTES] = hex::decode(&fixture.challenge)
            .expect("challenge hex decodes")
            .try_into()
            .expect("challenge is 32 bytes");
        let ml_kem_shared = hex::decode(&fixture.ml_kem_shared_secret).expect("ml_kem secret hex");
        let x25519_shared = hex::decode(&fixture.x25519_shared_secret).expect("x25519 secret hex");
        let shared_secret = hex::decode(&fixture.shared_secret).expect("shared_secret hex");

        let combined = [ml_kem_shared.as_slice(), x25519_shared.as_slice()].concat();
        assert_eq!(combined, shared_secret);

        let transcript_hash = v3_transcript_hash(
            fixture.request_body.as_bytes(),
            fixture.server_hello.as_bytes(),
        )
        .expect("transcript hashes");
        assert_eq!(hex::encode(transcript_hash), fixture.transcript_hash);

        let user_data = v3_attestation_user_data(&transcript_hash);
        // The 45-byte domain, one zero separator, and the 32-byte hash.
        assert_eq!(user_data.len(), 78);
        assert_eq!(hex::encode(user_data), fixture.user_data);

        let secrets = derive_v3_session(&challenge, &shared_secret, &transcript_hash)
            .expect("fixture session derives");
        assert_eq!(secrets.session_id().to_string(), fixture.session_id);
        assert_eq!(
            hex::encode(secrets.request_key_bytes()),
            fixture.request_key
        );
        assert_eq!(
            hex::encode(secrets.response_key_bytes()),
            fixture.response_key
        );

        let server_hello = parse_server_hello(fixture.server_hello.as_bytes());
        assert_eq!(server_hello.key_exchange, X25519MlKem768::NAME);
        let server_share =
            decode_canonical_base64(&server_hello.key_share, X25519MlKem768::SERVER_SHARE_BYTES)
                .expect("fixture server share is canonical Base64");
        let client_x25519_secret: [u8; X25519_PUBLIC_KEY_BYTES] =
            hex::decode(&fixture.client_x25519_secret)
                .expect("client x25519 secret hex")
                .try_into()
                .expect("client x25519 secret is 32 bytes");
        let client_state = X25519MlKem768ClientState::from_raw_keys(
            hex::decode(&fixture.ml_kem_secret_key).expect("ml_kem secret key hex"),
            client_x25519_secret,
        );
        let recovered_secret = X25519MlKem768::client_finish(client_state, &server_share)
            .expect("production client finishes fixture exchange");
        assert_eq!(
            recovered_secret.as_bytes().as_slice(),
            shared_secret.as_slice()
        );

        // The production server accepts the fixture's exact request body as well.
        let live_answer = answer_client_hello(fixture.request_body.as_bytes(), &challenge)
            .expect("production server accepts fixture request body");
        assert_eq!(live_answer.challenge, challenge);
    }
}
