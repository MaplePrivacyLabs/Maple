use sha2::{Digest, Sha256};
use std::{env, fs, path::Path};
use wasmparser::{ExternalKind, Operator, Parser, Payload};

// Between reactor calls the only mutable global must be the C stack
// pointer, which we check has unwound. The pinned module must not change
// its function table or drop passive segments. Revisit the snapshot format
// if a future toolchain needs state outside linear memory.
fn check_reactor(module: &[u8]) {
    let mut stack = None;
    let mut mutable = Vec::new();
    for section in Parser::new(0).parse_all(module) {
        match section.expect("WASI reactor") {
            Payload::GlobalSection(globals) => {
                for (i, global) in globals.into_iter().enumerate() {
                    if global.unwrap().ty.mutable {
                        mutable.push(i as u32);
                    }
                }
            }
            Payload::ExportSection(exports) => {
                for export in exports {
                    let export = export.unwrap();
                    if export.kind == ExternalKind::Global && export.name == "__stack_pointer" {
                        stack = Some(export.index);
                    }
                }
            }
            Payload::CodeSectionEntry(body) => {
                let mut ops = body.get_operators_reader().unwrap();
                while !ops.eof() {
                    match ops.read().unwrap() {
                        Operator::TableSet { .. }
                        | Operator::TableGrow { .. }
                        | Operator::TableInit { .. }
                        | Operator::TableFill { .. }
                        | Operator::TableCopy { .. }
                        | Operator::ElemDrop { .. }
                        | Operator::DataDrop { .. } => panic!("unexpected mutable reactor state"),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    assert_eq!(mutable, [stack.expect("export the stack pointer")]);
}

fn main() {
    println!("cargo:rustc-check-cfg=cfg(phone_python)");
    println!("cargo:rerun-if-env-changed=WORK_PHONE_PYTHON_DIR");
    if let Some(dir) = env::var_os("WORK_PHONE_PYTHON_DIR") {
        let dir = Path::new(&dir);
        let mut hash = Sha256::new();
        for path in [
            dir.join("python.wasm"),
            dir.join("python314.zip"),
            "python/worker.py".into(),
            "python/maple.py".into(),
            "Cargo.toml".into(),
            "src/lib.rs".into(),
            "src/wasi.rs".into(),
            "src/snapshot.rs".into(),
        ] {
            println!("cargo:rerun-if-changed={}", path.display());
            let bytes = fs::read(&path).expect("phone Python input");
            if path.ends_with("python.wasm") {
                check_reactor(&bytes);
            }
            hash.update(Sha256::digest(&bytes));
        }
        println!("cargo:rustc-env=PHONE_PYTHON_IMAGE={:x}", hash.finalize());
        println!("cargo:rustc-cfg=phone_python");
    } else if matches!(
        env::var("CARGO_CFG_TARGET_OS").as_deref(),
        Ok("ios" | "android")
    ) {
        panic!("Use Work's iOS or Android build script to include the pinned Python runtime");
    } else {
        println!("cargo:rustc-env=PHONE_PYTHON_IMAGE=unbundled");
    }
}
