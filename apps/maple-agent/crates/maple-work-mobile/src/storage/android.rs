//! Android's non-exportable key lives in Android Keystore. The application
//! supplies a process-scoped, synchronous adapter for atomic encrypted
//! records. It never interprets the contents or chooses their scope.
use super::{Issue, Item, Profile, Secret};
use jni::{EnvUnowned, objects::JObject};
use std::{path::PathBuf, sync::OnceLock};
use uuid::Uuid;
use zeroize::Zeroizing;

#[derive(uniffi::Enum)]
pub enum VaultRead {
    Present { value: Vec<u8> },
    Missing,
    Locked,
    Failed,
}

#[derive(uniffi::Enum)]
pub enum VaultChange {
    Add,
    Update,
    Delete,
}

#[derive(uniffi::Enum)]
pub enum VaultResult {
    Done,
    Locked,
    Failed,
}

#[uniffi::export(callback_interface)]
pub trait WorkVault: Send + Sync {
    fn read(&self, slot: String) -> VaultRead;
    fn change(&self, slot: String, operation: VaultChange, value: Vec<u8>) -> VaultResult;
}

// Android runs one Application per process. Never substitute a different
// adapter under a live controller or a token rotation callback.
struct AndroidStorage {
    vault: Box<dyn WorkVault>,
    directory: PathBuf,
}

static STORAGE: OnceLock<AndroidStorage> = OnceLock::new();

/// Set once by the Application, before starting the actor. No session,
/// message or external intent can choose a location for phone history.
#[uniffi::export]
pub fn install_work_vault(vault: Box<dyn WorkVault>, no_backup_dir: String) -> bool {
    let directory = PathBuf::from(no_backup_dir);
    directory.is_absolute()
        && directory.symlink_metadata().is_ok_and(|m| m.is_dir())
        && STORAGE.set(AndroidStorage { vault, directory }).is_ok()
}

fn storage() -> Result<&'static AndroidStorage, Issue> {
    STORAGE.get().ok_or(Issue::Configuration)
}

pub(super) fn private_directory() -> Result<PathBuf, Issue> {
    Ok(storage()?.directory.clone())
}

// SAFETY: This exported symbol has exactly the instance method signature of
// WorkApplication.initializeTrust(). The Android runtime owns both inputs.
// init_with_env stores the application context, never an Activity.
#[unsafe(no_mangle)]
pub extern "system" fn Java_cloud_opensecret_maple_work_WorkApplication_initializeTrust<'a>(
    mut env: EnvUnowned<'a>,
    application: JObject<'a>,
) {
    env.with_env(|env| rustls_platform_verifier::android::init_with_env(env, application))
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

pub(super) fn installation() -> Result<Uuid, Issue> {
    let item = Keychain("installation.v1".into());
    if let Some(bytes) = item.read()? {
        Uuid::from_slice(&bytes)
            .ok()
            .filter(|id| !id.is_nil())
            .ok_or(Issue::Storage)
    } else {
        let id = Uuid::new_v4();
        item.add(id.as_bytes())?;
        Ok(id)
    }
}

pub(super) struct Keychain(String);

impl Keychain {
    pub(super) fn new(profile: Profile) -> Self {
        Self(format!("session.v1/{}", profile.keychain_scope()))
    }

    pub(super) fn for_account(
        profile: Profile,
        installation: Uuid,
        user: Uuid,
        purpose: &str,
    ) -> Self {
        Self(format!(
            "{purpose}.v1/{}/{installation}/{user}",
            profile.keychain_scope()
        ))
    }

    pub(super) fn controller(profile: Profile, installation: Uuid, user: Uuid) -> Self {
        Self::for_account(profile, installation, user, "controller")
    }

    pub(super) fn library(profile: Profile, installation: Uuid, user: Uuid) -> Self {
        Self::for_account(profile, installation, user, "library")
    }

    pub(super) fn updates(profile: Profile, installation: Uuid, user: Uuid, host: &str) -> Self {
        Self(format!(
            "updates.v1/{}/{installation}/{user}/{host}",
            profile.keychain_scope()
        ))
    }

    fn change(&self, operation: VaultChange, data: &[u8]) -> Result<(), Issue> {
        let vault = &storage()?.vault;
        match vault.change(self.0.clone(), operation, data.to_vec()) {
            VaultResult::Done => Ok(()),
            VaultResult::Locked => Err(Issue::Locked),
            VaultResult::Failed => Err(Issue::Storage),
        }
    }
}

impl Item for Keychain {
    fn read(&self) -> Result<Option<Secret>, Issue> {
        let vault = &storage()?.vault;
        match vault.read(self.0.clone()) {
            VaultRead::Present { value } => Ok(Some(Zeroizing::new(value))),
            VaultRead::Missing => Ok(None),
            VaultRead::Locked => Err(Issue::Locked),
            VaultRead::Failed => Err(Issue::Storage),
        }
    }
    fn add(&self, value: &[u8]) -> Result<(), Issue> {
        self.change(VaultChange::Add, value)
    }
    fn update(&self, value: &[u8]) -> Result<(), Issue> {
        self.change(VaultChange::Update, value)
    }
    fn delete(&self) -> Result<(), Issue> {
        self.change(VaultChange::Delete, &[])
    }
}
