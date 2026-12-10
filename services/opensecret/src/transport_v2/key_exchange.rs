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
use x25519_dalek::{EphemeralSecret, PublicKey};
use zeroize::ZeroizeOnDrop;
#[cfg(test)]
use {subtle::ConstantTimeEq, zeroize::Zeroizing};

use super::crypto::X25519_PUBLIC_KEY_BYTES;

pub(crate) const ML_KEM_768_PUBLIC_KEY_BYTES: usize = 1184;
pub(crate) const ML_KEM_768_CIPHERTEXT_BYTES: usize = 1088;
#[cfg(test)]
pub(crate) const ML_KEM_768_SECRET_KEY_BYTES: usize = 2400;
pub(crate) const SHARED_SECRET_BYTES: usize = 64;

const ML_KEM_SHARED_SECRET_BYTES: usize = 32;
/// The ML-KEM modulus q (FIPS 203 §2.4).
const ML_KEM_Q: u16 = 3329;
/// The encapsulation key is `ByteEncode_12(t)` followed by the 32-byte seed rho.
const ML_KEM_768_ENCODED_T_BYTES: usize = ML_KEM_768_PUBLIC_KEY_BYTES - 32;

/// `MlKem` is a failure inside the enclave; every other variant rejects the
/// peer's share.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
pub(crate) enum KeyExchangeError {
    #[error("key exchange share has the wrong length")]
    ShareLength,
    #[error("ML-KEM encapsulation key rejected")]
    EncapsulationKey,
    #[error("ML-KEM key exchange failed")]
    MlKem,
    #[error("non-contributory X25519 shared secret")]
    NonContributoryKey,
}

/// The server half of a key exchange. The client half lives in the SDKs; the
/// backend's own test client is `X25519MlKem768::client_start`/`client_finish`.
pub(crate) trait KeyExchange {
    const NAME: &'static str;
    const CLIENT_SHARE_BYTES: usize;
    const SERVER_SHARE_BYTES: usize;

    fn server_respond(client_share: &[u8]) -> Result<(Vec<u8>, SharedSecret), KeyExchangeError>;
}

/// The combined key exchange secret. Wiped on drop; never printed.
#[derive(ZeroizeOnDrop)]
pub(crate) struct SharedSecret([u8; SHARED_SECRET_BYTES]);

impl SharedSecret {
    pub(crate) fn as_bytes(&self) -> &[u8; SHARED_SECRET_BYTES] {
        &self.0
    }
}

impl fmt::Debug for SharedSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SharedSecret(..)")
    }
}

/// Client-side state between sending the client share and processing the
/// server share. Holds the ML-KEM decapsulation key and the X25519 secret,
/// both wiped on drop.
#[cfg(test)]
pub(crate) struct X25519MlKem768ClientState {
    ml_kem_secret_key: Zeroizing<Vec<u8>>,
    x25519_secret: Zeroizing<[u8; X25519_PUBLIC_KEY_BYTES]>,
}

#[cfg(test)]
impl X25519MlKem768ClientState {
    pub(super) fn from_raw_keys(
        ml_kem_secret_key: Vec<u8>,
        x25519_secret: [u8; X25519_PUBLIC_KEY_BYTES],
    ) -> Self {
        Self {
            ml_kem_secret_key: Zeroizing::new(ml_kem_secret_key),
            x25519_secret: Zeroizing::new(x25519_secret),
        }
    }
}

#[cfg(test)]
impl fmt::Debug for X25519MlKem768ClientState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("X25519MlKem768ClientState(..)")
    }
}

pub(crate) struct X25519MlKem768;

impl KeyExchange for X25519MlKem768 {
    const NAME: &'static str = "X25519MLKEM768";
    const CLIENT_SHARE_BYTES: usize = ML_KEM_768_PUBLIC_KEY_BYTES + X25519_PUBLIC_KEY_BYTES;
    const SERVER_SHARE_BYTES: usize = ML_KEM_768_CIPHERTEXT_BYTES + X25519_PUBLIC_KEY_BYTES;

    fn server_respond(client_share: &[u8]) -> Result<(Vec<u8>, SharedSecret), KeyExchangeError> {
        if client_share.len() != Self::CLIENT_SHARE_BYTES {
            return Err(KeyExchangeError::ShareLength);
        }
        let (ml_kem_public_key, client_x25519_public) =
            client_share.split_at(ML_KEM_768_PUBLIC_KEY_BYTES);

        let server_x25519_secret = EphemeralSecret::random();
        let server_x25519_public = PublicKey::from(&server_x25519_secret);
        let client_x25519_public: [u8; X25519_PUBLIC_KEY_BYTES] = client_x25519_public
            .try_into()
            .expect("client share length was checked");
        let x25519_shared =
            server_x25519_secret.diffie_hellman(&PublicKey::from(client_x25519_public));
        if !x25519_shared.was_contributory() {
            return Err(KeyExchangeError::NonContributoryKey);
        }

        // aws-lc-rs checks the modulus only inside `encapsulate`, where a
        // failure could also be internal. Checking first keeps a bad key
        // distinguishable from an enclave fault.
        if !ml_kem_768_coefficients_are_reduced(ml_kem_public_key) {
            return Err(KeyExchangeError::EncapsulationKey);
        }
        let encapsulation_key = kem::EncapsulationKey::new(&kem::ML_KEM_768, ml_kem_public_key)
            .map_err(|_| KeyExchangeError::MlKem)?;
        let (ciphertext, ml_kem_shared) = encapsulation_key
            .encapsulate()
            .map_err(|_| KeyExchangeError::MlKem)?;

        let mut share = Vec::with_capacity(Self::SERVER_SHARE_BYTES);
        share.extend_from_slice(ciphertext.as_ref());
        share.extend_from_slice(server_x25519_public.as_bytes());

        Ok((
            share,
            combine_secrets(ml_kem_shared.as_ref(), x25519_shared.as_bytes()),
        ))
    }
}

/// The client half, for the backend's own tests and recovery smoke client.
#[cfg(test)]
impl X25519MlKem768 {
    pub(crate) fn client_start() -> Result<(Vec<u8>, X25519MlKem768ClientState), KeyExchangeError> {
        let decapsulation_key = kem::DecapsulationKey::generate(&kem::ML_KEM_768)
            .map_err(|_| KeyExchangeError::MlKem)?;
        let encapsulation_key_bytes = decapsulation_key
            .encapsulation_key()
            .and_then(|key| key.key_bytes())
            .map_err(|_| KeyExchangeError::MlKem)?;
        let secret_key_bytes = decapsulation_key
            .key_bytes()
            .map_err(|_| KeyExchangeError::MlKem)?;

        let mut x25519_secret = Zeroizing::new([0; X25519_PUBLIC_KEY_BYTES]);
        getrandom::getrandom(&mut x25519_secret[..]).expect("system random number generator");
        let x25519_public =
            x25519_dalek::x25519(*x25519_secret, x25519_dalek::X25519_BASEPOINT_BYTES);

        let mut share = Vec::with_capacity(Self::CLIENT_SHARE_BYTES);
        share.extend_from_slice(encapsulation_key_bytes.as_ref());
        share.extend_from_slice(&x25519_public);

        let state = X25519MlKem768ClientState {
            ml_kem_secret_key: Zeroizing::new(secret_key_bytes.as_ref().to_vec()),
            x25519_secret,
        };
        Ok((share, state))
    }

    pub(crate) fn client_finish(
        state: X25519MlKem768ClientState,
        server_share: &[u8],
    ) -> Result<SharedSecret, KeyExchangeError> {
        if server_share.len() != Self::SERVER_SHARE_BYTES {
            return Err(KeyExchangeError::ShareLength);
        }
        let (ciphertext_bytes, server_x25519_public) =
            server_share.split_at(ML_KEM_768_CIPHERTEXT_BYTES);
        let server_x25519_public: &[u8; X25519_PUBLIC_KEY_BYTES] = server_x25519_public
            .try_into()
            .expect("server share length was checked");

        let decapsulation_key =
            kem::DecapsulationKey::new(&kem::ML_KEM_768, &state.ml_kem_secret_key)
                .map_err(|_| KeyExchangeError::MlKem)?;
        let ml_kem_shared = decapsulation_key
            .decapsulate(kem::Ciphertext::from(ciphertext_bytes))
            .map_err(|_| KeyExchangeError::MlKem)?;

        let x25519_shared = Zeroizing::new(x25519_dalek::x25519(
            *state.x25519_secret,
            *server_x25519_public,
        ));
        if bool::from(x25519_shared.ct_eq(&[0; X25519_PUBLIC_KEY_BYTES])) {
            return Err(KeyExchangeError::NonContributoryKey);
        }

        Ok(combine_secrets(ml_kem_shared.as_ref(), &x25519_shared))
    }
}

/// FIPS 203 §7.2 modulus check: decoding and re-encoding `t` must give back
/// the same bytes, which holds exactly when every 12-bit coefficient is below q.
fn ml_kem_768_coefficients_are_reduced(encapsulation_key: &[u8]) -> bool {
    encapsulation_key[..ML_KEM_768_ENCODED_T_BYTES]
        .chunks_exact(3)
        .all(|bytes| {
            let low = u16::from(bytes[0]) | (u16::from(bytes[1] & 0x0f) << 8);
            let high = u16::from(bytes[1] >> 4) | (u16::from(bytes[2]) << 4);
            low < ML_KEM_Q && high < ML_KEM_Q
        })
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

/// Every intermediate value of one X25519MLKEM768 exchange, computed from
/// fixed seeds so fixtures can commit the exact bytes.
#[cfg(test)]
pub(super) struct DeterministicExchange {
    pub(super) ml_kem_secret_key: Vec<u8>,
    pub(super) client_share: Vec<u8>,
    pub(super) server_share: Vec<u8>,
    pub(super) ml_kem_shared_secret: [u8; ML_KEM_SHARED_SECRET_BYTES],
    pub(super) x25519_shared_secret: [u8; X25519_PUBLIC_KEY_BYTES],
    pub(super) shared_secret: [u8; SHARED_SECRET_BYTES],
}

/// Computes [`DeterministicExchange`] from the given seeds instead of system
/// randomness.
#[cfg(test)]
pub(super) fn generate_deterministic_exchange(
    ml_kem_seed: [u8; 64],
    encapsulation_seed: [u8; 32],
    client_x25519_secret: [u8; X25519_PUBLIC_KEY_BYTES],
    server_x25519_secret: [u8; X25519_PUBLIC_KEY_BYTES],
) -> DeterministicExchange {
    #[allow(deprecated)]
    use ml_kem::ExpandedKeyEncoding;
    use ml_kem::{DecapsulationKey as MlKemDecapsulationKey, KeyExport, MlKem768, Seed};

    let decapsulation_key = MlKemDecapsulationKey::<MlKem768>::from_seed(Seed::from(ml_kem_seed));
    #[allow(deprecated)]
    let ml_kem_secret_key = decapsulation_key.to_expanded_bytes();
    let encapsulation_key = decapsulation_key.encapsulation_key();
    let encapsulation_key_bytes = encapsulation_key.to_bytes();
    let (ciphertext, ml_kem_shared) =
        encapsulation_key.encapsulate_deterministic(&ml_kem::B32::from(encapsulation_seed));

    let client_x25519_public =
        x25519_dalek::x25519(client_x25519_secret, x25519_dalek::X25519_BASEPOINT_BYTES);
    let server_x25519_public =
        x25519_dalek::x25519(server_x25519_secret, x25519_dalek::X25519_BASEPOINT_BYTES);

    let mut client_share = Vec::with_capacity(X25519MlKem768::CLIENT_SHARE_BYTES);
    client_share.extend_from_slice(encapsulation_key_bytes.as_ref());
    client_share.extend_from_slice(&client_x25519_public);

    let mut server_share = Vec::with_capacity(X25519MlKem768::SERVER_SHARE_BYTES);
    server_share.extend_from_slice(ciphertext.as_ref());
    server_share.extend_from_slice(&server_x25519_public);

    let client_x25519_shared = x25519_dalek::x25519(client_x25519_secret, server_x25519_public);
    let server_x25519_shared = x25519_dalek::x25519(server_x25519_secret, client_x25519_public);
    assert_eq!(client_x25519_shared, server_x25519_shared);

    let ml_kem_shared_secret: [u8; ML_KEM_SHARED_SECRET_BYTES] = ml_kem_shared
        .as_slice()
        .try_into()
        .expect("ML-KEM-768 shared secret is 32 bytes");
    let mut shared_secret = [0; SHARED_SECRET_BYTES];
    shared_secret[..ML_KEM_SHARED_SECRET_BYTES].copy_from_slice(&ml_kem_shared_secret);
    shared_secret[ML_KEM_SHARED_SECRET_BYTES..].copy_from_slice(&server_x25519_shared);

    DeterministicExchange {
        ml_kem_secret_key: ml_kem_secret_key.as_slice().to_vec(),
        client_share,
        server_share,
        ml_kem_shared_secret,
        x25519_shared_secret: server_x25519_shared,
        shared_secret,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::transport_v2::crypto::{derive_v3_session, HANDSHAKE_CHALLENGE_BYTES};

    use ml_kem::{DecapsulationKey as MlKemDecapsulationKey, KeyExport, MlKem768, Seed};
    use serde::Deserialize;

    const ML_KEM_SEED: [u8; 64] = [0xa1; 64];
    const ENCAPSULATION_SEED: [u8; 32] = [0x5c; 32];
    const CLIENT_X25519_SECRET: [u8; 32] = [0xc3; 32];
    const SERVER_X25519_SECRET: [u8; 32] = [0x3c; 32];

    #[derive(Deserialize)]
    struct Fixture {
        ml_kem_seed: String,
        encapsulation_seed: String,
        client_x25519_secret: String,
        server_x25519_secret: String,
        ml_kem_secret_key: String,
        client_share: String,
        server_share: String,
        ml_kem_shared_secret: String,
        x25519_shared_secret: String,
        shared_secret: String,
    }

    impl Fixture {
        fn load() -> Self {
            serde_json::from_str(include_str!("testdata/x25519mlkem768.json"))
                .expect("fixture parses")
        }

        fn generated() -> Self {
            let exchange = generate_deterministic_exchange(
                ML_KEM_SEED,
                ENCAPSULATION_SEED,
                CLIENT_X25519_SECRET,
                SERVER_X25519_SECRET,
            );

            Self {
                ml_kem_seed: hex::encode(ML_KEM_SEED),
                encapsulation_seed: hex::encode(ENCAPSULATION_SEED),
                client_x25519_secret: hex::encode(CLIENT_X25519_SECRET),
                server_x25519_secret: hex::encode(SERVER_X25519_SECRET),
                ml_kem_secret_key: hex::encode(exchange.ml_kem_secret_key),
                client_share: hex::encode(exchange.client_share),
                server_share: hex::encode(exchange.server_share),
                ml_kem_shared_secret: hex::encode(exchange.ml_kem_shared_secret),
                x25519_shared_secret: hex::encode(exchange.x25519_shared_secret),
                shared_secret: hex::encode(exchange.shared_secret),
            }
        }
    }

    fn fixture_bytes(fixture: &Fixture, field: fn(&Fixture) -> &str) -> Vec<u8> {
        hex::decode(field(fixture)).expect("fixture hex decodes")
    }

    fn array<const N: usize>(bytes: &[u8]) -> [u8; N] {
        bytes
            .try_into()
            .expect("fixture field has the expected length")
    }

    #[test]
    fn wire_constants_match_the_rfc_layout() {
        assert_eq!(X25519MlKem768::NAME, "X25519MLKEM768");
        assert_eq!(X25519MlKem768::CLIENT_SHARE_BYTES, 1216);
        assert_eq!(X25519MlKem768::SERVER_SHARE_BYTES, 1120);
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
        assert_eq!(client_secret.as_bytes()[..], server_secret.as_bytes()[..]);
    }

    #[test]
    fn committed_fixture_matches_regeneration() {
        let committed = Fixture::load();
        let generated = Fixture::generated();
        for (name, committed, generated) in [
            (
                "ml_kem_seed",
                &committed.ml_kem_seed,
                &generated.ml_kem_seed,
            ),
            (
                "encapsulation_seed",
                &committed.encapsulation_seed,
                &generated.encapsulation_seed,
            ),
            (
                "client_x25519_secret",
                &committed.client_x25519_secret,
                &generated.client_x25519_secret,
            ),
            (
                "server_x25519_secret",
                &committed.server_x25519_secret,
                &generated.server_x25519_secret,
            ),
            (
                "ml_kem_secret_key",
                &committed.ml_kem_secret_key,
                &generated.ml_kem_secret_key,
            ),
            (
                "client_share",
                &committed.client_share,
                &generated.client_share,
            ),
            (
                "server_share",
                &committed.server_share,
                &generated.server_share,
            ),
            (
                "ml_kem_shared_secret",
                &committed.ml_kem_shared_secret,
                &generated.ml_kem_shared_secret,
            ),
            (
                "x25519_shared_secret",
                &committed.x25519_shared_secret,
                &generated.x25519_shared_secret,
            ),
            (
                "shared_secret",
                &committed.shared_secret,
                &generated.shared_secret,
            ),
        ] {
            assert_eq!(committed, generated, "fixture field {name} drifted");
        }
    }

    #[test]
    fn aws_lc_rs_client_half_reaches_the_fixture_secret() {
        let fixture = Fixture::load();
        let server_share = hex_decode(&fixture.server_share);
        let ml_kem_secret_key = hex_decode(&fixture.ml_kem_secret_key);

        let decapsulation_key = kem::DecapsulationKey::new(&kem::ML_KEM_768, &ml_kem_secret_key)
            .expect("fixture ML-KEM secret key imports");
        let ciphertext = kem::Ciphertext::from(&server_share[..ML_KEM_768_CIPHERTEXT_BYTES]);
        let ml_kem_shared = decapsulation_key
            .decapsulate(ciphertext)
            .expect("fixture ciphertext decapsulates");
        assert_eq!(
            ml_kem_shared.as_ref(),
            fixture_bytes(&fixture, |f| &f.ml_kem_shared_secret),
        );

        let server_x25519_public: [u8; X25519_PUBLIC_KEY_BYTES] = server_share
            [ML_KEM_768_CIPHERTEXT_BYTES..]
            .try_into()
            .unwrap();
        let client_x25519_secret = array(&hex_decode(&fixture.client_x25519_secret));
        let x25519_shared = x25519_dalek::x25519(client_x25519_secret, server_x25519_public);
        assert_eq!(
            x25519_shared,
            fixture_bytes(&fixture, |f| &f.x25519_shared_secret).as_slice(),
        );

        let mut combined = Vec::with_capacity(SHARED_SECRET_BYTES);
        combined.extend_from_slice(ml_kem_shared.as_ref());
        combined.extend_from_slice(&x25519_shared);
        assert_eq!(combined, fixture_bytes(&fixture, |f| &f.shared_secret));
    }

    #[test]
    fn client_finish_recovers_the_fixture_secret() {
        let fixture = Fixture::load();
        let state = X25519MlKem768ClientState {
            ml_kem_secret_key: Zeroizing::new(hex_decode(&fixture.ml_kem_secret_key)),
            x25519_secret: Zeroizing::new(array(&hex_decode(&fixture.client_x25519_secret))),
        };
        let server_share = hex_decode(&fixture.server_share);

        let secret = X25519MlKem768::client_finish(state, &server_share).expect("client finish");
        assert_eq!(
            secret.as_bytes()[..],
            fixture_bytes(&fixture, |f| &f.shared_secret)[..]
        );
    }

    #[test]
    fn ml_kem_client_and_aws_lc_rs_server_half_agree() {
        let decapsulation_key =
            MlKemDecapsulationKey::<MlKem768>::from_seed(Seed::from(ML_KEM_SEED));
        let encapsulation_key_bytes = decapsulation_key.encapsulation_key().to_bytes();
        let client_x25519_public =
            x25519_dalek::x25519(CLIENT_X25519_SECRET, x25519_dalek::X25519_BASEPOINT_BYTES);

        let mut client_share = Vec::with_capacity(X25519MlKem768::CLIENT_SHARE_BYTES);
        client_share.extend_from_slice(encapsulation_key_bytes.as_ref());
        client_share.extend_from_slice(&client_x25519_public);

        let (server_share, server_secret) =
            X25519MlKem768::server_respond(&client_share).expect("server respond");

        let ciphertext =
            ml_kem::Ciphertext::<MlKem768>::try_from(&server_share[..ML_KEM_768_CIPHERTEXT_BYTES])
                .expect("server share carries a ciphertext");
        let ml_kem_shared = ml_kem::Decapsulate::decapsulate(&decapsulation_key, &ciphertext);

        let server_x25519_public: [u8; X25519_PUBLIC_KEY_BYTES] = server_share
            [ML_KEM_768_CIPHERTEXT_BYTES..]
            .try_into()
            .unwrap();
        let x25519_shared = x25519_dalek::x25519(CLIENT_X25519_SECRET, server_x25519_public);

        let mut combined = Vec::with_capacity(SHARED_SECRET_BYTES);
        combined.extend_from_slice(ml_kem_shared.as_ref());
        combined.extend_from_slice(&x25519_shared);
        assert_eq!(combined[..], server_secret.as_bytes()[..]);
    }

    #[test]
    fn server_respond_rejects_shares_of_the_wrong_length() {
        let undersized = vec![0x11; X25519MlKem768::CLIENT_SHARE_BYTES - 1];
        let oversized = vec![0x11; X25519MlKem768::CLIENT_SHARE_BYTES + 1];
        assert_eq!(
            X25519MlKem768::server_respond(&undersized).unwrap_err(),
            KeyExchangeError::ShareLength
        );
        assert_eq!(
            X25519MlKem768::server_respond(&oversized).unwrap_err(),
            KeyExchangeError::ShareLength
        );
    }

    #[test]
    fn server_respond_rejects_unreduced_ml_kem_coefficients() {
        let (client_share, _state) = X25519MlKem768::client_start().expect("client start");
        let mut share = client_share;
        share[..3].fill(0xff);
        assert_eq!(
            X25519MlKem768::server_respond(&share).unwrap_err(),
            KeyExchangeError::EncapsulationKey
        );
    }

    /// Sets coefficient `index` of the encoded vector `t` at the start of an
    /// encapsulation key (FIPS 203 `ByteEncode_12`: two coefficients per three
    /// bytes, little-endian).
    fn set_t_coefficient(encapsulation_key: &mut [u8], index: usize, value: u16) {
        let start = index / 2 * 3;
        let bytes = &mut encapsulation_key[start..start + 3];
        if index.is_multiple_of(2) {
            bytes[0] = value as u8;
            bytes[1] = (bytes[1] & 0xf0) | (value >> 8) as u8;
        } else {
            bytes[1] = (bytes[1] & 0x0f) | ((value & 0x0f) << 4) as u8;
            bytes[2] = (value >> 4) as u8;
        }
    }

    fn aws_lc_rs_accepts_encapsulation_key(encapsulation_key: &[u8]) -> bool {
        kem::EncapsulationKey::new(&kem::ML_KEM_768, encapsulation_key)
            .is_ok_and(|key| key.encapsulate().is_ok())
    }

    #[test]
    fn server_respond_checks_the_modulus_at_the_first_and_last_coefficient() {
        const LAST_COEFFICIENT: usize = ML_KEM_768_ENCODED_T_BYTES / 3 * 2 - 1;
        for index in [0, LAST_COEFFICIENT] {
            let (mut share, _state) = X25519MlKem768::client_start().expect("client start");

            set_t_coefficient(&mut share, index, ML_KEM_Q - 1);
            assert!(
                X25519MlKem768::server_respond(&share).is_ok(),
                "coefficient {index} = q - 1 must be accepted"
            );
            assert!(aws_lc_rs_accepts_encapsulation_key(
                &share[..ML_KEM_768_PUBLIC_KEY_BYTES]
            ));

            set_t_coefficient(&mut share, index, ML_KEM_Q);
            assert_eq!(
                X25519MlKem768::server_respond(&share).unwrap_err(),
                KeyExchangeError::EncapsulationKey,
                "coefficient {index} = q must be rejected"
            );
            assert!(!aws_lc_rs_accepts_encapsulation_key(
                &share[..ML_KEM_768_PUBLIC_KEY_BYTES]
            ));
        }
    }

    #[test]
    fn a_flipped_ciphertext_bit_gives_the_client_a_different_secret_without_an_error() {
        let (client_share, state) = X25519MlKem768::client_start().expect("client start");
        let (mut server_share, server_secret) =
            X25519MlKem768::server_respond(&client_share).expect("server respond");
        server_share[ML_KEM_768_CIPHERTEXT_BYTES / 2] ^= 0x01;

        // FIPS 203 §6.3 implicit rejection: decapsulation still succeeds.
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

        let challenge = [0x11; HANDSHAKE_CHALLENGE_BYTES];
        let transcript_hash = [0x22; 32];
        let client_session =
            derive_v3_session(&challenge, client_secret.as_bytes(), &transcript_hash).unwrap();
        let server_session =
            derive_v3_session(&challenge, server_secret.as_bytes(), &transcript_hash).unwrap();
        assert_ne!(client_session.session_id(), server_session.session_id());
        assert_ne!(
            client_session.request_key_bytes(),
            server_session.request_key_bytes()
        );
    }

    #[test]
    fn server_respond_rejects_a_zero_x25519_public_key() {
        let (client_share, _state) = X25519MlKem768::client_start().expect("client start");
        let mut share = client_share;
        let split = share.len() - X25519_PUBLIC_KEY_BYTES;
        share[split..].fill(0);
        assert_eq!(
            X25519MlKem768::server_respond(&share).unwrap_err(),
            KeyExchangeError::NonContributoryKey
        );
    }

    #[test]
    fn server_respond_rejects_a_low_order_x25519_public_key() {
        // A point of order 8, from libsodium's small-order blocklist
        // (`has_small_order` in crypto_scalarmult/curve25519/ref10/x25519_ref10.c).
        // Clamped X25519 scalars are multiples of 8, so the shared secret is zero.
        const ORDER_8_POINT: [u8; X25519_PUBLIC_KEY_BYTES] = [
            0xe0, 0xeb, 0x7a, 0x7c, 0x3b, 0x41, 0xb8, 0xae, 0x16, 0x56, 0xe3, 0xfa, 0xf1, 0x9f,
            0xc4, 0x6a, 0xda, 0x09, 0x8d, 0xeb, 0x9c, 0x32, 0xb1, 0xfd, 0x86, 0x62, 0x05, 0x16,
            0x5f, 0x49, 0xb8, 0x00,
        ];
        let (client_share, _state) = X25519MlKem768::client_start().expect("client start");
        let mut share = client_share;
        let split = share.len() - X25519_PUBLIC_KEY_BYTES;
        share[split..].copy_from_slice(&ORDER_8_POINT);
        assert_eq!(
            X25519MlKem768::server_respond(&share).unwrap_err(),
            KeyExchangeError::NonContributoryKey
        );
    }

    #[test]
    fn client_finish_rejects_shares_of_the_wrong_length() {
        for length in [
            X25519MlKem768::SERVER_SHARE_BYTES - 1,
            X25519MlKem768::SERVER_SHARE_BYTES + 1,
        ] {
            let (_, state) = X25519MlKem768::client_start().expect("client start");
            let share = vec![0x11; length];
            assert_eq!(
                X25519MlKem768::client_finish(state, &share).unwrap_err(),
                KeyExchangeError::ShareLength
            );
        }
    }

    #[test]
    fn client_finish_rejects_a_zero_x25519_public_key() {
        let (_, state) = X25519MlKem768::client_start().expect("client start");
        let mut share = vec![0x11; X25519MlKem768::SERVER_SHARE_BYTES];
        share[ML_KEM_768_CIPHERTEXT_BYTES..].fill(0);
        assert_eq!(
            X25519MlKem768::client_finish(state, &share).unwrap_err(),
            KeyExchangeError::NonContributoryKey
        );
    }

    #[test]
    fn debug_output_does_not_leak_secret_bytes() {
        let secret = SharedSecret([0xab; SHARED_SECRET_BYTES]);
        assert_eq!(format!("{secret:?}"), "SharedSecret(..)");

        let state = X25519MlKem768ClientState {
            ml_kem_secret_key: Zeroizing::new(vec![0xcd; ML_KEM_768_SECRET_KEY_BYTES]),
            x25519_secret: Zeroizing::new([0xef; X25519_PUBLIC_KEY_BYTES]),
        };
        assert_eq!(format!("{state:?}"), "X25519MlKem768ClientState(..)");
    }

    fn hex_decode(encoded: &str) -> Vec<u8> {
        hex::decode(encoded).expect("fixture hex decodes")
    }

    /// Upstream ML-KEM-768 vectors, run as far as the aws-lc-rs API allows.
    /// Provenance and the subsetting are in `testdata/README.md`.
    mod upstream_vectors {
        use super::*;

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct VectorFile<T> {
            test_groups: Vec<VectorGroup<T>>,
        }

        #[derive(Deserialize)]
        struct VectorGroup<T> {
            #[serde(default)]
            function: Option<String>,
            tests: Vec<T>,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct WycheproofEncapsTest {
            tc_id: u32,
            ek: String,
            result: String,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct WycheproofDecapsTest {
            tc_id: u32,
            dk: String,
            c: String,
            #[serde(rename = "K", default)]
            k: Option<String>,
            result: String,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct AcvpTest {
            tc_id: u32,
            test_passed: bool,
            ek: Option<String>,
            dk: Option<String>,
            c: Option<String>,
            k: Option<String>,
        }

        fn load<T: for<'de> Deserialize<'de>>(json: &str) -> Vec<(Option<String>, T)> {
            let file: VectorFile<T> = serde_json::from_str(json).expect("vector file parses");
            file.test_groups
                .into_iter()
                .flat_map(|group| {
                    let function = group.function;
                    group
                        .tests
                        .into_iter()
                        .map(move |test| (function.clone(), test))
                })
                .collect()
        }

        fn is_valid(result: &str) -> bool {
            match result {
                "valid" => true,
                "invalid" => false,
                other => panic!("unexpected Wycheproof result {other}"),
            }
        }

        /// Imports `dk` and decapsulates `ciphertext`; `None` if aws-lc-rs
        /// refuses either.
        fn aws_lc_rs_decapsulate(dk: &[u8], ciphertext: &[u8]) -> Option<Vec<u8>> {
            let key = kem::DecapsulationKey::new(&kem::ML_KEM_768, dk).ok()?;
            let shared = key.decapsulate(kem::Ciphertext::from(ciphertext)).ok()?;
            Some(shared.as_ref().to_vec())
        }

        fn client_share_with(encapsulation_key: &[u8]) -> Vec<u8> {
            let client_x25519_public =
                x25519_dalek::x25519(CLIENT_X25519_SECRET, x25519_dalek::X25519_BASEPOINT_BYTES);
            [encapsulation_key, &client_x25519_public].concat()
        }

        #[test]
        fn wycheproof_encapsulation_key_validation() {
            let tests = load::<WycheproofEncapsTest>(include_str!(
                "testdata/wycheproof_mlkem_768_encaps_subset.json"
            ));
            assert_eq!(tests.len(), 165);
            for (_, test) in tests {
                let ek = hex_decode(&test.ek);
                let valid = is_valid(&test.result);
                let tc_id = test.tc_id;
                assert_eq!(
                    aws_lc_rs_accepts_encapsulation_key(&ek),
                    valid,
                    "aws-lc-rs, tcId {tc_id}"
                );
                if ek.len() == ML_KEM_768_PUBLIC_KEY_BYTES {
                    assert_eq!(
                        ml_kem_768_coefficients_are_reduced(&ek),
                        valid,
                        "modulus check, tcId {tc_id}"
                    );
                }
                let outcome = X25519MlKem768::server_respond(&client_share_with(&ek));
                assert_eq!(outcome.is_ok(), valid, "server_respond, tcId {tc_id}");
            }
        }

        #[test]
        fn wycheproof_decapsulation() {
            let tests = load::<WycheproofDecapsTest>(include_str!(
                "testdata/wycheproof_mlkem_768_semi_expanded_decaps_test.json"
            ));
            assert_eq!(tests.len(), 9);
            for (_, test) in tests {
                let shared = aws_lc_rs_decapsulate(&hex_decode(&test.dk), &hex_decode(&test.c));
                let tc_id = test.tc_id;
                if is_valid(&test.result) {
                    let expected = hex_decode(test.k.as_deref().expect("valid tests carry K"));
                    assert_eq!(shared, Some(expected), "tcId {tc_id}");
                } else {
                    assert_eq!(shared, None, "tcId {tc_id}");
                }
            }
        }

        #[test]
        fn acvp_decapsulation_and_key_checks() {
            let tests = load::<AcvpTest>(include_str!(
                "testdata/acvp_mlkem_768_encap_decap_subset.json"
            ));
            assert_eq!(tests.len(), 30);
            for (function, test) in tests {
                let tc_id = test.tc_id;
                let field = |value: &Option<String>| {
                    hex_decode(value.as_deref().expect("vector carries the field"))
                };
                match function.as_deref() {
                    // Modified ciphertexts (`testPassed: false`) still yield
                    // the implicit-rejection key `k`.
                    Some("decapsulation") => assert_eq!(
                        aws_lc_rs_decapsulate(&field(&test.dk), &field(&test.c)),
                        Some(field(&test.k)),
                        "tcId {tc_id}"
                    ),
                    // aws-lc-rs has no standalone FIPS 203 §7.3 check; it runs
                    // the hash check when it first decapsulates.
                    Some("decapsulationKeyCheck") => assert_eq!(
                        aws_lc_rs_decapsulate(&field(&test.dk), &[0; ML_KEM_768_CIPHERTEXT_BYTES])
                            .is_some(),
                        test.test_passed,
                        "tcId {tc_id}"
                    ),
                    Some("encapsulationKeyCheck") => {
                        let ek = field(&test.ek);
                        assert_eq!(
                            aws_lc_rs_accepts_encapsulation_key(&ek),
                            test.test_passed,
                            "aws-lc-rs, tcId {tc_id}"
                        );
                        assert_eq!(
                            ml_kem_768_coefficients_are_reduced(&ek),
                            test.test_passed,
                            "modulus check, tcId {tc_id}"
                        );
                    }
                    other => panic!("unexpected ACVP function {other:?}"),
                }
            }
        }
    }
}
