//! Local sign-in and loopback remote control for the Apple Silicon simulator.
#[cfg(all(target_os = "ios", target_env = "sim"))]
mod app;

#[cfg(all(target_os = "ios", target_env = "sim"))]
fn main() {
    app::run();
}

#[cfg(not(all(target_os = "ios", target_env = "sim")))]
fn main() {
    eprintln!("Use the iOS Simulator target to run Work Local.");
}
