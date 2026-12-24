//! Explicit Dev simulator client. Uses the Dev relay with direct paths disabled.
#[cfg(all(target_os = "ios", target_env = "sim"))]
#[path = "../iphone/app/mod.rs"]
mod app;

#[cfg(all(target_os = "ios", target_env = "sim"))]
fn main() {
    app::run(maple_work_mobile::Profile::dev_relay());
}

#[cfg(not(all(target_os = "ios", target_env = "sim")))]
fn main() {
    eprintln!("Use the iOS Simulator target to run Work Dev Relay.");
}
