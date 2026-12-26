// The plugin itself is an iOS-only dependency. Exercise its exact IPC models
// (including their serialization tests) in the regular host Rust suite.
#[allow(dead_code)]
#[path = "../plugins/tauri-plugin-iap/src/models.rs"]
mod storekit_models;
