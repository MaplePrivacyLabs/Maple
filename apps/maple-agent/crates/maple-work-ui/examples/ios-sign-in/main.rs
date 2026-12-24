//! Offline sign-in preview for the Apple Silicon iOS Simulator.

#[cfg(all(target_os = "ios", target_env = "sim"))]
mod native;
#[cfg(all(target_os = "ios", target_env = "sim"))]
mod preview;

#[cfg(all(target_os = "ios", target_env = "sim"))]
fn main() {
    preview::run();
}

#[cfg(not(all(target_os = "ios", target_env = "sim")))]
fn main() {
    eprintln!("Use the iOS Simulator target to preview the Work sign-in page.");
}
