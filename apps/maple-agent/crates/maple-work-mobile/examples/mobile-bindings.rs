//! Generate bindings from the actual mobile archive. Never check in generated code.
use uniffi::{GenerateOptions, TargetLanguage};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let [source, out_dir]: [String; 2] = std::env::args()
        .skip(1)
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "expected the static library and output directory")?;
    uniffi::generate(GenerateOptions {
        languages: vec![TargetLanguage::Swift],
        source: source.into(),
        out_dir: out_dir.into(),
        crate_filter: Some("maple_work_mobile".into()),
        metadata_no_deps: true,
        ..Default::default()
    })?;
    Ok(())
}
