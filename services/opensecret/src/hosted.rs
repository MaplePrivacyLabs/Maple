//! Deployment policy is derived once, before the listener accepts traffic.
//! Integer IDs and row UUIDs are environment-specific. Only the public client
//! ID is fixed across the two installations.
use crate::{
    db::{DBConnection, DBError},
    models::{
        org_project_secrets::OrgProjectSecret, org_projects::OrgProject, orgs::Org,
        project_settings::OAuthSettings,
    },
    web::platform::common::{
        PROJECT_APPLE_OAUTH_SECRET, PROJECT_GITHUB_OAUTH_SECRET, PROJECT_GOOGLE_OAUTH_SECRET,
    },
    ApiError, AppMode, AppState, Error,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use rustls::pki_types::{pem::PemObject, PrivateKeyDer};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use uuid::{uuid, Uuid};
use zeroize::Zeroizing;

const MAPLE_CLIENT_ID: Uuid = uuid!("ba5a14b5-d915-47b1-b7b1-afda52bc5fc6");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MapleProject {
    pub(crate) org_id: i32,
    pub(crate) org_uuid: Uuid,
    pub(crate) project_id: i32,
    pub(crate) project_uuid: Uuid,
    pub(crate) client_id: Uuid,
}

fn invalid_config() -> Error {
    Error::BuilderError("Hosted Maple configuration is missing or inconsistent".into())
}

pub(crate) fn check_mode(mode: &AppMode) -> Result<(), Error> {
    match mode {
        AppMode::Local | AppMode::Dev | AppMode::Prod => Ok(()),
        AppMode::Preview | AppMode::Custom(_) => Err(invalid_config()),
    }
}

impl MapleProject {
    pub(crate) fn resolve(mode: &AppMode, db: &dyn DBConnection) -> Result<Option<Self>, Error> {
        check_mode(mode)?;
        if mode == &AppMode::Local {
            return Ok(None);
        }
        let project = db.get_org_project_by_client_id(MAPLE_CLIENT_ID)?;
        let org = db.get_org_by_id(project.org_id)?;
        Self::checked(&org, &project).map(Some)
    }

    fn checked(org: &Org, project: &OrgProject) -> Result<Self, Error> {
        if org.name != "OpenSecret"
            || project.name != "Maple"
            || project.status != "active"
            || project.org_id != org.id
            || project.client_id != MAPLE_CLIENT_ID
        {
            return Err(invalid_config());
        }
        Ok(Self {
            org_id: org.id,
            org_uuid: org.uuid,
            project_id: project.id,
            project_uuid: project.uuid,
            client_id: project.client_id,
        })
    }

    pub(crate) fn matches(self, project: &OrgProject) -> bool {
        self.client_id == project.client_id
            && self.org_id == project.org_id
            && self.project_id == project.id
            && self.project_uuid == project.uuid
            && project.name == "Maple"
            && project.status == "active"
    }
}

impl AppState {
    pub(crate) fn allows_project(&self, id: i32) -> bool {
        match self.app_mode {
            AppMode::Local => true,
            AppMode::Dev | AppMode::Prod => self.hosted.is_some_and(|p| p.project_id == id),
            _ => false,
        }
    }

    pub(crate) fn get_org_project_by_client_id(
        &self,
        client_id: Uuid,
    ) -> Result<OrgProject, DBError> {
        if self.app_mode != AppMode::Local && client_id != MAPLE_CLIENT_ID {
            return Err(DBError::OrgProjectNotFound);
        }
        let project = self.db.get_org_project_by_client_id(client_id)?;
        if !self.allows_project(project.id) || self.hosted.is_some_and(|p| !p.matches(&project)) {
            return Err(DBError::OrgProjectNotFound);
        }
        Ok(project)
    }

    // Only a definitive denial should make a client discard a saved session.
    pub(crate) fn auth_user(&self, id: Uuid) -> Result<crate::models::users::User, ApiError> {
        let user = self.db.get_user_by_uuid(id).map_err(|err| match err {
            DBError::UserNotFound => ApiError::InvalidJwt,
            _ => ApiError::ServiceUnavailable,
        })?;
        if !self.allows_project(user.project_id) {
            return Err(ApiError::InvalidJwt);
        }
        Ok(user)
    }

    // A hosted installation is already provisioned. Read and verify once before
    // accepting traffic. No request can load a replacement from the database.
    pub(crate) fn pin_hosted_settings(&mut self) -> Result<(), Error> {
        let expected = hosted_pins(&self.app_mode)?.oauth;
        self.install_oauth(expected)
    }

    #[cfg(test)]
    pub(crate) fn pin_fixture(
        &mut self,
        config: &OAuthSettings,
        pins: [[u8; 32]; 3],
    ) -> Result<(), Error> {
        let expected = oauth_digest(&self.app_mode, self.hosted.unwrap(), config, pins)?;
        self.install_oauth(&expected)
    }

    fn install_oauth(&mut self, expected: &str) -> Result<(), Error> {
        let project = self.hosted.ok_or_else(invalid_config)?;
        let email = self
            .db
            .get_project_email_settings(project.project_id)?
            .ok_or_else(invalid_config)?;
        crate::email::validate_email_settings(&self.app_mode, &email)
            .map_err(|_| invalid_config())?;
        let settings = self
            .db
            .get_project_oauth_settings(project.project_id)?
            .ok_or_else(invalid_config)?;
        let key =
            secp256k1::SecretKey::from_slice(&self.enclave_key).map_err(|_| invalid_config())?;
        let mut secrets = Vec::with_capacity(PROVIDERS.len());
        let mut pins = [[0u8; 32]; PROVIDERS.len()];
        for (i, (provider, name)) in PROVIDERS.iter().copied().enumerate() {
            let row = self
                .db
                .get_org_project_secret_by_key_name_and_project(name, project.project_id)?
                .filter(|row| row.project_id == project.project_id && row.key_name == name)
                .ok_or_else(invalid_config)?;
            let raw = Zeroizing::new(
                crate::encrypt::decrypt_with_key(&key, &row.secret_enc)
                    .map_err(|_| invalid_config())?,
            );
            pins[i] = oauth_pin(provider, &raw)?;
            secrets.push(row);
        }
        if oauth_digest(&self.app_mode, project, &settings, pins)? != expected {
            return Err(invalid_config());
        }
        self.hosted_oauth = Some(Arc::new(HostedOAuth { settings, secrets }));
        for ((provider, _), pin) in PROVIDERS.into_iter().zip(pins) {
            tracing::info!(env = %self.app_mode, project_id = project.project_id, provider,
                source = option_env!("OPENSECRET_SOURCE_ID").unwrap_or("local-build"),
                pin_v1 = %hex::encode(pin), "Hosted OAuth credential fingerprint");
        }
        Ok(())
    }

    fn pinned_oauth(&self, id: i32) -> Result<&HostedOAuth, DBError> {
        self.hosted_oauth
            .as_deref()
            .filter(|_| self.allows_project(id))
            .ok_or(DBError::OrgProjectNotFound)
    }

    pub(crate) fn project_oauth_settings(&self, id: i32) -> Result<Option<OAuthSettings>, DBError> {
        if self.app_mode == AppMode::Local {
            return self.db.get_project_oauth_settings(id);
        }
        Ok(Some(self.pinned_oauth(id)?.settings.clone()))
    }

    pub(crate) fn project_oauth_secret(
        &self,
        name: &str,
        id: i32,
    ) -> Result<Option<OrgProjectSecret>, DBError> {
        if self.app_mode == AppMode::Local {
            return self
                .db
                .get_org_project_secret_by_key_name_and_project(name, id);
        }
        Ok(self
            .pinned_oauth(id)?
            .secrets
            .iter()
            .find(|row| row.key_name == name)
            .cloned())
    }
}

// Store only encrypted credentials. This snapshot is part of the shared AppState.
pub(crate) struct HostedOAuth {
    settings: OAuthSettings,
    secrets: Vec<OrgProjectSecret>,
}

const PROVIDERS: [(&str, &str); 3] = [
    ("google", PROJECT_GOOGLE_OAUTH_SECRET),
    ("github", PROJECT_GITHUB_OAUTH_SECRET),
    ("apple", PROJECT_APPLE_OAUTH_SECRET),
];

struct HostedPins {
    oauth: &'static str,
    resend: &'static str,
}

// Only the commitments go in the measured image. Runtime inputs never supply
// a replacement pin. Changing an approved value requires a new release.
fn hosted_pins(mode: &AppMode) -> Result<HostedPins, Error> {
    match mode {
        AppMode::Dev => Ok(HostedPins {
            oauth: "80eee5276d698f4ea08b6b60036c588c11f5c49beb55b616e4d60a0071e91a03",
            resend: "40acddf93508e449117b748d09f5e121be576b141ae4706c64e4813730fc4106",
        }),
        AppMode::Prod => Ok(HostedPins {
            oauth: "d9543485618041c1c0d9159e3e2242d4ef7d57408d12a297de3dce9d5f7224d1",
            resend: "6b94ec342410964ef82b241d19185d309be62f7993179a4946c61edf7ff4a35e",
        }),
        _ => Err(invalid_config()),
    }
}

// This project key delivers account verification and recovery mail. Check
// the exact stored envelope before use, without coupling sign-in to mail.
pub(crate) fn approved_mail_key(mode: &AppMode, encrypted: &[u8]) -> bool {
    *mode == AppMode::Local
        || hosted_pins(mode).is_ok_and(|pins| hex::encode(Sha256::digest(encrypted)) == pins.resend)
}

fn canonical_set(values: &mut Option<Vec<String>>) {
    if let Some(list) = values {
        list.sort_unstable();
        if list.is_empty() {
            *values = None;
        }
    }
}

// v1 hashes compact JSON of the environment, identity tuple and typed
// OAuth settings, followed by three fixed-size provider fingerprints in
// PROVIDERS order. Additional allowlists are unordered. Defaults, URL bytes,
// and the distinction between web callbacks and native audiences are exact.
fn oauth_digest(
    mode: &AppMode,
    project: MapleProject,
    oauth: &OAuthSettings,
    pins: [[u8; 32]; 3],
) -> Result<String, Error> {
    let mut config = oauth.clone();
    for provider in [
        &mut config.google_oauth_settings,
        &mut config.github_oauth_settings,
    ]
    .into_iter()
    .flatten()
    {
        canonical_set(&mut provider.additional_redirect_urls);
    }
    if let Some(apple) = &mut config.apple_oauth_settings {
        canonical_set(&mut apple.additional_redirect_urls);
        canonical_set(&mut apple.additional_native_client_ids);
    }
    let identity = (
        project.org_id,
        project.org_uuid,
        project.project_id,
        project.project_uuid,
        project.client_id,
    );
    let mut hash = Sha256::new()
        .chain_update(b"opensecret-maple-oauth-v1\0")
        .chain_update(serde_json::to_vec(&(mode.to_string(), identity, config))?);
    for pin in pins {
        hash.update(pin);
    }
    Ok(hex::encode(hash.finalize()))
}

pub(crate) fn session_error(error: Error) -> ApiError {
    match error {
        Error::DatabaseError(_) => ApiError::ServiceUnavailable,
        _ => ApiError::InvalidJwt,
    }
}

pub(crate) fn oauth_pin(provider: &str, secret: &[u8]) -> Result<[u8; 32], Error> {
    match provider {
        "google" | "github" if !secret.is_empty() => Ok(Sha256::new()
            .chain_update(b"opensecret-oauth-pin-v1:")
            .chain_update(provider.as_bytes())
            .chain_update(b":")
            .chain_update(secret)
            .finalize()
            .into()),
        "apple" => {
            // Apple stores a base64-encoded PKCS#8 PEM. Hash the validated
            // P-256 public SPKI, independent of PEM formatting.
            let pem = Zeroizing::new(STANDARD.decode(secret).map_err(|_| invalid_config())?);
            let key = PrivateKeyDer::from_pem_slice(&pem).map_err(|_| invalid_config())?;
            let signer = rustls::crypto::aws_lc_rs::sign::any_ecdsa_type(&key)
                .map_err(|_| invalid_config())?;
            signer
                .choose_scheme(&[rustls::SignatureScheme::ECDSA_NISTP256_SHA256])
                .ok_or_else(invalid_config)?;
            Ok(Sha256::digest(signer.public_key().ok_or_else(invalid_config)?).into())
        }
        _ => Err(invalid_config()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn settings() -> OAuthSettings {
        serde_json::from_value(json!({
            "google_oauth_enabled":true, "github_oauth_enabled":true, "apple_oauth_enabled":true,
            "google_oauth_settings":{"client_id":"google-client","redirect_url":"https://one.test/callback",
                "additional_redirect_urls":["https://two.test/callback", "https://three.test/callback"]},
            "github_oauth_settings":{"client_id":"github-client","redirect_url":"https://one.test/github"},
            "apple_oauth_settings":{"client_id":"test.app","team_id":"TESTTEAM01","key_id":"TESTKEY001",
                "redirect_url":"https://one.test/apple","additional_native_client_ids":["test.other"]}
        })).unwrap()
    }

    #[test]
    fn policy_binds_maple_identity_environment_and_credential_slots() {
        let project = MapleProject {
            org_id: 1,
            org_uuid: Uuid::from_u128(2),
            project_id: 3,
            project_uuid: Uuid::from_u128(4),
            client_id: MAPLE_CLIENT_ID,
        };
        let config = settings();
        let pins = [[1; 32], [2; 32], [3; 32]];
        let digest = |mode: AppMode, p, inputs| oauth_digest(&mode, p, &config, inputs).unwrap();
        let expected = digest(AppMode::Dev, project, pins);
        assert_eq!(
            expected,
            "2e7c472a682651d7202375e3909431d6239529dc01b565609d11ddef1f4ebdff"
        );
        assert_ne!(digest(AppMode::Prod, project, pins), expected);
        for changed in [
            MapleProject {
                org_id: 2,
                ..project
            },
            MapleProject {
                org_uuid: Uuid::nil(),
                ..project
            },
            MapleProject {
                project_id: 4,
                ..project
            },
            MapleProject {
                project_uuid: Uuid::nil(),
                ..project
            },
            MapleProject {
                client_id: Uuid::nil(),
                ..project
            },
        ] {
            assert_ne!(digest(AppMode::Dev, changed, pins), expected);
        }
        for slot in 0..3 {
            let mut changed = pins;
            changed[slot][0] ^= 1;
            assert_ne!(digest(AppMode::Dev, project, changed), expected);
        }
        let dev = hosted_pins(&AppMode::Dev).unwrap();
        let prod = hosted_pins(&AppMode::Prod).unwrap();
        assert_ne!(dev.oauth, prod.oauth);
        for mode in [AppMode::Dev, AppMode::Prod, AppMode::Preview] {
            assert!(!approved_mail_key(&mode, b"unexpected"));
        }
        assert!(approved_mail_key(&AppMode::Local, b"fixture"));
    }

    #[test]
    fn policy_binds_provider_settings_and_distinguishes_native_from_web() {
        let project = MapleProject {
            org_id: 1,
            org_uuid: Uuid::nil(),
            project_id: 1,
            project_uuid: Uuid::nil(),
            client_id: MAPLE_CLIENT_ID,
        };
        let digest = |config: &OAuthSettings| {
            oauth_digest(&AppMode::Prod, project, config, [[0; 32]; 3]).unwrap()
        };
        let original = settings();
        let expected = digest(&original);
        for (path, value) in [
            ("/google_oauth_enabled", json!(false)),
            ("/github_oauth_enabled", json!(false)),
            ("/apple_oauth_enabled", json!(false)),
            ("/google_oauth_settings/client_id", json!("other")),
            (
                "/github_oauth_settings/redirect_url",
                json!("https://one.test/github/"),
            ),
            (
                "/google_oauth_settings/additional_redirect_urls/0",
                json!("https://other.test"),
            ),
            ("/apple_oauth_settings/client_id", json!("other")),
            ("/apple_oauth_settings/team_id", json!("OTHERTEAM1")),
            ("/apple_oauth_settings/key_id", json!("OTHERKEY01")),
            (
                "/apple_oauth_settings/additional_native_client_ids/0",
                json!("other"),
            ),
        ] {
            let mut json = serde_json::to_value(&original).unwrap();
            *json.pointer_mut(path).unwrap() = value;
            assert_ne!(
                digest(&serde_json::from_value(json).unwrap()),
                expected,
                "{path}"
            );
        }
        let mut equivalent = original;
        equivalent
            .google_oauth_settings
            .as_mut()
            .unwrap()
            .additional_redirect_urls
            .as_mut()
            .unwrap()
            .reverse();
        equivalent
            .github_oauth_settings
            .as_mut()
            .unwrap()
            .additional_redirect_urls = Some(vec![]);
        assert_eq!(digest(&equivalent), expected);
    }
}
