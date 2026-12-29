//! The account worker owns one controller store after verifying the account.
//! The Keychain item survives sign-out. Discovery labels, routes, pairing
//! codes, task titles, paths and message bodies never enter this record.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use serde::{Deserialize, Serialize};
use uuid::{Uuid, Variant};
use zeroize::Zeroizing;

use super::{Issue, Item, Secret, Storage};

type Window = [u8; 16];

// Keep headroom for acknowledgements and one unresolved send per host,
// even at the lifetime attempt limit. Never recycle a consumed window.
const MAX_HOSTS: usize = 64;
const MAX_ATTEMPTS: usize = 256;
const MAX_BYTES: usize = 64 * 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UncertainSend {
    pub host: String,
    pub grant: Window,
    pub session_id: String,
    // Older records cannot prove continuity after a lost connection.
    #[serde(default)]
    pub incarnation: Option<Uuid>,
    pub id: Uuid,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Peer {
    pub host_grant: Option<Window>,
    pub pending_confirmation: Option<Window>,
    uncertain: Option<UncertainSend>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u8,
    installation: Uuid,
    origin: String,
    project: Uuid,
    channel: String,
    user: Uuid,
    key: Zeroizing<[u8; 32]>,
    attempts: BTreeMap<String, Vec<Window>>,
    peers: BTreeMap<String, Peer>,
}

fn valid_host(host: &str) -> bool {
    host.len() == 64
        && host
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

// Match the desktop store's hyphenated task UUIDs, preserving the original
// case for exact lookup.
fn valid_task(id: &str) -> bool {
    id.len() == 36 && Uuid::try_parse(id).is_ok()
}

impl Record {
    fn valid(&self) -> bool {
        if *self.key == [0; 32]
            || self.attempts.len() > MAX_HOSTS
            || self.attempts.values().map(Vec::len).sum::<usize>() > MAX_ATTEMPTS
        {
            return false;
        }
        for (host, windows) in &self.attempts {
            if !valid_host(host)
                || windows.is_empty()
                || windows.contains(&[0; 16])
                || windows.iter().collect::<BTreeSet<_>>().len() != windows.len()
            {
                return false;
            }
        }
        for (host, peer) in &self.peers {
            // A pending proof cannot authorize control, even after a restart.
            let window = match (peer.host_grant, peer.pending_confirmation) {
                (Some(window), None) | (None, Some(window)) => window,
                _ => return false,
            };
            if !self.attempts.get(host).is_some_and(|a| a.contains(&window)) {
                return false;
            }
            if let Some(send) = &peer.uncertain
                && (send.host != *host
                    || peer.host_grant != Some(send.grant)
                    || !valid_task(&send.session_id)
                    || send.incarnation.is_some_and(|i| i.is_nil())
                    || send.id.get_version_num() != 4
                    || send.id.get_variant() != Variant::RFC4122)
            {
                return false;
            }
        }
        true
    }

    fn encode(&self) -> Result<Secret, Issue> {
        // A fixed writer refuses oversized records without reallocating a
        // buffer containing the identity key.
        let mut bytes = Zeroizing::new(vec![0; MAX_BYTES]);
        let mut out = bytes.as_mut_slice();
        serde_json::to_writer(&mut out, self).map_err(|_| Issue::Storage)?;
        let written = MAX_BYTES - out.len();
        bytes.truncate(written);
        Ok(bytes)
    }
}

pub struct ControllerStore {
    item: Arc<dyn Item>,
    record: Record,
    // A reservation survives restart only as consumed history. A stale
    // proof cannot recreate a forgotten peer from that history.
    reserved: Option<(String, Window)>,
}

impl Storage {
    /// The initial phone screen only needs to know whether there can be
    /// saved pairings. Opening a controller for the first time creates it.
    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn has_controller(&self, user: Uuid) -> Result<bool, Issue> {
        Ok(
            super::keychain::Keychain::controller(self.profile, self.installation, user)
                .read()?
                .is_some(),
        )
    }

    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub fn controller(&self, user: Uuid) -> Result<ControllerStore, Issue> {
        let item = super::keychain::Keychain::controller(self.profile, self.installation, user);
        ControllerStore::open(self, user, Arc::new(item))
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn controller(&self, _: Uuid) -> Result<ControllerStore, Issue> {
        Err(Issue::Configuration)
    }
}

impl ControllerStore {
    #[cfg(any(test, target_os = "ios", target_os = "android"))]
    fn open(storage: &Storage, user: Uuid, item: Arc<dyn Item>) -> Result<Self, Issue> {
        use rand::{RngCore, rngs::OsRng};

        if user.is_nil() || storage.installation.is_nil() {
            return Err(Issue::Identity);
        }
        let record = if let Some(bytes) = item.read()? {
            if bytes.len() > MAX_BYTES {
                return Err(Issue::Identity);
            }
            let record: Record = serde_json::from_slice(&bytes).map_err(|_| Issue::Identity)?;
            if record.version != 1
                || record.installation != storage.installation
                || record.origin != storage.profile.origin()
                || record.project != storage.profile.project
                || record.channel != storage.profile.route.channel()
                || record.user != user
                || !record.valid()
                // Reject duplicate map keys or missing optional fields rather
                // than silently discarding an attempt or unresolved send.
                || *record.encode()? != *bytes
            {
                return Err(Issue::Identity);
            }
            record
        } else {
            let mut key = Zeroizing::new([0; 32]);
            OsRng
                .try_fill_bytes(&mut *key)
                .map_err(|_| Issue::Storage)?;
            let record = Record {
                version: 1,
                installation: storage.installation,
                origin: storage.profile.origin(),
                project: storage.profile.project,
                channel: storage.profile.route.channel().to_owned(),
                user,
                key,
                attempts: BTreeMap::new(),
                peers: BTreeMap::new(),
            };
            if !record.valid() {
                return Err(Issue::Storage);
            }
            item.add(&record.encode()?)?;
            record
        };
        Ok(Self {
            item,
            record,
            reserved: None,
        })
    }

    fn edit(&mut self, apply: impl FnOnce(&mut Record) -> Result<(), Issue>) -> Result<(), Issue> {
        let mut next = self.record.clone();
        apply(&mut next)?;
        if !next.valid() {
            return Err(Issue::Storage);
        }
        // Update only. A missing or locked slot must never recreate a key
        // or expose a transition that has not committed to the Keychain.
        self.item.update(&next.encode()?)?;
        self.record = next;
        Ok(())
    }

    pub fn key(&self) -> &[u8; 32] {
        &self.record.key
    }

    pub fn peers(&self) -> &BTreeMap<String, Peer> {
        &self.record.peers
    }

    pub fn attempted(&self, host: &str, window: Window) -> bool {
        self.record
            .attempts
            .get(host)
            .is_some_and(|a| a.contains(&window))
    }

    /// Must succeed before the first code-derived message goes on the wire.
    pub fn reserve_attempt(&mut self, host: &str, window: Window) -> Result<(), Issue> {
        if !valid_host(host)
            || self.attempted(host, window)
            || self
                .peers()
                .get(host)
                .is_some_and(|p| p.pending_confirmation.is_some() || p.uncertain.is_some())
        {
            return Err(Issue::Storage);
        }
        self.edit(|record| {
            record
                .attempts
                .entry(host.to_owned())
                .or_default()
                .push(window);
            Ok(())
        })?;
        self.reserved = Some((host.to_owned(), window));
        Ok(())
    }

    /// Save the verified host proof before sending the controller's final tag.
    pub fn remember_host_proof(&mut self, host: &str, window: Window) -> Result<(), Issue> {
        if !self
            .reserved
            .as_ref()
            .is_some_and(|(h, w)| h == host && *w == window)
            || self.uncertain(host).is_some()
        {
            return Err(Issue::Storage);
        }
        self.edit(|record| {
            record.peers.insert(
                host.to_owned(),
                Peer {
                    host_grant: None,
                    pending_confirmation: Some(window),
                    uncertain: None,
                },
            );
            Ok(())
        })?;
        self.reserved = None;
        Ok(())
    }

    pub fn confirm_host(&mut self, host: &str, window: Window) -> Result<(), Issue> {
        self.edit(|record| {
            let peer = record.peers.get_mut(host).ok_or(Issue::Storage)?;
            if peer.pending_confirmation != Some(window) {
                return Err(Issue::Storage);
            }
            peer.host_grant = Some(window);
            peer.pending_confirmation = None;
            Ok(())
        })
    }

    /// Forget local authority only. Resolve or explicitly acknowledge an
    /// outstanding send first, even when the host is no longer discoverable.
    pub fn forget(&mut self, host: &str) -> Result<(), Issue> {
        if !valid_host(host) || self.uncertain(host).is_some() {
            return Err(Issue::Storage);
        }
        self.edit(|record| {
            record.peers.remove(host);
            Ok(())
        })?;
        if self.reserved.as_ref().is_some_and(|(h, _)| h == host) {
            self.reserved = None;
        }
        Ok(())
    }

    pub fn uncertain(&self, host: &str) -> Option<&UncertainSend> {
        self.peers().get(host)?.uncertain.as_ref()
    }

    /// Reserve a fresh mutation ID before sending. Only an exact receipt or
    /// explicit user acknowledgement can release this computer's slot.
    pub fn begin_send(
        &mut self,
        host: &str,
        grant: Window,
        session_id: &str,
        incarnation: Uuid,
        id: Uuid,
    ) -> Result<Uuid, Issue> {
        if !valid_task(session_id) {
            return Err(Issue::Storage);
        }
        self.edit(|record| {
            let peer = record.peers.get_mut(host).ok_or(Issue::Storage)?;
            if peer.host_grant != Some(grant) || peer.uncertain.is_some() {
                return Err(Issue::Storage);
            }
            peer.uncertain = Some(UncertainSend {
                host: host.to_owned(),
                grant,
                session_id: session_id.to_owned(),
                incarnation: Some(incarnation),
                id,
            });
            Ok(())
        })?;
        Ok(id)
    }

    pub fn resolve_send(&mut self, host: &str, id: Uuid) -> Result<(), Issue> {
        self.edit(|record| {
            let peer = record.peers.get_mut(host).ok_or(Issue::Storage)?;
            if peer.uncertain.as_ref().map(|send| send.id) != Some(id) {
                return Err(Issue::Storage);
            }
            peer.uncertain = None;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests;
