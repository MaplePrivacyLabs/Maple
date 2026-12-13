use argon2::{Algorithm, Argon2, Block, Params, Version};
use zeroize::Zeroize;

#[derive(Debug)]
pub enum AllocationError {
    InvalidParameters,
    OutOfMemory,
}

/// Owns the scratch memory for Argon2id v1.3 with a 32-byte output.
pub struct Argon2Scratch {
    argon2: Argon2<'static>,
    blocks: Vec<Block>,
}

impl Argon2Scratch {
    pub fn allocate(memory_kib: u32, passes: u32, lanes: u32) -> Result<Self, AllocationError> {
        let params = Params::new(memory_kib, passes, lanes, Some(32))
            .map_err(|_| AllocationError::InvalidParameters)?;
        let count = params.block_count();
        let mut blocks = Vec::new();
        // Reserve fallibly so a failed allocation is reportable to the caller.
        blocks
            .try_reserve_exact(count)
            .map_err(|_| AllocationError::OutOfMemory)?;
        blocks.resize(count, Block::new());
        Ok(Self {
            argon2: Argon2::new(Algorithm::Argon2id, Version::V0x13, params),
            blocks,
        })
    }

    pub fn hash_password_into(
        &mut self,
        password: &[u8],
        salt: &[u8; 32],
        output: &mut [u8; 32],
    ) -> Result<(), argon2::Error> {
        self.argon2.hash_password_into_with_memory(
            password,
            salt,
            output,
            self.blocks.as_mut_slice(),
        )
    }
}

impl Drop for Argon2Scratch {
    fn drop(&mut self) {
        // Keep the generic Vec wipe in this crate, including spare capacity.
        self.blocks.zeroize();
    }
}
