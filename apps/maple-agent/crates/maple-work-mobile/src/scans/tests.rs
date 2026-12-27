use super::*;
use crate::documents::{Documents, PhoneSource};
use serde_json::Value;

fn pdf() -> Arc<Document> {
    let mut docs = Documents::default();
    let id = docs
        .add(
            PhoneSource {
                name: "Statement.pdf".into(),
                data: b"%PDF-copy".to_vec(),
                pages: vec![],
            },
            false,
            1,
        )
        .unwrap()
        .id
        .clone();
    docs.by_id(&id).unwrap()
}

fn scan(page: u32) -> ScannedPage {
    ScannedPage {
        page,
        page_count: 7,
        native: None,
        complete: true,
        transcript: format!("page {page}"),
        tables: vec![],
        lines: vec![],
    }
}

fn line(x: f32, y: f32, text: &str) -> ScanLine {
    ScanLine {
        x,
        y,
        height: 10.0,
        text: text.into(),
    }
}

#[test]
fn reading_order_keeps_repeated_signed_amounts_and_separate_columns() {
    let page = Page::from(ScannedPage {
        lines: vec![
            line(100., 21., "-55.18"),
            line(0., 20., "Dec 3"),
            line(0., 10., "Dec 2"),
            line(60., 18., "Hotel"),
            line(0., 30., "Footer"),
            line(100., 11., "-55.18"),
            line(60., 10., "Hotel"),
            line(0., 0., "Title"),
            line(f32::NAN, 20., "invalid"),
        ],
        ..scan(1)
    });
    assert_eq!(page.table_source, "geometry");
    assert_eq!(page.tables.len(), 1);
    assert_eq!(page.tables[0][0], ["Dec 2", "Hotel", "-55.18"]);
    assert_eq!(page.tables[0][1], ["Dec 3", "Hotel", "-55.18"]);
    assert_eq!(
        page.ocr,
        "Title\nDec 2\tHotel\t-55.18\nDec 3\tHotel\t-55.18\nFooter"
    );
}

struct Reader<F>(F);

impl<F> PhonePageReader for Reader<F>
where
    F: Fn(u32, u32) -> Vec<ScannedPage> + Send + Sync,
{
    fn read_pdf(&self, data: Vec<u8>, first: u32, limit: u32, reply: Arc<ScanReply>) {
        assert_eq!(data, b"%PDF-copy");
        assert!(!reply.cancelled());
        reply.finish((self.0)(first, limit));
        assert!(reply.cancelled());
        reply.finish(vec![]);
    }
}

#[tokio::test]
async fn selective_reads_fill_gaps_and_cache_only_complete_pages_by_copy() {
    let cache = PageCache::default();
    let file = pdf();
    let calls = Mutex::new(Vec::new());
    let reader = Reader(|first: u32, limit: u32| {
        calls.lock().unwrap().push((first, limit));
        (first..(first + limit).min(8))
            .map(|page| ScannedPage {
                complete: page != 6,
                ..scan(page)
            })
            .collect()
    });
    let selected = cache.read(&file, Some(3), &reader, || true).await.unwrap();
    let pages = serde_json::from_slice::<Vec<Value>>(&selected[1..]).unwrap();
    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0]["page"], 3);
    for _ in 0..2 {
        let all = cache.read(&file, None, &reader, || true).await.unwrap();
        let pages = serde_json::from_slice::<Vec<Value>>(&all[1..]).unwrap();
        assert_eq!(pages.len(), 7);
        assert_eq!(pages[5]["complete"], false);
        assert_eq!(pages[6]["ocr"], "page 7");
    }
    cache.read(&pdf(), Some(3), &reader, || true).await.unwrap();
    assert_eq!(
        *calls.lock().unwrap(),
        [(3, 1), (1, 2), (4, 4), (6, 1), (3, 1)]
    );
}

#[tokio::test]
async fn a_broken_batch_never_returns_a_partial_document_or_poisons_the_cache() {
    let cache = PageCache::default();
    let mut file = pdf();
    let broken = Reader(|_, _| {
        vec![
            scan(1),
            ScannedPage {
                page_count: 6,
                ..scan(2)
            },
        ]
    });
    assert_eq!(
        cache.read(&file, None, &broken, || true).await,
        Err(UNAVAILABLE)
    );
    assert!(cache.get(&file.info.id, 1).is_none());
    let lost = Reader(|first, _| if first == 1 { vec![scan(1)] } else { vec![] });
    assert_eq!(cache.read(&file, None, &lost, || true).await.unwrap(), b"+");
    Arc::make_mut(&mut file)
        .pages
        .extend_from_slice(br#"["legacy"]"#);
    assert_eq!(
        cache.read(&file, None, &lost, || true).await.unwrap(),
        br#"+["legacy"]"#
    );
}

#[tokio::test]
async fn cancelled_or_oversized_reads_are_refused() {
    let cache = PageCache::default();
    let file = pdf();
    let never = Reader(|_, _| panic!("unexpected call"));
    for p in [0, 101] {
        assert_eq!(
            cache.read(&file, Some(p), &never, || true).await,
            Err(BAD_PAGE)
        );
    }
    assert_eq!(
        cache.read(&file, None, &never, || false).await,
        Err(STOPPED)
    );
    let large = Reader(|_, _| {
        vec![ScannedPage {
            transcript: "x".repeat(MAX_PAGE),
            ..scan(1)
        }]
    });
    assert!(cache.read(&file, None, &large, || true).await.is_err());
    assert!(cache.0.lock().unwrap().is_empty());
    let (tx, rx) = tokio::sync::oneshot::channel();
    let reply = ScanReply(Mutex::new(Some(tx)));
    drop(rx);
    assert!(reply.cancelled());
    reply.finish(vec![scan(1)]);
}
