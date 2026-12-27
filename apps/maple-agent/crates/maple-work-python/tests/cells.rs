#![cfg(phone_python)]
use maple_work_python::{Failure, Runtime, Session, Step};

fn start() -> Session {
    Runtime::bundled().unwrap().start(|| true).unwrap()
}
fn eval(vm: &mut Session, code: &str, expected: &str) {
    assert_eq!(
        vm.run(code, || true),
        Ok(Step::Done {
            text: format!("{expected}\n"),
            error: false
        })
    );
}

#[test]
fn cells_share_state_and_recover() {
    let mut vm = start();
    eval(&mut vm, "v=40\nv+2", "42");
    assert!(matches!(
        vm.run("1/0", || true),
        Ok(Step::Done { error: true, .. })
    ));
    eval(&mut vm, "(_+v)", "82");
    eval(&mut vm, "async def f(): return 8\nawait f()", "8");
    eval(&mut start(), "'v' in globals()", "False");
}

#[test]
fn documents_and_imports() {
    let mut vm = start();
    eval(
        &mut vm,
        "import io, zipfile, json, csv, decimal, xml.etree.ElementTree, openpyxl, xlsxwriter, pypdf\nprint(openpyxl.__version__)",
        "3.1.5",
    );
    eval(
        &mut vm,
        "b=io.BytesIO()\nw=xlsxwriter.Workbook(b,{'in_memory':True})\ns=w.add_worksheet()\ns.write(0,0,42)\nw.close()\nopenpyxl.load_workbook(b,read_only=True).active['A1'].value",
        "42",
    );
}

#[test]
fn pause_for_host_and_cancel_a_busy_cell() {
    let mut vm = start();
    assert_eq!(
        vm.run("print(maple.read('f').decode())", || true),
        Ok(Step::Request(b"read\0f\0".to_vec()))
    );
    assert_eq!(
        vm.reply(b"+ok", || true),
        Ok(Step::Done {
            text: "ok\n".into(),
            error: false
        })
    );
    let count = std::cell::Cell::new(0);
    assert_eq!(
        vm.run("while True: pass", || {
            count.set(count.get() + 1);
            count.get() < 5
        }),
        Err(Failure::Cancelled)
    );
}

#[test]
fn private_stdio_and_no_ambient_files() {
    let mut vm = start();
    eval(&mut vm, "import os\n'HOME' in os.environ", "False");
    for cell in [
        "open('/workspace/file','wb')",
        "open('/etc/hosts')",
        "open('/lib/python314.zip','wb')",
    ] {
        assert!(matches!(
            vm.run(cell, || true),
            Ok(Step::Done { error: true, .. })
        ));
    }
}
