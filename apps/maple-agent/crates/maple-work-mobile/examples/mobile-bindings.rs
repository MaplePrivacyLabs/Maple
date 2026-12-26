//! Generate bindings from the actual mobile archive. Never check in generated code.
use uniffi::{GenerateOptions, TargetLanguage};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let source = args.next().ok_or("expected the compiled library")?;
    let out_dir = args.next().ok_or("expected an output directory")?;
    let language = match (args.next().as_deref(), args.next()) {
        (None | Some("swift"), None) => TargetLanguage::Swift,
        (Some("kotlin"), None) => TargetLanguage::Kotlin,
        _ => return Err("expected swift or kotlin".into()),
    };
    uniffi::generate(GenerateOptions {
        languages: vec![language],
        source: source.into(),
        out_dir: out_dir.into(),
        config_override: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/mobile-bindings.toml").into()),
        crate_filter: Some("maple_work_mobile".into()),
        metadata_no_deps: true,
        ..Default::default()
    })?;
    Ok(())
}
