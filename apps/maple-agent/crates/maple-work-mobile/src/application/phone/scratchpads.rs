//! A chat's idle Python state can hold private values. Never park the
//! account, host tools, document store, worker, or an in-flight request.
use crate::storage::chats::{ChatInstance, Chats, PYTHON_TTL};
use maple_work_python::{Failure, Runtime, Session};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::SystemTime,
};

// Guest memory can grow to 80 MiB in one chat. Bound both the number of
// interpreters and their combined linear memory, including the newest one.
const CAPACITY: usize = 2;
const LINEAR_BYTES: usize = 96 * 1024 * 1024;

#[derive(Clone, Default)]
pub(super) struct Scratchpads(Arc<Mutex<VecDeque<Idle>>>);

struct Idle {
    chat: ChatInstance,
    session: Session,
    saved: SystemTime,
}

impl Scratchpads {
    pub fn open(
        chats: &Chats,
        chat: &ChatInstance,
        running: impl Fn() -> bool + Copy,
    ) -> Result<Session, Failure> {
        let runtime = Runtime::bundled()?;
        // A damaged or incompatible cache cannot block the chat. Never
        // continue with a guest that might have partially loaded data.
        match chats.python_data(chat) {
            Ok(Some(data)) => match runtime.restore(&data, running) {
                Ok(session) => return Ok(session),
                Err(Failure::Cancelled) => return Err(Failure::Cancelled),
                Err(_) => {}
            },
            Ok(None) => return runtime.start(running),
            Err(_) => {}
        }
        let _ = chats.discard_python_if(chat, running);
        runtime.start(running)
    }

    fn idle(&self) -> Option<std::sync::MutexGuard<'_, VecDeque<Idle>>> {
        let mut idle = self.0.lock().ok()?;
        idle.retain(|pad| pad.saved.elapsed().is_ok_and(|age| age < PYTHON_TTL));
        Some(idle)
    }

    pub fn expire(&self) {
        drop(self.idle());
    }

    pub fn has(&self, chat: &ChatInstance) -> bool {
        self.idle()
            .is_some_and(|idle| idle.iter().any(|pad| &pad.chat == chat))
    }

    pub fn take(&self, chat: &ChatInstance) -> Option<Session> {
        let mut idle = self.idle()?;
        let index = idle.iter().position(|pad| &pad.chat == chat)?;
        Some(idle.remove(index)?.session)
    }

    pub fn park(&self, chat: &ChatInstance, session: Session) {
        let Some(mut idle) = self.idle() else { return };
        idle.retain(|pad| &pad.chat != chat);
        idle.push_front(Idle {
            chat: chat.clone(),
            session,
            saved: SystemTime::now(),
        });
        idle.truncate(CAPACITY);
        while idle
            .iter()
            .map(|pad| pad.session.linear_bytes())
            .sum::<usize>()
            > LINEAR_BYTES
        {
            idle.pop_back();
        }
    }

    pub fn forget(&self, chat: &str) {
        if let Some(mut idle) = self.idle() {
            idle.retain(|pad| pad.chat.id != chat);
        }
    }

    pub fn trim(&self) {
        if let Ok(mut idle) = self.0.lock() {
            idle.clear();
        }
    }
}
