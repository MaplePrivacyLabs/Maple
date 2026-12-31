# On-device dictation dependencies

Maple Work uses the [Apache-2.0 TinyASR source and recognition models](https://github.com/dkaraush/tinyasr/tree/c2e03f26442ab2e4b9e14c3919a85eede2f86d84#license).
The desktop app builds the local Rust package in [tinyasr](tinyasr).
The crates.io package with the same version number (0.1.0) has different
source and licensing. Keep the path dependency when updating Cargo.

The app downloads model files on demand. The voice detector is
[Silero VAD](https://github.com/snakers4/silero-vad) under the
[MIT license](silero-LICENSE). Run `maple-agent --dictation-licenses`
to print both license texts from the desktop binary.

## Updating

1. Check the upstream license, notices and package file list at the new
   revision. Copy the package files unchanged from that revision, including
   `src/`, `include/`, `Cargo.toml`, `LICENSE` and `README.md`. Leave out
   model files and browser examples.
2. Update the revision link above and check the model revision, sizes and
   SHA-256 hashes in `app/src/audio/local.rs` and `app/src/audio/local/catalog.rs`.
3. Run the [catalog validation test](../docs/scenario-checklist.md#validate-the-tinyasr-catalog)
   against all packs and verify the license output.
