//! Local simulator client. Only an explicit loopback API can sign in.
#[cfg(all(target_os = "ios", target_env = "sim"))]
#[path = "../iphone/app/mod.rs"]
mod app;

#[cfg(all(target_os = "ios", target_env = "sim"))]
fn main() {
    app::run(maple_work_mobile::Profile::local(
        option_env!("WORK_SIMULATOR_API").unwrap_or_default(),
        option_env!("WORK_SIMULATOR_PROJECT").unwrap_or_default(),
    ));
}

#[cfg(not(all(target_os = "ios", target_env = "sim")))]
fn main() {
    eprintln!("Use the iOS Simulator target to run Work Local.");
}
