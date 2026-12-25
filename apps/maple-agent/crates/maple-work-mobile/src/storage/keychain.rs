//! Simulator-only Security.framework adapter. Called on the account thread.
use std::{
    fs,
    path::PathBuf,
    ptr::{self, NonNull},
};

use objc2_core_foundation::{CFBoolean, CFData, CFDictionary, CFRetained, CFString, CFType};
use objc2_foundation::{NSHomeDirectory, NSNumber, NSString, NSURL, NSURLIsExcludedFromBackupKey};
use objc2_security::{
    SecItemAdd, SecItemCopyMatching, SecItemDelete, SecItemUpdate, errSecInteractionNotAllowed,
    errSecItemNotFound, errSecSuccess, kSecAttrAccessible,
    kSecAttrAccessibleWhenUnlockedThisDeviceOnly, kSecAttrAccount, kSecAttrService,
    kSecAttrSynchronizable, kSecClass, kSecClassGenericPassword, kSecMatchLimit, kSecMatchLimitOne,
    kSecReturnData, kSecValueData,
};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{Issue, Item, Profile, Secret};

/// Keychain items may outlive the app. Bind the record to a random,
/// non-secret marker inside this installation's private container.
pub(super) fn installation() -> Result<Uuid, Issue> {
    let dir =
        PathBuf::from(NSHomeDirectory().to_string()).join("Library/Application Support/Work Local");
    fs::create_dir_all(&dir).map_err(|_| Issue::Storage)?;
    let path = NSString::from_str(dir.to_str().ok_or(Issue::Storage)?);
    let url = NSURL::fileURLWithPath_isDirectory(&path, true);
    // SAFETY: This Foundation resource key takes a Boolean NSNumber.
    unsafe {
        url.setResourceValue_forKey_error(
            Some(&NSNumber::numberWithBool(true)),
            NSURLIsExcludedFromBackupKey,
        )
    }
    .map_err(|_| Issue::Storage)?;
    let file = dir.join("installation");
    match fs::read(&file) {
        Ok(bytes) => {
            if let Ok(id) = Uuid::from_slice(&bytes)
                && !id.is_nil()
            {
                return Ok(id);
            }
            // Damaged marker. A new identity makes the old record unusable.
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(Issue::Storage),
    }
    let id = Uuid::new_v4();
    let temp = dir.join("new-installation");
    fs::write(&temp, id.as_bytes()).map_err(|_| Issue::Storage)?;
    fs::rename(temp, file).map_err(|_| Issue::Storage)?;
    Ok(id)
}

pub(super) struct Keychain {
    service: &'static str,
    account: String,
}

impl Keychain {
    pub(super) fn new(profile: Profile) -> Self {
        Self {
            service: if profile.is_dev_relay() {
                "cloud.opensecret.maple.agent.dev-relay-simulator.session.v1"
            } else {
                "cloud.opensecret.maple.agent.local-simulator.session.v1"
            },
            account: profile.keychain_scope(),
        }
    }

    pub(super) fn controller(profile: Profile, installation: Uuid, user: Uuid) -> Self {
        Self {
            service: if profile.is_dev_relay() {
                "cloud.opensecret.maple.agent.dev-relay-simulator.controller.v1"
            } else {
                "cloud.opensecret.maple.agent.local-simulator.controller.v1"
            },
            account: format!("{}/{installation}/{user}", profile.keychain_scope()),
        }
    }

    pub(super) fn updates(profile: Profile, installation: Uuid, user: Uuid, host: &str) -> Self {
        use sha2::{Digest, Sha256};
        let host = Sha256::digest(host.as_bytes());
        Self {
            service: if profile.is_dev_relay() {
                "cloud.opensecret.maple.agent.dev-relay-simulator.updates.v1"
            } else {
                "cloud.opensecret.maple.agent.local-simulator.updates.v1"
            },
            account: format!(
                "{}/{installation}/{user}/{host:x}",
                profile.keychain_scope()
            ),
        }
    }

    pub(super) fn library(profile: Profile, installation: Uuid, user: Uuid) -> Self {
        Self {
            service: if profile.is_dev_relay() {
                "cloud.opensecret.maple.agent.dev-relay-simulator.library.v1"
            } else {
                "cloud.opensecret.maple.agent.local-simulator.library.v1"
            },
            account: format!("{}/{installation}/{user}", profile.keychain_scope()),
        }
    }

    fn query(&self, extra: &[(&CFString, &CFType)]) -> CFRetained<CFDictionary<CFString, CFType>> {
        let service = CFString::from_str(self.service);
        let profile = CFString::from_str(&self.account);
        // SAFETY: Security exports immutable CFString constants. The dictionary
        // retains the keys and values before the local references are dropped.
        let (mut keys, mut values) = unsafe {
            (
                vec![
                    kSecClass,
                    kSecAttrService,
                    kSecAttrAccount,
                    kSecAttrSynchronizable,
                ],
                vec![
                    kSecClassGenericPassword.as_ref(),
                    service.as_ref(),
                    profile.as_ref(),
                    CFBoolean::new(false).as_ref(),
                ],
            )
        };
        for &(key, value) in extra {
            keys.push(key);
            values.push(value);
        }
        CFDictionary::from_slices(&keys, &values)
    }
}

fn check(status: i32) -> Result<(), Issue> {
    if status == errSecSuccess {
        Ok(())
    } else if status == errSecInteractionNotAllowed {
        Err(Issue::Locked)
    } else {
        Err(Issue::Storage)
    }
}

impl Item for Keychain {
    fn read(&self) -> Result<Option<Secret>, Issue> {
        let mut result = ptr::null();
        // SAFETY: Request one data object. On success the Copy rule transfers
        // a retained object to the caller. Verify its type before reading.
        let status = unsafe {
            let query = self.query(&[
                (kSecReturnData, CFBoolean::new(true).as_ref()),
                (kSecMatchLimit, kSecMatchLimitOne.as_ref()),
            ]);
            SecItemCopyMatching(query.as_opaque(), &mut result)
        };
        if status == errSecItemNotFound {
            return Ok(None);
        }
        check(status)?;
        let ptr = NonNull::new(result.cast_mut()).ok_or(Issue::Storage)?;
        // SAFETY: non-null retained object returned by SecItemCopyMatching above.
        let value = unsafe { CFRetained::from_raw(ptr) };
        let data = value.downcast::<CFData>().map_err(|_| Issue::Storage)?;
        Ok(Some(Zeroizing::new(data.to_vec())))
    }

    fn add(&self, value: &[u8]) -> Result<(), Issue> {
        let data = CFData::from_bytes(value);
        // SAFETY: The query owns all attributes, using the app's default
        // access group. No returned object or synchronization is requested.
        unsafe {
            let query = self.query(&[
                (
                    kSecAttrAccessible,
                    kSecAttrAccessibleWhenUnlockedThisDeviceOnly.as_ref(),
                ),
                (kSecValueData, data.as_ref()),
            ]);
            check(SecItemAdd(query.as_opaque(), ptr::null_mut()))
        }
    }

    fn update(&self, value: &[u8]) -> Result<(), Issue> {
        let data = CFData::from_bytes(value);
        // SAFETY: The query matches only this profile's generic password.
        // Replace the entire item in place, preserving its protection class.
        unsafe {
            let edit =
                CFDictionary::<CFString, CFType>::from_slices(&[kSecValueData], &[data.as_ref()]);
            check(SecItemUpdate(self.query(&[]).as_opaque(), edit.as_opaque()))
        }
    }

    fn delete(&self) -> Result<(), Issue> {
        // SAFETY: Delete only this app's exact service and profile slot.
        let status = unsafe { SecItemDelete(self.query(&[]).as_opaque()) };
        if status == errSecItemNotFound {
            Ok(())
        } else {
            check(status)
        }
    }
}
