//! Compile only the phone's public Dev settings. The release verifier reads the
//! same bytes from the executable that the app uses to select its profile.
use std::{env, fs, path::PathBuf};

#[path = "../../release_profile.rs"]
pub mod release_profile;

fn main() {
    println!("cargo:rerun-if-changed=../../release-profiles.json");
    println!("cargo:rerun-if-changed=../../release_profile.rs");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=WORK_MOBILE_PROFILE");
    println!("cargo:rerun-if-env-changed=WORK_SOURCE_SHA");
    let lane = env::var("WORK_MOBILE_PROFILE").unwrap_or_default();
    let source = env::var("WORK_SOURCE_SHA").unwrap_or_default();
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("ios")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("sim")
    {
        assert_eq!(lane, "dev", "physical iPhones require packaged Dev");
        assert!(source.len() == 40 && source.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    let (_, dev) = release_profile::select_profile(Some("dev"), Some("development"))
        .expect("valid Work Dev profile");
    let info = serde_json::json!({
        "lane": lane,
        "source_sha": source,
        "bundle_id": dev.bundle_id,
        "api_url": dev.api_url,
        "billing_api_url": dev.billing_api_url,
        "web_url": dev.web_url,
        "auth_origin": dev.auth_origin,
        "client_id": dev.client_id,
        "pcr_environment": dev.pcr_environment,
        "relay": "https://relay-dev.maple.ai/",
    });
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("work-mobile.json"), info.to_string()).unwrap();
}
