# Maple Agent KDF

Maple Agent uses Argon2id to derive the wrapping key for its encrypted store.
RustCrypto Argon2 0.6.0 frees its built-in scratch buffer without clearing it,
even with the `zeroize` feature enabled. This crate allocates the buffer
fallibly and wipes its full capacity on drop. Maple Agent validates the store
parameters and supplies the locked output buffer.
[RustCrypto issue #957](https://github.com/RustCrypto/password-hashes/issues/957)

Rust compiles the generic `Vec<Block>` wipe in the crate that calls it.
Keeping that call in a crate pinned to `opt-level = 1` keeps the wipe fast
whatever level the rest of the Agent workspace uses in dev and test builds.
