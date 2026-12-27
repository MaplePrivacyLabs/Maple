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
fn excel_saves_work_in_memory_without_granting_a_temp_directory() {
    let mut vm = start();
    eval(
        &mut vm,
        r#"import io, openpyxl
for streaming in (False, True):
    book = openpyxl.Workbook(write_only=streaming)
    if not streaming:
        book.remove(book.active)
    for i in (1, 2):
        page = book.create_sheet(f"Sheet {i}")
        page.append(["review", i])
    buf = io.BytesIO()
    book.save(buf)
    buf.seek(0)
    copy = openpyxl.load_workbook(buf, read_only=True)
    print([next(page.values) for page in copy])
    copy.close()"#,
        "[('review', 1), ('review', 2)]\n[('review', 1), ('review', 2)]",
    );
    eval(
        &mut vm,
        r#"import tempfile
try:
    tempfile.gettempdir()
except FileNotFoundError:
    print('no tempdir')"#,
        "no tempdir",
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

#[test]
fn document_helpers_round_trip_content_without_evaluating_cells() {
    let mut vm = start();
    let request = vm
        .run(
            r#"maple.workbook('totals.xlsx',{'Data':[['Key','Value'],['a',42],['b','=A1']]})"#,
            || true,
        )
        .unwrap();
    let Step::Request(request) = request else {
        panic!("expected a workbook")
    };
    let book = request.strip_prefix(b"save\0totals.xlsx\0").unwrap();
    assert!(book.starts_with(b"PK"));
    assert!(matches!(
        vm.reply(b"+", || true),
        Ok(Step::Done { error: false, .. })
    ));
    assert!(matches!(
        vm.run("print(maple.table('totals.xlsx'))", || true),
        Ok(Step::Request(_))
    ));
    assert_eq!(
        vm.reply(&[b"+".as_slice(), book].concat(), || true),
        Ok(Step::Done {
            text: "[['Key', 'Value'], ['a', 42], ['b', '=A1']]\n".into(),
            error: false,
        })
    );
    let Step::Request(request) = vm
        .run(
            "maple.report('memo.docx', 'A & B', ['Cost < 3', '서울'])",
            || true,
        )
        .unwrap()
    else {
        panic!("expected a Word document")
    };
    let word = request.strip_prefix(b"save\0memo.docx\0").unwrap();
    assert!(matches!(
        vm.reply(b"+", || true),
        Ok(Step::Done { error: false, .. })
    ));
    assert!(matches!(
        vm.run("print(maple.text('memo.docx'))", || true),
        Ok(Step::Request(_))
    ));
    assert_eq!(
        vm.reply(&[b"+".as_slice(), word].concat(), || true),
        Ok(Step::Done {
            text: "A & B\nCost < 3\n서울\n".into(),
            error: false
        })
    );
}

#[test]
fn native_pdf_pages_preserve_page_numbers_and_report_unreadable_scans() {
    let mut vm = start();
    for pages in [br#"+["","Next"]"#.as_slice(), br#"+["",""]"#] {
        assert_eq!(
            vm.run("print(maple.text('a.pdf'))", || true),
            Ok(Step::Request(b"pages\0a.pdf\0".to_vec()))
        );
        let Step::Done { text, error } = vm.reply(pages, || true).unwrap() else {
            panic!()
        };
        if pages.len() > 10 {
            assert!(!error);
            assert!(text.contains("[Page 2]\nNext"));
        } else {
            assert!(error && text.contains("OCR"));
        }
    }
}

#[test]
fn host_budget_and_private_stdio_are_bound_to_each_cell() {
    let mut vm = start();
    let mut step = vm.run("for i in range(65): maple.files()", || true);
    for _ in 0..64 {
        assert_eq!(step, Ok(Step::Request(b"files\0\0".to_vec())));
        step = vm.reply(b"+[]", || true);
    }
    assert_eq!(step, Err(Failure::Limit));
    let mut fresh = start();
    assert!(matches!(
        fresh.run("print('x'*50000)", || true),
        Ok(Step::Done { error: true, .. })
    ));
    eval(&mut fresh, "6*7", "42");
}

#[test]
fn a_fresh_interpreter_recovers_only_bounded_data_by_value() {
    let mut vm = start();
    eval(
        &mut vm,
        r#"import io
rows = [{"name": "tête", "value": (-4.25, True, None)}]
empty = []
buf = io.BytesIO(b"saved")
buf.seek(2)
raw = b"\x00\xff"
data = bytearray(b"b")
class Custom(list):
    def __reduce__(self):
        maple.save("never.txt", "never")
discard = [Custom()]
cyclic = {}
cyclic["me"] = cyclic
bad = float("nan")
f = lambda: None
big = b"x" * 2200000
overflow = 1 << 1024
print("ok")"#,
        "ok",
    );
    let checkpoint = vm.checkpoint(|| true).unwrap();
    assert!(!checkpoint.is_empty());
    eval(&mut vm, "print(f(), buf.tell())", "None 2");
    drop(vm);
    let mut new = start();
    new.restore(&checkpoint, || true).unwrap();
    eval(
        &mut new,
        r#"assert not {"io", "Custom", "discard", "cyclic", "bad", "f", "big", "overflow"}.intersection(globals())
assert rows == [{"name": "tête", "value": (-4.25, True, None)}]
assert empty == [] and raw == b"\x00\xff" and type(data) is bytearray
print(buf.read(), data.decode())"#,
        "b'ved' b",
    );
}

#[test]
fn recovery_cannot_dispatch_tools_or_load_source() {
    let mut vm = start();
    assert!(vm.checkpoint(|| true).unwrap().is_empty());
    for bad in [
        "maple.save('never.txt', 'oops')",
        r#"[["ok",1],["__builtins__",false]]"#,
        r#"[["maple", "no"]]"#,
        r#"[["bad",["exec","print(1)"]]]"#,
        r#"[["bad",["buffer",[-2,0]]]]"#,
        r#"[["bad",["bytes",1]]]"#,
        r#"[["bad",["tuple",[["bytearray",-1]]]]]"#,
        r#"[["a",42],["a",43]]"#,
    ] {
        let mut fresh = start();
        assert_eq!(
            fresh.restore(format!("{bad}\n").as_bytes(), || true),
            Err(Failure::Interrupted)
        );
    }
    assert_eq!(
        vm.restore(&vec![0; maple_work_python::CHECKPOINT_LIMIT + 1], || true),
        Err(Failure::Limit)
    );
    let mut vm = start();
    assert!(matches!(
        vm.run("maple.files()", || true),
        Ok(Step::Request(_))
    ));
    assert_eq!(vm.checkpoint(|| true), Err(Failure::Interrupted));
}

#[test]
fn snapshots_prefer_finished_buffers_and_skip_whole_oversized_bindings() {
    let mut vm = start();
    eval(
        &mut vm,
        r#"import io
report = io.BytesIO(b"PK" + b"\x00\n" * 750000)
nested = (bytearray(b"x\n"), {"value": b"\n\xff", "empty": io.BytesIO()})
partial = [b"not kept", object()]
too_many = list(range(30000))
too_large = b"x" * 1500000
lookup = iter([11, 42])
print(next(lookup))"#,
        "11",
    );
    let data = vm.checkpoint(|| true).unwrap();
    assert!((1_500_000..1_501_000).contains(&data.len()));
    eval(&mut vm, "print(next(lookup), len(too_many))", "42 30000");
    let mut restored = start();
    restored.restore(&data, || true).unwrap();
    eval(
        &mut restored,
        r#"assert not {"lookup", "partial", "too_many", "too_large"} & globals().keys()
assert nested[0] == b"x\n" and nested[1]["empty"].getvalue() == b""
assert nested[1]["value"] == b"\n\xff"
print(report.read(4), len(report.getvalue()))"#,
        r"b'PK\x00\n' 1500002",
    );
    assert_eq!(restored.checkpoint(|| false), Err(Failure::Cancelled));
}
