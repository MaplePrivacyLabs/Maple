//! A chat's idle Python state can hold private values. Never park the
//! account, host tools, document store, worker, or an in-flight request.
use crate::storage::chats::{ChatInstance, Chats};
use maple_work_python::{Failure, Runtime, Session};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

// Guest memory can grow to 80 MiB in one chat. Bound both the number of
// interpreters and their combined linear memory, including the newest one.
const CAPACITY: usize = 2;
const LINEAR_BYTES: usize = 96 * 1024 * 1024;

#[derive(Clone, Default)]
pub(super) struct Scratchpads(Arc<Mutex<VecDeque<(ChatInstance, Scratchpad)>>>);

pub(super) struct Scratchpad {
    pub session: Session,
    // Only deduplicate writes from this interpreter. The digest never leaves memory.
    written: Option<[u8; 32]>,
}

impl Scratchpad {
    pub fn open(
        chats: &Chats,
        chat: &ChatInstance,
        running: impl Fn() -> bool + Copy,
    ) -> Result<Self, Failure> {
        let runtime = Runtime::bundled()?;
        let mut session = runtime.start(running)?;
        let mut written = None;
        // A damaged or incompatible cache cannot block the chat. Never
        // continue with a guest that might have partially loaded data.
        if let Ok(Some(data)) = chats.python_data(chat) {
            if session.restore(&data, running).is_ok() {
                written = Some(Sha256::digest(&data).into());
            } else {
                drop(session);
                session = runtime.start(running)?;
            }
        }
        Ok(Self { session, written })
    }

    /// Read-only cells frequently leave a large file buffer unchanged.
    pub fn save(&mut self, chats: &Chats, chat: &ChatInstance, data: &[u8]) {
        let digest = Sha256::digest(data).into();
        if self.written == Some(digest) {
            return;
        }
        self.written = None;
        if chats.save_python(chat, data).is_ok() {
            self.written = Some(digest);
        } else {
            // Avoid resurrecting an older snapshot after an unsuccessful write.
            let _ = chats.save_python(chat, &[]);
        }
    }
}

impl Scratchpads {
    pub fn has(&self, chat: &ChatInstance) -> bool {
        self.0
            .lock()
            .is_ok_and(|idle| idle.iter().any(|(id, _)| id == chat))
    }

    pub fn take(&self, chat: &ChatInstance) -> Option<Scratchpad> {
        let mut idle = self.0.lock().ok()?;
        let index = idle.iter().position(|(id, _)| id == chat)?;
        Some(idle.remove(index)?.1)
    }

    pub fn park(&self, chat: &ChatInstance, session: Scratchpad) {
        let Ok(mut idle) = self.0.lock() else { return };
        idle.retain(|(id, _)| id != chat);
        idle.push_front((chat.clone(), session));
        idle.truncate(CAPACITY);
        while idle
            .iter()
            .map(|(_, vm)| vm.session.linear_bytes())
            .sum::<usize>()
            > LINEAR_BYTES
        {
            idle.pop_back();
        }
    }

    pub fn forget(&self, chat: &str) {
        if let Ok(mut idle) = self.0.lock() {
            idle.retain(|(id, _)| id.id != chat);
        }
    }

    pub fn trim(&self) {
        if let Ok(mut idle) = self.0.lock() {
            idle.clear();
        }
    }
}
