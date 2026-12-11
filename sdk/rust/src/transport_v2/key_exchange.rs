//! The hybrid `X25519MLKEM768` key exchange behind the V3 session handshake.
//!
//! RFC 10024 layouts: the client share is the ML-KEM-768 encapsulation key
//! (1184 bytes) followed by the client's X25519 public key (32 bytes); the
//! server share is the ML-KEM-768 ciphertext (1088 bytes) followed by the
//! server's X25519 public key. The shared secret is the ML-KEM shared secret
//! followed by the X25519 shared secret, 64 bytes in total.
//!
//! This module is transport only. Key derivation from the shared secret
//! happens in `super::crypto`.

use std::fmt;

use aws_lc_rs::kem;
#[cfg(test)]
use x25519_dalek::StaticSecret;
use x25519_dalek::{EphemeralSecret, PublicKey};
use zeroize::ZeroizeOnDrop;

use super::crypto::X25519_PUBLIC_KEY_BYTES;

pub(super) const ML_KEM_768_PUBLIC_KEY_BYTES: usize = 1184;
pub(super) const ML_KEM_768_CIPHERTEXT_BYTES: usize = 1088;
pub(super) const SHARED_SECRET_BYTES: usize = 64;

const ML_KEM_SHARED_SECRET_BYTES: usize = 32;

#[derive(Debug, thiserror::Error, Eq, PartialEq)]
pub(super) enum KeyExchangeError {
    #[error("key exchange share has the wrong length")]
    ShareLength,
    #[error("ML-KEM-768 operation failed")]
    MlKem,
    #[error("non-contributory X25519 shared secret")]
    NonContributoryKey,
}

/// The client half of a key exchange, plus a test-only server half for mock
/// servers and vector tests.
pub(super) trait KeyExchange {
    const NAME: &'static str;
    const CLIENT_SHARE_BYTES: usize;
    const SERVER_SHARE_BYTES: usize;

    /// Secrets held between sending the client share and reading the server's.
    type ClientState;

    fn client_start() -> Result<(Vec<u8>, Self::ClientState), KeyExchangeError>;

    fn client_finish(
        state: Self::ClientState,
        server_share: &[u8],
    ) -> Result<SharedSecret, KeyExchangeError>;

    #[cfg(test)]
    fn server_respond(client_share: &[u8]) -> Result<(Vec<u8>, SharedSecret), KeyExchangeError>;
}

/// The combined key exchange secret. Wiped on drop; never printed.
#[derive(ZeroizeOnDrop)]
pub(super) struct SharedSecret([u8; SHARED_SECRET_BYTES]);

impl SharedSecret {
    pub(super) fn as_bytes(&self) -> &[u8; SHARED_SECRET_BYTES] {
        &self.0
    }
}

impl fmt::Debug for SharedSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SharedSecret(..)")
    }
}

/// Client-side state between sending the client share and processing the
/// server share. The decapsulation key stays inside aws-lc and the X25519
/// secret is wiped on drop, so no secret bytes are copied out of either.
pub(super) struct X25519MlKem768ClientState {
    ml_kem_key: kem::DecapsulationKey,
    x25519_secret: X25519Secret,
}

impl fmt::Debug for X25519MlKem768ClientState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("X25519MlKem768ClientState(..)")
    }
}

#[cfg(test)]
impl X25519MlKem768ClientState {
    /// Rebuilds the state from fixture keys, which an `EphemeralSecret` cannot
    /// hold.
    pub(super) fn from_raw_keys(
        ml_kem_secret_key: &[u8],
        x25519_secret: [u8; X25519_PUBLIC_KEY_BYTES],
    ) -> Self {
        let ml_kem_key = kem::DecapsulationKey::new(&kem::ML_KEM_768, ml_kem_secret_key)
            .expect("fixture ML-KEM secret key imports");
        Self {
            ml_kem_key,
            x25519_secret: X25519Secret::Static(StaticSecret::from(x25519_secret)),
        }
    }
}

enum X25519Secret {
    Ephemeral(EphemeralSecret),
    #[cfg(test)]
    Static(StaticSecret),
}

impl X25519Secret {
    fn diffie_hellman(self, peer_public_key: &PublicKey) -> x25519_dalek::SharedSecret {
        match self {
            Self::Ephemeral(secret) => secret.diffie_hellman(peer_public_key),
            #[cfg(test)]
            Self::Static(secret) => secret.diffie_hellman(peer_public_key),
        }
    }
}

pub(super) struct X25519MlKem768;

impl KeyExchange for X25519MlKem768 {
    const NAME: &'static str = "X25519MLKEM768";
    const CLIENT_SHARE_BYTES: usize = ML_KEM_768_PUBLIC_KEY_BYTES + X25519_PUBLIC_KEY_BYTES;
    const SERVER_SHARE_BYTES: usize = ML_KEM_768_CIPHERTEXT_BYTES + X25519_PUBLIC_KEY_BYTES;

    type ClientState = X25519MlKem768ClientState;

    fn client_start() -> Result<(Vec<u8>, X25519MlKem768ClientState), KeyExchangeError> {
        let ml_kem_key = kem::DecapsulationKey::generate(&kem::ML_KEM_768)
            .map_err(|_| KeyExchangeError::MlKem)?;
        let encapsulation_key = ml_kem_key
            .encapsulation_key()
            .and_then(|key| key.key_bytes())
            .map_err(|_| KeyExchangeError::MlKem)?;

        let x25519_secret = EphemeralSecret::random();
        let x25519_public_key = PublicKey::from(&x25519_secret);

        let mut share = Vec::with_capacity(Self::CLIENT_SHARE_BYTES);
        share.extend_from_slice(encapsulation_key.as_ref());
        share.extend_from_slice(x25519_public_key.as_bytes());

        let state = X25519MlKem768ClientState {
            ml_kem_key,
            x25519_secret: X25519Secret::Ephemeral(x25519_secret),
        };
        Ok((share, state))
    }

    fn client_finish(
        state: X25519MlKem768ClientState,
        server_share: &[u8],
    ) -> Result<SharedSecret, KeyExchangeError> {
        if server_share.len() != Self::SERVER_SHARE_BYTES {
            return Err(KeyExchangeError::ShareLength);
        }
        let (ciphertext, server_x25519_public_key) =
            server_share.split_at(ML_KEM_768_CIPHERTEXT_BYTES);
        let server_x25519_public_key: [u8; X25519_PUBLIC_KEY_BYTES] = server_x25519_public_key
            .try_into()
            .expect("server share length was checked");

        // Implicit rejection (FIPS 203 §6.3): a ciphertext of the right length
        // always decapsulates, to a different secret if it was modified. The
        // session id check after key derivation is what catches that.
        let ml_kem_shared = state
            .ml_kem_key
            .decapsulate(kem::Ciphertext::from(ciphertext))
            .map_err(|_| KeyExchangeError::MlKem)?;

        let x25519_shared = state
            .x25519_secret
            .diffie_hellman(&PublicKey::from(server_x25519_public_key));
        if !x25519_shared.was_contributory() {
            return Err(KeyExchangeError::NonContributoryKey);
        }

        Ok(combine_secrets(
            ml_kem_shared.as_ref(),
            x25519_shared.as_bytes(),
        ))
    }

    #[cfg(test)]
    fn server_respond(client_share: &[u8]) -> Result<(Vec<u8>, SharedSecret), KeyExchangeError> {
        if client_share.len() != Self::CLIENT_SHARE_BYTES {
            return Err(KeyExchangeError::ShareLength);
        }
        let (ml_kem_public_key, client_x25519_public_key) =
            client_share.split_at(ML_KEM_768_PUBLIC_KEY_BYTES);
        let client_x25519_public_key: [u8; X25519_PUBLIC_KEY_BYTES] = client_x25519_public_key
            .try_into()
            .expect("client share length was checked");

        let server_x25519_secret = EphemeralSecret::random();
        let server_x25519_public_key = PublicKey::from(&server_x25519_secret);
        let x25519_shared =
            server_x25519_secret.diffie_hellman(&PublicKey::from(client_x25519_public_key));
        if !x25519_shared.was_contributory() {
            return Err(KeyExchangeError::NonContributoryKey);
        }

        let encapsulation_key = kem::EncapsulationKey::new(&kem::ML_KEM_768, ml_kem_public_key)
            .map_err(|_| KeyExchangeError::MlKem)?;
        let (ciphertext, ml_kem_shared) = encapsulation_key
            .encapsulate()
            .map_err(|_| KeyExchangeError::MlKem)?;

        let mut share = Vec::with_capacity(Self::SERVER_SHARE_BYTES);
        share.extend_from_slice(ciphertext.as_ref());
        share.extend_from_slice(server_x25519_public_key.as_bytes());

        let secret = combine_secrets(ml_kem_shared.as_ref(), x25519_shared.as_bytes());
        Ok((share, secret))
    }
}

fn combine_secrets(
    ml_kem_shared: &[u8],
    x25519_shared: &[u8; X25519_PUBLIC_KEY_BYTES],
) -> SharedSecret {
    let mut combined = SharedSecret([0; SHARED_SECRET_BYTES]);
    combined.0[..ML_KEM_SHARED_SECRET_BYTES].copy_from_slice(ml_kem_shared);
    combined.0[ML_KEM_SHARED_SECRET_BYTES..].copy_from_slice(x25519_shared);
    combined
}

#[cfg(test)]
mod tests {
    use super::*;

    use hex::FromHex;
    use serde::Deserialize;
    use sha2::{Digest, Sha256};

    const FIXTURE_JSON: &str =
        include_str!("../../tests/fixtures/transport-v3/x25519mlkem768.json");
    /// Pins the copy against `services/opensecret/src/transport_v2/testdata/`.
    const FIXTURE_SHA256: &str = "eebc70273d44085f80757e132e229841cbdaa8250a293e8a95d964ec4afa2960";

    /// A point of order 8, from libsodium's small-order blocklist
    /// (`has_small_order` in crypto_scalarmult/curve25519/ref10/x25519_ref10.c).
    /// Clamped X25519 scalars are multiples of 8, so the shared secret is zero.
    const ORDER_8_POINT: [u8; X25519_PUBLIC_KEY_BYTES] = [
        0xe0, 0xeb, 0x7a, 0x7c, 0x3b, 0x41, 0xb8, 0xae, 0x16, 0x56, 0xe3, 0xfa, 0xf1, 0x9f, 0xc4,
        0x6a, 0xda, 0x09, 0x8d, 0xeb, 0x9c, 0x32, 0xb1, 0xfd, 0x86, 0x62, 0x05, 0x16, 0x5f, 0x49,
        0xb8, 0x00,
    ];

    #[derive(Deserialize)]
    struct Fixture {
        ml_kem_secret_key: String,
        client_x25519_secret: String,
        server_share: String,
        shared_secret: String,
    }

    impl Fixture {
        fn load() -> Self {
            serde_json::from_str(FIXTURE_JSON).expect("fixture parses")
        }

        fn client_state(&self) -> X25519MlKem768ClientState {
            let ml_kem_secret_key = hex::decode(&self.ml_kem_secret_key).expect("fixture hex");
            let x25519_secret =
                <[u8; X25519_PUBLIC_KEY_BYTES]>::from_hex(&self.client_x25519_secret)
                    .expect("fixture X25519 secret");
            X25519MlKem768ClientState::from_raw_keys(&ml_kem_secret_key, x25519_secret)
        }

        fn server_share(&self) -> Vec<u8> {
            hex::decode(&self.server_share).expect("fixture hex")
        }

        fn shared_secret(&self) -> [u8; SHARED_SECRET_BYTES] {
            <[u8; SHARED_SECRET_BYTES]>::from_hex(&self.shared_secret)
                .expect("fixture shared secret")
        }
    }

    /// A server share with an arbitrary ciphertext and the given X25519 key.
    fn server_share_with_x25519_key(public_key: [u8; X25519_PUBLIC_KEY_BYTES]) -> Vec<u8> {
        let mut share = vec![0x11; X25519MlKem768::SERVER_SHARE_BYTES];
        share[ML_KEM_768_CIPHERTEXT_BYTES..].copy_from_slice(&public_key);
        share
    }

    fn fresh_client_state() -> X25519MlKem768ClientState {
        let (_, state) = X25519MlKem768::client_start().expect("client start");
        state
    }

    #[test]
    fn fixture_matches_the_backend_copy() {
        let digest = Sha256::digest(FIXTURE_JSON.as_bytes());
        assert_eq!(hex::encode(digest), FIXTURE_SHA256);
    }

    #[test]
    fn wire_constants_match_the_rfc_layout() {
        assert_eq!(X25519MlKem768::NAME, "X25519MLKEM768");
        assert_eq!(X25519MlKem768::CLIENT_SHARE_BYTES, 1216);
        assert_eq!(X25519MlKem768::SERVER_SHARE_BYTES, 1120);
    }

    #[test]
    fn client_finish_recovers_the_fixture_secret() {
        let fixture = Fixture::load();

        let secret = X25519MlKem768::client_finish(fixture.client_state(), &fixture.server_share())
            .expect("client finish");

        assert_eq!(secret.as_bytes(), &fixture.shared_secret());
    }

    #[test]
    fn client_and_server_reach_the_same_secret() {
        let (client_share, state) = X25519MlKem768::client_start().expect("client start");
        assert_eq!(client_share.len(), X25519MlKem768::CLIENT_SHARE_BYTES);

        let (server_share, server_secret) =
            X25519MlKem768::server_respond(&client_share).expect("server respond");
        assert_eq!(server_share.len(), X25519MlKem768::SERVER_SHARE_BYTES);

        let client_secret =
            X25519MlKem768::client_finish(state, &server_share).expect("client finish");
        assert_eq!(client_secret.as_bytes(), server_secret.as_bytes());
    }

    #[test]
    fn client_finish_rejects_a_short_server_share() {
        let share = vec![0x11; X25519MlKem768::SERVER_SHARE_BYTES - 1];
        assert_eq!(
            X25519MlKem768::client_finish(fresh_client_state(), &share).unwrap_err(),
            KeyExchangeError::ShareLength
        );
    }

    #[test]
    fn client_finish_rejects_a_long_server_share() {
        let share = vec![0x11; X25519MlKem768::SERVER_SHARE_BYTES + 1];
        assert_eq!(
            X25519MlKem768::client_finish(fresh_client_state(), &share).unwrap_err(),
            KeyExchangeError::ShareLength
        );
    }

    #[test]
    fn client_finish_rejects_a_zero_x25519_public_key() {
        let share = server_share_with_x25519_key([0; X25519_PUBLIC_KEY_BYTES]);
        assert_eq!(
            X25519MlKem768::client_finish(fresh_client_state(), &share).unwrap_err(),
            KeyExchangeError::NonContributoryKey
        );
    }

    #[test]
    fn client_finish_rejects_a_low_order_x25519_public_key() {
        let share = server_share_with_x25519_key(ORDER_8_POINT);
        assert_eq!(
            X25519MlKem768::client_finish(fresh_client_state(), &share).unwrap_err(),
            KeyExchangeError::NonContributoryKey
        );
    }

    #[test]
    fn a_flipped_ciphertext_bit_gives_the_client_a_different_secret_without_an_error() {
        let (client_share, state) = X25519MlKem768::client_start().expect("client start");
        let (mut server_share, server_secret) =
            X25519MlKem768::server_respond(&client_share).expect("server respond");
        server_share[ML_KEM_768_CIPHERTEXT_BYTES / 2] ^= 0x01;

        let client_secret = X25519MlKem768::client_finish(state, &server_share)
            .expect("a modified ciphertext still decapsulates");

        let (client_ml_kem, client_x25519) = client_secret
            .as_bytes()
            .split_at(ML_KEM_SHARED_SECRET_BYTES);
        let (server_ml_kem, server_x25519) = server_secret
            .as_bytes()
            .split_at(ML_KEM_SHARED_SECRET_BYTES);
        assert_ne!(client_ml_kem, server_ml_kem);
        assert_eq!(client_x25519, server_x25519);
    }

    #[test]
    fn debug_output_does_not_leak_secret_bytes() {
        let secret = SharedSecret([0xab; SHARED_SECRET_BYTES]);
        assert_eq!(format!("{secret:?}"), "SharedSecret(..)");

        let fixture_state = Fixture::load().client_state();
        assert_eq!(
            format!("{fixture_state:?}"),
            "X25519MlKem768ClientState(..)"
        );
        assert_eq!(
            format!("{:?}", fresh_client_state()),
            "X25519MlKem768ClientState(..)"
        );
    }
}
