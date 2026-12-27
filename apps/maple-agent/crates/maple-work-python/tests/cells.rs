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
fn path_errors_explain_how_to_save_without_a_filesystem() {
    let mut vm = start();
    for code in [
        "open('report.csv', 'w')",
        "import openpyxl; openpyxl.Workbook().save('report.xlsx')",
        "import xlsxwriter; xlsxwriter.Workbook('report.xlsx', {'in_memory': True}).close()",
    ] {
        let Ok(Step::Done { text, error: true }) = vm.run(code, || true) else {
            panic!("writing to a path must fail");
        };
        assert!(
            text.contains("maple.workbook(") && text.contains("maple.save("),
            "{text}"
        );
    }
    let Ok(Step::Done { text, error: true }) =
        vm.run("raise PermissionError('unknown alias')", || true)
    else {
        panic!("expected an unrelated error");
    };
    assert_eq!(text, "PermissionError: unknown alias");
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
fn hybrid_pages_keep_exact_embedded_digits_or_select_the_more_complete_scan() {
    let mut vm = start();
    let pages = br#"+[
        {"page":1,"page_count":3,"native":"Total $105.99","ocr":"Total $1O5.99",
         "complete":true,"tables":[],"table_source":"document"},
        {"page":2,"page_count":3,"native":"Statement","ocr":"Statement\nHotel -55.18\nHotel -55.18",
         "complete":true,"tables":[[["Hotel","-55.18"],["Hotel","-55.18"]]],"table_source":"geometry"},
        {"page":3,"page_count":3,"native":"","ocr":"","complete":false,"tables":[],"table_source":"none"}
    ]"#;
    for (code, expected) in [
        (
            "print('|'.join(maple.pdf('a.pdf')))",
            "Total $105.99|Statement\nHotel -55.18\nHotel -55.18|",
        ),
        (
            "print(maple.text('a.pdf'))",
            "[Page 3]\n[No readable text on this page]",
        ),
        (
            "t=maple.pdf_tables('a.pdf'); print(t[0]['page'], t[0]['source'], t[0]['rows'])",
            "2 geometry [['Hotel', '-55.18'], ['Hotel', '-55.18']]",
        ),
    ] {
        assert_eq!(
            vm.run(code, || true),
            Ok(Step::Request(b"pages\0a.pdf\0".to_vec()))
        );
        let Step::Done { text, error } = vm.reply(pages, || true).unwrap() else {
            panic!()
        };
        assert!(!error && text.contains(expected), "{text}");
        if code.contains("maple.pdf") {
            assert!(text.contains("incomplete on pages [3]"));
        }
    }
}

#[test]
fn individual_page_selection_is_one_based_and_reports_missing_ocr() {
    let mut vm = start();
    for p in ["0", "101", "True", "1.5"] {
        assert!(matches!(
            vm.run(&format!("maple.pdf_page('a.pdf', {p})"), || true),
            Ok(Step::Done { error: true, .. })
        ));
    }
    let code = "p=maple.pdf_page('a.pdf', 2)\nprint(p['page'],p['page_count'],p['source'],p['status'],p['text'])";
    for (response, expected) in [
        (
            br#"+["one","two"]"#.as_slice(),
            "2 2 native incomplete two\n",
        ),
        (
            br#"+[{"page":2,"page_count":3,"native":"","ocr":"two","complete":true,
            "tables":[],"table_source":"document"}]"#,
            "2 3 ocr ok two\n",
        ),
    ] {
        assert_eq!(
            vm.run(code, || true),
            Ok(Step::Request(b"pages\0a.pdf\x002".to_vec()))
        );
        assert_eq!(
            vm.reply(response, || true),
            Ok(Step::Done {
                text: expected.into(),
                error: false
            })
        );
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
fn cold_recovery_preserves_python_identity_and_open_workbooks_without_replay() {
    let mut vm = start();
    eval(
        &mut vm,
        r#"import io, openpyxl, time
book = openpyxl.Workbook()
sheet = book.active
sheet.append(["amount", 10])
rows = [[10], [20]]
selection = rows[0]
def total():
    return sum(row[0] for row in rows)
def invoices():
    yield "a"
    yield "b"
remaining = invoices()
cyclic = {}
cyclic["me"] = cyclic
class Custom:
    def __reduce__(self):
        maple.save("never.txt", "never")
item = Custom()
buf = io.BytesIO(b"saved")
buf.seek(2)
when = time.monotonic()
f = open("/lib/python314.zip", "rb", buffering=0)
assert f.read(1) == b"P"
print(next(remaining))"#,
        "a",
    );
    let Step::Request(q) = vm.run("maple.save('once.txt', 'once')", || true).unwrap() else {
        panic!("missing host call")
    };
    assert!(q.starts_with(b"save\0once.txt\0"));
    assert!(matches!(
        vm.reply(b"+ok", || true),
        Ok(Step::Done { error: false, .. })
    ));
    let image = vm.checkpoint(|| true).unwrap();
    drop(vm);
    let mut new = Runtime::bundled()
        .unwrap()
        .restore(&image, || true)
        .unwrap();
    eval(
        &mut new,
        r#"assert sheet is book.active
assert isinstance(item, Custom) and cyclic["me"] is cyclic
assert time.monotonic() >= when and f.read(1) == b"K"
selection[0] += 5
sheet["B1"] = total()
final = io.BytesIO()
book.save(final)
assert openpyxl.load_workbook(final).active["B1"].value == 35
print(next(remaining), buf.read(), selection is rows[0], total())"#,
        "b b'ved' True 35",
    );
    assert_eq!(
        new.run("print(maple.read('current.txt').decode())", || true),
        Ok(Step::Request(b"read\0current.txt\0".to_vec()))
    );
    assert_eq!(
        new.reply(b"+fresh", || true),
        Ok(Step::Done {
            text: "fresh\n".into(),
            error: false
        })
    );
}

#[test]
fn only_complete_cells_can_be_cached_and_incompatible_images_are_rejected() {
    let mut vm = start();
    eval(&mut vm, "x=42\nx", "42");
    let runtime = Runtime::bundled().unwrap();
    let mut bytes = vm.checkpoint(|| true).unwrap();
    for bad in [
        b"maple.save('never.txt', 'oops')".as_slice(),
        b"[]",
        &bytes[..bytes.len() - 1],
        &bytes[..32],
    ] {
        assert!(matches!(
            runtime.restore(bad, || true),
            Err(Failure::Interrupted)
        ));
    }
    assert!(matches!(
        runtime.restore(&bytes, || false),
        Err(Failure::Cancelled)
    ));
    bytes[0] ^= 1;
    assert!(matches!(
        runtime.restore(&bytes, || true),
        Err(Failure::Interrupted)
    ));
    bytes[0] ^= 1;
    let size = maple_work_python::IMAGE_ID.len();
    bytes[size..size + 8].fill(0xff);
    assert!(matches!(
        runtime.restore(&bytes, || true),
        Err(Failure::Limit)
    ));
    assert_eq!(vm.checkpoint(|| false), Err(Failure::Cancelled));
    assert!(matches!(
        vm.run("maple.files()", || true),
        Ok(Step::Request(_))
    ));
    assert_eq!(vm.checkpoint(|| true), Err(Failure::Interrupted));
    assert_eq!(vm.reply(b"+[]", || false), Err(Failure::Cancelled));
    assert_eq!(vm.checkpoint(|| true), Err(Failure::Interrupted));
}

#[test]
fn grown_memory_restores_exactly_and_capture_is_cancellable() {
    let mut vm = start();
    let initial = vm.linear_bytes();
    eval(
        &mut vm,
        "big=bytearray(28*1024**2)\nbig[-1]=42\nbig[0]",
        "0",
    );
    let size = vm.linear_bytes();
    assert!(size > initial);
    let count = std::cell::Cell::new(0);
    assert_eq!(
        vm.checkpoint(|| {
            count.set(count.get() + 1);
            count.get() < 4
        }),
        Err(Failure::Cancelled)
    );
    let bytes = vm.checkpoint(|| true).unwrap();
    drop(vm);
    let mut new = Runtime::bundled()
        .unwrap()
        .restore(&bytes, || true)
        .unwrap();
    assert_eq!(new.linear_bytes(), size);
    eval(&mut new, "print(len(big), big[-1])", "29360128 42");
}
