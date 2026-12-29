//! A snapshot is executable guest state. Only the app can create one, and
//! it must authenticate it for this chat before calling restore. Never read
//! one from a user file, the model, or a guest operation.
use super::{Cancelled, Interrupted, Limit, Result, Runtime, Session, wasi::CAP};
use std::io::Write;
use zeroize::Zeroizing;

pub const IMAGE_ID: &str = env!("PHONE_PYTHON_IMAGE");
// Allow for framing even on incompressible data. The raw memory size
// comes from the reactor and is validated independently on restore.
pub const CHECKPOINT_LIMIT: usize = CAP + 1024 * 1024;
const PAGE: usize = 65536;

impl Session {
    /// At rest, there are no native execution frames and no host request.
    /// Never ask Python to walk its heap or call a user serialization hook.
    pub fn checkpoint(&self, running: impl Fn() -> bool) -> Result<Zeroizing<Vec<u8>>> {
        if !self.ready {
            return Err(Interrupted);
        }
        if !running() {
            return Err(Cancelled);
        }
        let state = self.store.data();
        let mut bytes = Zeroizing::new(Vec::new());
        bytes.extend(IMAGE_ID.as_bytes());
        bytes.extend(self.memory.size(&self.store).to_le_bytes());
        bytes.extend(state.nanos().to_le_bytes());
        // These are offsets into the immutable library, never real handles.
        for cursor in state.cursors {
            bytes.push(cursor.is_some() as u8);
            bytes.extend(cursor.unwrap_or_default().to_le_bytes());
        }
        let mut encoder = zstd::Encoder::new(&mut *bytes, 1).map_err(|_| Interrupted)?;
        for block in self.memory.data(&self.store).chunks(1024 * 1024) {
            if !running() {
                return Err(Cancelled);
            }
            encoder.write_all(block).map_err(|_| Interrupted)?;
        }
        encoder.finish().map_err(|_| Interrupted)?;
        if bytes.len() > CHECKPOINT_LIMIT {
            return Err(Limit);
        }
        Ok(bytes)
    }
}

fn take_u64(bytes: &mut &[u8]) -> Result<u64> {
    let (field, rest) = bytes.split_first_chunk().ok_or(Interrupted)?;
    *bytes = rest;
    Ok(u64::from_le_bytes(*field))
}

impl Runtime {
    /// Fresh host state and fresh budgets. No guest code runs until the
    /// next explicit cell. No memory is loaded into a suspended machine.
    pub fn restore(&self, data: &[u8], running: impl Fn() -> bool) -> Result<Session> {
        if !running() {
            return Err(Cancelled);
        }
        if data.len() > CHECKPOINT_LIMIT {
            return Err(Limit);
        }
        let mut bytes = data.strip_prefix(IMAGE_ID.as_bytes()).ok_or(Interrupted)?;
        let pages = take_u64(&mut bytes)?;
        if pages > (CAP / PAGE) as u64 {
            return Err(Limit);
        }
        let (mut session, _) = self.instantiate()?;
        let state = session.store.data_mut();
        state.elapsed = take_u64(&mut bytes)?;
        for cursor in &mut state.cursors {
            let (open, rest) = bytes.split_first().ok_or(Interrupted)?;
            bytes = rest;
            let offset = take_u64(&mut bytes)?;
            *cursor = match open {
                0 => None,
                1 => Some(offset),
                _ => return Err(Interrupted),
            };
        }
        let extra = pages
            .checked_sub(session.memory.size(&session.store))
            .ok_or(Interrupted)?;
        if extra > 0 {
            session
                .memory
                .grow(&mut session.store, extra)
                .map_err(|_| Limit)?;
        }
        let memory = session.memory.data_mut(&mut session.store);
        if zstd::bulk::decompress_to_buffer(bytes, memory).map_err(|_| Interrupted)? != memory.len()
        {
            return Err(Interrupted);
        }
        if !running() {
            return Err(Cancelled);
        }
        session.ready = true;
        Ok(session)
    }
}
