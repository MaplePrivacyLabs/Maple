//! Deployment policy is derived once, before the listener accepts traffic.
//! Integer IDs and row UUIDs are environment-specific. Only the public client
//! ID is fixed across the two installations.
use crate::{
    db::{DBConnection, DBError},
    models::{org_projects::OrgProject, orgs::Org},
    web::platform::common::{
        PROJECT_APPLE_OAUTH_SECRET, PROJECT_GITHUB_OAUTH_SECRET, PROJECT_GOOGLE_OAUTH_SECRET,
    },
    ApiError, AppMode, AppState, Error,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use rustls::pki_types::{pem::PemObject, PrivateKeyDer};
use sha2::{Digest, Sha256};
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

    // A hosted installation is already provisioned. Never replace a missing
    // setting with the Local bootstrap defaults or update project secrets.
    pub(crate) fn discover_hosted_settings(&self) -> Result<(), Error> {
        let project = self.hosted.ok_or_else(invalid_config)?;
        let email = self
            .db
            .get_project_email_settings(project.project_id)?
            .ok_or_else(invalid_config)?;
        crate::email::validate_email_settings(&self.app_mode, &email)
            .map_err(|_| invalid_config())?;
        let oauth = self
            .db
            .get_project_oauth_settings(project.project_id)?
            .ok_or_else(invalid_config)?;
        if (oauth.google_oauth_enabled && oauth.google_oauth_settings.is_none())
            || (oauth.github_oauth_enabled && oauth.github_oauth_settings.is_none())
            || (oauth.apple_oauth_enabled && oauth.apple_oauth_settings.is_none())
        {
            return Err(invalid_config());
        }
        let key =
            secp256k1::SecretKey::from_slice(&self.enclave_key).map_err(|_| invalid_config())?;
        for (provider, name, enabled) in [
            (
                "google",
                PROJECT_GOOGLE_OAUTH_SECRET,
                oauth.google_oauth_enabled,
            ),
            (
                "github",
                PROJECT_GITHUB_OAUTH_SECRET,
                oauth.github_oauth_enabled,
            ),
            (
                "apple",
                PROJECT_APPLE_OAUTH_SECRET,
                oauth.apple_oauth_enabled,
            ),
        ] {
            // A disabled provider can retain credentials from an earlier setup.
            if !enabled {
                continue;
            }
            let secret = self
                .db
                .get_org_project_secret_by_key_name_and_project(name, project.project_id)?
                .ok_or_else(invalid_config)?;
            let raw = Zeroizing::new(
                crate::encrypt::decrypt_with_key(&key, &secret.secret_enc)
                    .map_err(|_| invalid_config())?,
            );
            let pin = oauth_pin(provider, &raw)?;
            tracing::info!(env = %self.app_mode, project_id = project.project_id, provider,
                source = option_env!("OPENSECRET_SOURCE_ID").unwrap_or("local-build"),
                pin_v1 = %hex::encode(pin), "Hosted OAuth credential fingerprint");
        }
        Ok(())
    }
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
