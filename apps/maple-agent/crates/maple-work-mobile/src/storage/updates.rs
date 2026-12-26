//! A status read after termination must be able to match the original
//! installation. This slot is independent of the pending chat send ledger.
//! It contains no executable material and never dispatches a command.
use super::{Issue, Item, Storage};
use maple_work_remote::update::{InstallCommand, InstallRequest};
use std::sync::Arc;
use uuid::Uuid;
use zeroize::Zeroizing;

pub(crate) struct Journal {
    item: Arc<dyn Item>,
    grant: [u8; 16],
    exists: bool,
    pub pending: Option<InstallRequest>,
}

impl Storage {
    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn updates(
        &self,
        user: Uuid,
        host: &str,
        grant: [u8; 16],
    ) -> Result<Journal, Issue> {
        let slot = super::keychain::Keychain::updates(self.profile, self.installation, user, host);
        Journal::read(Arc::new(slot), grant)
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub(crate) fn updates(&self, _: Uuid, _: &str, _: [u8; 16]) -> Result<Journal, Issue> {
        Err(Issue::Configuration)
    }
}

impl Journal {
    #[cfg(any(test, target_os = "ios", target_os = "android"))]
    fn read(item: Arc<dyn Item>, grant: [u8; 16]) -> Result<Self, Issue> {
        let bytes = item.read()?;
        let pending = match bytes.as_deref() {
            None => None,
            Some(raw) if raw.len() <= 2048 => {
                let saved: InstallCommand =
                    serde_json::from_slice(raw).map_err(|_| Issue::Storage)?;
                (saved.expected_grant == grant).then_some(saved.request)
            }
            _ => return Err(Issue::Storage),
        };
        Ok(Self {
            item,
            grant,
            exists: bytes.is_some(),
            pending,
        })
    }

    pub(crate) fn begin(&mut self, request: &InstallRequest) -> Result<(), Issue> {
        if self.pending.is_some() || request.validate().is_err() {
            return Err(Issue::Storage);
        }
        let bytes = Zeroizing::new(
            serde_json::to_vec(&InstallCommand {
                expected_grant: self.grant,
                request: request.clone(),
            })
            .map_err(|_| Issue::Storage)?,
        );
        if self.exists {
            self.item.update(&bytes)?;
        } else {
            self.item.add(&bytes)?;
        }
        self.exists = true;
        self.pending = Some(request.clone());
        Ok(())
    }

    pub(crate) fn clear(&mut self, request: &InstallRequest) -> Result<(), Issue> {
        if self.pending.as_ref() != Some(request) {
            return Err(Issue::Storage);
        }
        self.item.delete()?;
        self.pending = None;
        self.exists = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use maple_work_remote::update::ReleaseIdentity;

    fn attempt() -> InstallRequest {
        InstallRequest {
            operation_id: Uuid::new_v4().to_string(),
            target: ReleaseIdentity {
                version: "1.2.3".into(),
                build: "103".into(),
                source_sha: "a".repeat(40),
                manifest_sha256: "b".repeat(64),
            },
        }
    }

    #[test]
    fn interrupted_requests_survive_reopen_but_cannot_follow_a_new_pairing() {
        let (_, item) = super::super::tests::slot();
        let original = attempt();
        let mut slot = Journal::read(item.clone(), [1; 16]).unwrap();
        *item.failure.lock().unwrap() = Some(Issue::Locked);
        assert_eq!(slot.begin(&original), Err(Issue::Locked));
        assert!(slot.pending.is_none());
        *item.failure.lock().unwrap() = None;
        slot.begin(&original).unwrap();
        let mut restored = Journal::read(item.clone(), [1; 16]).unwrap();
        assert_eq!(restored.pending.as_ref(), Some(&original));
        assert!(restored.begin(&attempt()).is_err());
        assert!(restored.clear(&attempt()).is_err());
        let mut next = Journal::read(item.clone(), [2; 16]).unwrap();
        assert!(next.pending.is_none());
        let new = attempt();
        next.begin(&new).unwrap();
        Journal::read(item.clone(), [2; 16])
            .unwrap()
            .clear(&new)
            .unwrap();
        assert!(item.read().unwrap().is_none());
    }
}
