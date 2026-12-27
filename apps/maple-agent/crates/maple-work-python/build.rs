use std::env;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(phone_python)");
    println!("cargo:rerun-if-env-changed=WORK_PHONE_PYTHON_DIR");
    if env::var_os("WORK_PHONE_PYTHON_DIR").is_some() {
        println!("cargo:rustc-cfg=phone_python");
    } else if matches!(
        env::var("CARGO_CFG_TARGET_OS").as_deref(),
        Ok("ios" | "android")
    ) {
        panic!("Use Work's iOS or Android build script to include the pinned Python runtime");
    }
}
