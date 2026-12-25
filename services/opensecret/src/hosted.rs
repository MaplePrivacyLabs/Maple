//! Deployment policy is derived once, before the listener accepts traffic.
//! Integer IDs and row UUIDs are environment-specific. Only the public client
//! ID is fixed across the two installations.
use crate::{
    db::{DBConnection, DBError},
    models::{
        org_project_secrets::OrgProjectSecret,
        org_projects::OrgProject,
        orgs::Org,
        project_settings::{AppleOAuthSettings, OAuthProviderSettings, OAuthSettings},
    },
    web::platform::common::{
        PROJECT_APPLE_OAUTH_SECRET, PROJECT_GITHUB_OAUTH_SECRET, PROJECT_GOOGLE_OAUTH_SECRET,
        PROJECT_RESEND_API_KEY,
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

const PROD_TURNSTILE_HOSTNAMES: &[&str] = &["app.maple.ai", "auth.maple.ai"];
const DEV_TURNSTILE_HOSTNAMES: &[&str] = &["app-dev.maple.ai", "auth-dev.maple.ai"];
const LOCAL_DEFAULT_TURNSTILE_HOSTNAMES: &[&str] = &["localhost", "example.com"];

fn parse_local_turnstile_hostnames(raw: Option<&str>) -> Vec<String> {
    let parsed: Vec<String> = raw
        .into_iter()
        .flat_map(|value| value.split(','))
        .map(|entry| entry.trim().to_ascii_lowercase())
        .filter(|entry| !entry.is_empty())
        .collect();
    if parsed.is_empty() {
        LOCAL_DEFAULT_TURNSTILE_HOSTNAMES
            .iter()
            .map(|host| (*host).to_owned())
            .collect()
    } else {
        parsed
    }
}

pub(crate) fn turnstile_policy(mode: &AppMode) -> crate::turnstile::TurnstilePolicy {
    match mode {
        AppMode::Prod => crate::turnstile::TurnstilePolicy {
            allowed_hostnames: PROD_TURNSTILE_HOSTNAMES
                .iter()
                .map(|host| (*host).to_owned())
                .collect(),
            allow_missing_action: false,
        },
        AppMode::Dev => crate::turnstile::TurnstilePolicy {
            allowed_hostnames: DEV_TURNSTILE_HOSTNAMES
                .iter()
                .map(|host| (*host).to_owned())
                .collect(),
            allow_missing_action: false,
        },
        AppMode::Local => crate::turnstile::TurnstilePolicy {
            allowed_hostnames: parse_local_turnstile_hostnames(
                std::env::var("TURNSTILE_HOSTNAMES").ok().as_deref(),
            ),
            allow_missing_action: true,
        },
        AppMode::Preview | AppMode::Custom(_) => crate::turnstile::TurnstilePolicy {
            allowed_hostnames: Vec::new(),
            allow_missing_action: false,
        },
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

    // Keep internal row IDs out of the public source. This digest covers only
    // the environment and database identities. The public client is checked directly.
    fn identity_pin(self, mode: &AppMode) -> String {
        hex::encode(
            Sha256::new()
                .chain_update(b"opensecret-maple-identity-v1\0")
                .chain_update(mode.to_string().as_bytes())
                .chain_update(self.org_id.to_be_bytes())
                .chain_update(self.org_uuid.as_bytes())
                .chain_update(self.project_id.to_be_bytes())
                .chain_update(self.project_uuid.as_bytes())
                .finalize(),
        )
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

    pub(crate) fn pin_hosted_settings(&mut self) -> Result<(), Error> {
        self.install_oauth(hosted_pins(&self.app_mode)?)
    }

    #[cfg(test)]
    pub(crate) fn pin_fixture(
        &mut self,
        pins: [[u8; 32]; 3],
        resend_envelope: [u8; 32],
    ) -> Result<(), Error> {
        let [google, github, apple] = pins.map(hex::encode);
        let resend = hex::encode(resend_envelope);
        self.install_oauth(HostedPins {
            identity_sha256: &self.hosted.unwrap().identity_pin(&self.app_mode),
            google_secret_sha256: &google,
            github_secret_sha256: &github,
            apple_public_key_sha256: &apple,
            resend_envelope_sha256: &resend,
        })
    }

    fn install_oauth(&mut self, pins: HostedPins<'_>) -> Result<(), Error> {
        let project = self.hosted.ok_or_else(invalid_config)?;
        if project.identity_pin(&self.app_mode) != pins.identity_sha256 {
            return Err(Error::BuilderError(
                "Hosted Maple organization or project identity mismatch".into(),
            ));
        }
        let settings = hosted_oauth_settings(&self.app_mode)?;
        let email = crate::email::normalize_hosted_email_settings(
            &self.app_mode,
            self.db
                .get_project_email_settings(project.project_id)?
                .ok_or_else(|| Error::BuilderError("Hosted Maple email settings missing".into()))?,
        );
        crate::email::validate_email_settings(&self.app_mode, &email).map_err(|_| {
            Error::BuilderError(
                "Hosted Maple email settings do not match environment policy".into(),
            )
        })?;
        let key = secp256k1::SecretKey::from_slice(&self.enclave_key)
            .map_err(|_| Error::BuilderError("Hosted enclave key is invalid".into()))?;
        let mail_row = self
            .db
            .get_org_project_secret_by_key_name_and_project(
                PROJECT_RESEND_API_KEY,
                project.project_id,
            )?
            .filter(|row| {
                row.project_id == project.project_id && row.key_name == PROJECT_RESEND_API_KEY
            })
            .ok_or_else(|| Error::BuilderError("Hosted Resend mail credential missing".into()))?;
        if hex::encode(Sha256::digest(&mail_row.secret_enc)) != pins.resend_envelope_sha256 {
            return Err(Error::BuilderError(
                "Hosted Resend mail credential fingerprint mismatch".into(),
            ));
        }
        let mail_raw = Zeroizing::new(
            crate::encrypt::decrypt_with_key(&key, &mail_row.secret_enc).map_err(|_| {
                Error::BuilderError("Hosted Resend mail credential could not be decrypted".into())
            })?,
        );
        if mail_raw.is_empty() || std::str::from_utf8(&mail_raw).is_err() {
            return Err(Error::BuilderError(
                "Hosted Resend mail credential is invalid".into(),
            ));
        }
        let providers = [
            (
                "google",
                PROJECT_GOOGLE_OAUTH_SECRET,
                pins.google_secret_sha256,
            ),
            (
                "github",
                PROJECT_GITHUB_OAUTH_SECRET,
                pins.github_secret_sha256,
            ),
            (
                "apple",
                PROJECT_APPLE_OAUTH_SECRET,
                pins.apple_public_key_sha256,
            ),
        ];
        let mut secrets = Vec::with_capacity(providers.len());
        for (provider, name, expected) in providers {
            let row = self
                .db
                .get_org_project_secret_by_key_name_and_project(name, project.project_id)?
                .filter(|row| row.project_id == project.project_id && row.key_name == name)
                .ok_or_else(|| {
                    Error::BuilderError(format!("Hosted {provider} OAuth credential missing"))
                })?;
            let raw = Zeroizing::new(
                crate::encrypt::decrypt_with_key(&key, &row.secret_enc).map_err(|_| {
                    Error::BuilderError(format!(
                        "Hosted {provider} OAuth credential could not be decrypted"
                    ))
                })?,
            );
            if hex::encode(oauth_pin(provider, &raw)?) != expected {
                return Err(Error::BuilderError(format!(
                    "Hosted {provider} OAuth credential fingerprint mismatch"
                )));
            }
            secrets.push(row);
        }
        self.hosted_oauth = Some(Arc::new(HostedOAuth { settings, secrets }));
        for (provider, _, pin) in providers {
            tracing::info!(env = %self.app_mode, project_id = project.project_id, provider,
                source = option_env!("OPENSECRET_SOURCE_ID").unwrap_or("local-build"),
                pin_v1 = %pin, "Hosted OAuth credential fingerprint");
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

struct HostedPins<'a> {
    identity_sha256: &'a str,
    google_secret_sha256: &'a str,
    github_secret_sha256: &'a str,
    apple_public_key_sha256: &'a str,
    resend_envelope_sha256: &'a str,
}

// The three OAuth fingerprints use the same pin_v1 scheme as the startup logs.
fn hosted_pins(mode: &AppMode) -> Result<HostedPins<'static>, Error> {
    match mode {
        AppMode::Dev => Ok(HostedPins {
            identity_sha256: "fcf9673ddab8413840548e99ff1f461798fbad7f87dff700caa410bc939eb481",
            google_secret_sha256:
                "8dc0f4ed17600ab1dd2a7ce317f70f1c107b14aa8ac2581a6f48d80be06d2871",
            github_secret_sha256:
                "51c8aacf75fe84b6420064845228c770b1ab5b1082e78a168c82c1380c77f2af",
            apple_public_key_sha256:
                "aa57e08a4825dd4a80137bd06f5a4dcc5db9010ebbc224c55e0388c08a490575",
            resend_envelope_sha256:
                "40acddf93508e449117b748d09f5e121be576b141ae4706c64e4813730fc4106",
        }),
        AppMode::Prod => Ok(HostedPins {
            identity_sha256: "5b27ae907ca10bda4f1ef56f2e3113aa6ebb8817f96ec329ab37e1fb4a4429ff",
            google_secret_sha256:
                "e8781451a6b4196240b6b37be9f5c2e8299b4d61989ad81fb5ebc919fb6beb95",
            github_secret_sha256:
                "5204b950285b1123f1c8c38fd61ea1a502a735949c6926e0b9a75729acd7bc75",
            apple_public_key_sha256:
                "ae85e4ec775d22ede302119bf6dc541f449647483f78f799787aca6119ebadfb",
            resend_envelope_sha256:
                "6b94ec342410964ef82b241d19185d309be62f7993179a4946c61edf7ff4a35e",
        }),
        _ => Err(invalid_config()),
    }
}

// Startup verifies this envelope hash and decryptability; mail preparation rechecks before send.
pub(crate) fn approved_mail_key(mode: &AppMode, encrypted: &[u8]) -> bool {
    *mode == AppMode::Local
        || hosted_pins(mode)
            .is_ok_and(|pins| hex::encode(Sha256::digest(encrypted)) == pins.resend_envelope_sha256)
}

// All public OAuth configuration comes from the measured image. Hosted
// requests never load replacement client IDs or redirects from project_settings.
fn hosted_oauth_settings(mode: &AppMode) -> Result<OAuthSettings, Error> {
    match mode {
        AppMode::Dev => Ok(OAuthSettings {
            google_oauth_enabled: true,
            github_oauth_enabled: true,
            apple_oauth_enabled: true,
            google_oauth_settings: Some(OAuthProviderSettings {
                client_id:
                    "332539108789-v3fu9kli7ntgqkk228dn4nlui7krsn6n.apps.googleusercontent.com"
                        .into(),
                redirect_url: "https://app-dev.maple.ai/auth/google/callback".into(),
                additional_redirect_urls: Some(vec![
                    "https://auth-dev.maple.ai/auth/google/callback".into(),
                    "https://app-dev.maple.ai/auth/google/callback".into(),
                ]),
            }),
            github_oauth_settings: Some(OAuthProviderSettings {
                client_id: "Ov23lisfrVQ01UlUxyKR".into(),
                redirect_url: "https://app-dev.maple.ai/auth/github/callback".into(),
                additional_redirect_urls: Some(vec![
                    "https://auth-dev.maple.ai/auth/github/callback".into(),
                    "https://app-dev.maple.ai/auth/github/callback".into(),
                ]),
            }),
            apple_oauth_settings: Some(AppleOAuthSettings {
                client_id: "cloud.opensecret.maple.dev".into(),
                team_id: Some("X773Y823TN".into()),
                key_id: Some("H5T2JM326Y".into()),
                additional_native_client_ids: None,
                redirect_url: "https://app-dev.maple.ai/auth/apple/callback".into(),
                additional_redirect_urls: Some(vec![
                    "https://auth-dev.maple.ai/auth/apple/callback".into(),
                    "https://app-dev.maple.ai/auth/apple/callback".into(),
                ]),
            }),
        }),
        AppMode::Prod => Ok(OAuthSettings {
            google_oauth_enabled: true,
            github_oauth_enabled: true,
            apple_oauth_enabled: true,
            google_oauth_settings: Some(OAuthProviderSettings {
                client_id:
                    "774137616261-9m45uun5spjaim161kpjds9b4isvu05l.apps.googleusercontent.com"
                        .into(),
                redirect_url: "https://trymaple.ai/auth/google/callback".into(),
                additional_redirect_urls: Some(vec![
                    "https://auth.maple.ai/auth/google/callback".into(),
                    "https://app.maple.ai/auth/google/callback".into(),
                ]),
            }),
            github_oauth_settings: Some(OAuthProviderSettings {
                client_id: "Ov23libmdOFKSocycQBK".into(),
                redirect_url: "https://trymaple.ai/auth/github/callback".into(),
                additional_redirect_urls: Some(vec![
                    "https://auth.maple.ai/auth/github/callback".into(),
                    "https://app.maple.ai/auth/github/callback".into(),
                ]),
            }),
            apple_oauth_settings: Some(AppleOAuthSettings {
                client_id: "cloud.opensecret.maple".into(),
                team_id: Some("X773Y823TN".into()),
                key_id: Some("RSP5F873CK".into()),
                additional_native_client_ids: None,
                redirect_url: "https://trymaple.ai/auth/apple/callback".into(),
                additional_redirect_urls: Some(vec![
                    "https://auth.maple.ai/auth/apple/callback".into(),
                    "https://app.maple.ai/auth/apple/callback".into(),
                ]),
            }),
        }),
        _ => Err(invalid_config()),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_pin_is_scoped_to_the_installation_and_environment() {
        let project = MapleProject {
            org_id: 1,
            org_uuid: Uuid::from_u128(2),
            project_id: 3,
            project_uuid: Uuid::from_u128(4),
            client_id: MAPLE_CLIENT_ID,
        };
        let expected = project.identity_pin(&AppMode::Dev);
        assert_ne!(project.identity_pin(&AppMode::Prod), expected);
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
        ] {
            assert_ne!(changed.identity_pin(&AppMode::Dev), expected);
        }
    }

    #[test]
    fn hosted_pins_have_distinct_credential_checks_and_no_fallback() {
        for mode in [AppMode::Dev, AppMode::Prod] {
            let pins = hosted_pins(&mode).unwrap();
            let fingerprints = [
                pins.google_secret_sha256,
                pins.github_secret_sha256,
                pins.apple_public_key_sha256,
                pins.resend_envelope_sha256,
            ];
            for (i, pin) in fingerprints.iter().enumerate() {
                assert_eq!(hex::decode(pin).unwrap().len(), 32);
                assert!(!fingerprints[..i].contains(pin));
            }
            assert!(!approved_mail_key(&mode, b"unexpected"));
        }
        for mode in [
            AppMode::Local,
            AppMode::Preview,
            AppMode::Custom("other".into()),
        ] {
            assert!(hosted_pins(&mode).is_err());
            assert!(hosted_oauth_settings(&mode).is_err());
        }
        assert!(!approved_mail_key(&AppMode::Preview, b"unexpected"));
        assert!(approved_mail_key(&AppMode::Local, b"fixture"));
    }

    #[test]
    fn hosted_callbacks_preserve_environment_defaults_and_native_audiences() {
        for (mode, web, apple, native_auth) in [
            (
                AppMode::Dev,
                "app-dev.maple.ai",
                "app-dev.maple.ai",
                "auth-dev.maple.ai",
            ),
            (AppMode::Prod, "trymaple.ai", "trymaple.ai", "auth.maple.ai"),
        ] {
            let config = hosted_oauth_settings(&mode).unwrap();
            assert!(
                config.google_oauth_enabled
                    && config.github_oauth_enabled
                    && config.apple_oauth_enabled
            );
            let apple_settings = config.apple_oauth_settings.unwrap();
            assert_eq!(
                apple_settings.native_client_ids(),
                [apple_settings.client_id.as_str()]
            );
            let google = config.google_oauth_settings.unwrap();
            let github = config.github_oauth_settings.unwrap();
            for (provider, default, redirect, additional) in [
                (
                    "google",
                    web,
                    google.redirect_url,
                    google.additional_redirect_urls,
                ),
                (
                    "github",
                    web,
                    github.redirect_url,
                    github.additional_redirect_urls,
                ),
                (
                    "apple",
                    apple,
                    apple_settings.redirect_url,
                    apple_settings.additional_redirect_urls,
                ),
            ] {
                assert_eq!(
                    redirect,
                    format!("https://{default}/auth/{provider}/callback")
                );
                let additional = additional.unwrap();
                assert!(
                    additional.contains(&format!("https://{native_auth}/auth/{provider}/callback"))
                );
                if mode == AppMode::Dev {
                    assert!(additional
                        .iter()
                        .all(|url| !url.contains("dev.secretgpt.ai")
                            && !url.contains("app-dev.trymaple.ai")));
                }
            }
        }
    }

    #[test]
    fn turnstile_policy_pins_hosted_hostnames_and_defaults_local() {
        let prod = turnstile_policy(&AppMode::Prod);
        assert_eq!(
            prod.allowed_hostnames,
            vec!["app.maple.ai", "auth.maple.ai"]
        );
        assert!(!prod.allow_missing_action);

        let dev = turnstile_policy(&AppMode::Dev);
        assert_eq!(
            dev.allowed_hostnames,
            vec!["app-dev.maple.ai", "auth-dev.maple.ai"]
        );
        assert!(!dev.allow_missing_action);

        assert_eq!(
            parse_local_turnstile_hostnames(None),
            vec!["localhost", "example.com"]
        );
        assert_eq!(
            parse_local_turnstile_hostnames(Some(" ,  ")),
            vec!["localhost", "example.com"]
        );
        assert_eq!(
            parse_local_turnstile_hostnames(Some(" App.Local , Example.COM , ")),
            vec!["app.local", "example.com"]
        );
    }
}
