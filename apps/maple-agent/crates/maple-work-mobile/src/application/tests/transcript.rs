//! Opt-in profiling fixture. Only synthetic content crosses the binding.
//! Keep setup time out of publication measurements and never retain old pages.
use super::*;
use crate::tasks::{TimelineItem, TimelineRow};
use std::time::{Duration, Instant};

// Across 110 pages there are 10,000 messages and 1,000 tool events. The
// newest 100 rows also serve as the stable prefix for a streaming reply.
const WIDTH: usize = 100;
const PAGES: usize = 110;
const TICKS: usize = 384;

fn entry(n: usize) -> TimelineRow {
    let mut message = json!({
        "id":format!("message-{n}"),"itemType":"message","merge":"replace","createdMs":n,
        "text":format!("Field record {n} · [notes](notes/{n}.md)\n\nDelta Δ, 你好, 👩🏽‍💻 and café."),
        "role":"assistant"
    });
    if n.is_multiple_of(11) {
        message["itemType"] = json!("tool");
        message["title"] = json!("Run helper");
        message["status"] = json!("completed");
        message["input"] = json!({"action":"review","files":["src/lib.rs"]});
        message["output"] = json!({
            "content":[{"type":"image","dataOmitted":true,"mimeType":"image/png"}],
            "structuredContent":{"mapleExternalAgent":{"provider":"maple","status":"completed",
                "text":"Reviewed","turns":3,"toolCounts":{"read":4},"fileChanges":[{"kind":"edit","path":"src/lib.rs"}]}}
        });
    } else if n % WIDTH == 13 {
        message["text"] = json!(format!(
            "```rust\n{}```\n```diff\n{}```\n",
            "let record = entries[0].clone();\n".repeat(240),
            "-old value\n+new value\n".repeat(240)
        ));
    } else if n % WIDTH == 24 {
        message["text"] = json!("![Sample](sample.png)");
        message["input"] = json!({"markdownImages":[{"source":"sample.png","name":"sample.png",
            "mimeType":"image/png","size":12345,"id":format!("{n:032x}")}]});
    } else if n.is_multiple_of(3) {
        message["role"] = json!("user");
        message["text"] = json!(format!("Review example {n} and identify one change."));
    }
    TimelineRow {
        rows_epoch: 1,
        row_seq: n as i64,
        update_seq: n as i64,
        item: serde_json::from_value(message).unwrap(),
        summary: None,
        summary_truncated: None,
    }
}

fn page(index: usize) -> tasks::HistoryPage {
    tasks::HistoryPage {
        rows: (index * WIDTH + 1..=index * WIDTH + WIDTH)
            .map(entry)
            .collect(),
        next: (index > 0).then(|| index.to_string()),
        rows_epoch: 1,
    }
}

fn chunk(tick: usize) -> String {
    let base = tick * 12;
    let text = (base..base + 12)
        .map(|line| format!("Line {line:04} – review range and message content.\n"))
        .collect::<String>();
    match tick % 64 {
        0 => format!("## Section {tick}\n\n[Plan](notes.md)\n\n{text}"),
        20 => format!("```diff\n+{text}"),
        30 => format!("-{text}```\n"),
        40 => format!("```rust\n{text}"),
        55 => format!("{text}```\n"),
        _ => text,
    }
}

#[derive(Default)]
struct Cost {
    durations: Vec<Duration>,
    bytes: usize,
    largest: usize,
}

impl Cost {
    fn record(&mut self, start: Instant, size: usize) {
        self.durations.push(start.elapsed());
        self.bytes += size;
        self.largest = self.largest.max(size);
    }
    fn print(&mut self, pass: &str) {
        self.durations.sort_unstable();
        let n = self.durations.len();
        let total: Duration = self.durations.iter().sum();
        eprintln!(
            "workload={pass} frames={n} bytes={} max_bytes={} total_us={} p50_us={} p95_us={} max_us={}",
            self.bytes,
            self.largest,
            total.as_micros(),
            self.durations[n / 2].as_micros(),
            self.durations[n * 95 / 100].as_micros(),
            self.durations[n - 1].as_micros()
        );
    }
}

// Replay packets are a one-byte stage, a big-endian u32 payload length
// and a generated UniFFI WorkFrame, not a persistent format. Match Stage
// in TranscriptBenchmark.swift. The simulator also times a local scroll.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Replay {
    Pages = 1,
    First,
    Stream,
    Metadata,
    Busy,
    Compact,
}

struct Fixture {
    out: Publisher,
    rx: Receiver,
    after: u64,
    capture: Option<std::io::BufWriter<std::fs::File>>,
}

impl Fixture {
    fn new() -> Self {
        let (out, rx) = watch::channel(None);
        let capture = std::env::var_os("WORK_TRANSCRIPT_CAPTURE")
            .map(|path| std::io::BufWriter::new(std::fs::File::create_new(path).unwrap()));
        Self {
            out,
            rx,
            after: 0,
            capture,
        }
    }
    async fn measure(&mut self, model: &Model, stage: Replay, cost: &mut Cost) {
        use std::io::Write;
        self.rx.borrow_and_update();
        let start = Instant::now();
        Publication::publish(
            &self.out,
            (stage != Replay::Stream).then(|| model.state(false)),
            model.rows(),
        );
        assert!(self.rx.has_changed().unwrap());
        let frame = frames::next(self.rx.clone(), self.after).await.unwrap();
        self.after = frame.sequence;
        let mut buf = Vec::new();
        <WorkFrame as uniffi::Lower<crate::UniFfiTag>>::write(frame, &mut buf);
        cost.record(start, buf.len());
        if let Some(out) = &mut self.capture {
            out.write_all(&[stage as u8]).unwrap();
            out.write_all(&u32::try_from(buf.len()).unwrap().to_be_bytes())
                .unwrap();
            out.write_all(&buf).unwrap();
        }
    }
}

#[tokio::test]
#[ignore = "opt-in transcript benchmark, run in the release profile"]
async fn profile_native_transcript() {
    let mut fixture = Fixture::new();
    let mut state = chat();
    let id = state.task().unwrap().to_owned();
    let Page::Chat(detail) = &mut state.page else {
        unreachable!()
    };
    let detail = Arc::make_mut(detail);
    detail.session.title = "Work log".into();
    detail.session.model = Some("Fixture".into());
    detail.before = Some(PAGES.to_string());
    let mut live = detail.timeline.pop().unwrap();
    live.text = Some("Streaming report\n\n".into());
    let prefix = page(PAGES).rows.into_iter().take(WIDTH - 1);
    detail.timeline = prefix.map(|row| row.into_item(&id)).collect();
    detail.timeline.push(live);
    let mut model = model(state);
    let mut history = Cost::default();
    let mut address = crate::remote::HistoryRequest::first(model.snapshot.as_ref().unwrap());
    let mut tools = 0;
    for index in (0..PAGES).rev() {
        let older = address.take().unwrap().finish(page(index)).unwrap();
        assert_eq!(older.items.len(), WIDTH);
        assert_eq!(older.has_newer(), index < PAGES - 1);
        tools += older.items.iter().filter(|v| v.item_type == "tool").count();
        address = older.older();
        model.history = Some(Box::new(older));
        fixture.measure(&model, Replay::Pages, &mut history).await;
    }
    assert!(address.is_none());
    assert_eq!((PAGES * WIDTH - tools, tools), (10_000, 1_000));
    history.print("history");
    model.history = None;
    let snapshot = model.snapshot.as_mut().unwrap();
    snapshot
        .navigation
        .runtime_status
        .active_runs
        .insert(id.clone(), "one".into());
    snapshot.children = Some(vec![tasks::Subagent {
        id: "helper".into(),
        task: "Read the diff".into(),
        background: true,
        activity: Some("read".into()),
        elapsed_ms: 1,
        external: None,
    }]);
    fixture
        .measure(&model, Replay::First, &mut Cost::default())
        .await;
    let mut stream = Cost::default();
    for tick in 0..TICKS {
        let change = token(&id, &chunk(tick), tick as u64 + 3);
        let snapshot = model.snapshot.as_mut().unwrap();
        assert_eq!(snapshot.fold([change]), Paint::Timeline);
        fixture.measure(&model, Replay::Stream, &mut stream).await;
    }
    stream.print("stream");
    let mut controls = Cost::default();
    for tick in 0..100 {
        model.ticket += 1;
        model.snapshot.as_mut().unwrap().children.as_mut().unwrap()[0].elapsed_ms = tick;
        fixture
            .measure(&model, Replay::Metadata, &mut controls)
            .await;
    }
    controls.print("controls");
    let mut compact = Cost::default();
    let snapshot = model.snapshot.as_mut().unwrap();
    snapshot.children = Some(vec![]);
    snapshot.navigation.runtime_status.active_runs.clear();
    snapshot.navigation.runtime_status.compacting_sessions = vec![tasks::CompactingActivity {
        session_id: id.clone(),
        run_id: None,
    }];
    fixture.measure(&model, Replay::Busy, &mut compact).await;
    let mut next = chat();
    let Page::Chat(detail) = &mut next.page else {
        unreachable!()
    };
    let detail = Arc::make_mut(detail);
    detail.rows_epoch += 1;
    detail.timeline = vec![
        serde_json::from_value::<TimelineItem>(json!({
            "id":"compact","itemType":"system","title":"Context compacted","createdMs":1,
            "text":"Earlier messages were summarized.","merge":"replace",
            "persisted":{"taskId":id,"rowsEpoch":detail.rows_epoch,"rowSeq":1,"updateSeq":1}
        }))
        .unwrap(),
    ];
    model.install(next, true);
    fixture.measure(&model, Replay::Compact, &mut compact).await;
    compact.print("compact");
    if let Some(mut capture) = fixture.capture {
        std::io::Write::flush(&mut capture).unwrap();
    }
    assert_eq!(model.rows().len(), 1);
}

#[test]
fn pieces_end_on_graphemes_and_preserve_the_whole_message() {
    use unicode_segmentation::UnicodeSegmentation;
    let samples = [
        "x\r\n".repeat(400),
        "This is how we review a change. ".repeat(500),
        "四🌿👨‍👩‍👧‍👦🏳️‍🌈ée\u{301}".repeat(800),
        "x".repeat(2047) + "\r\nline 2",
        "a".to_owned() + &"\u{301}".repeat(2200) + "tail",
    ];
    for source in &samples {
        let mut rest = source.as_str();
        let mut restored = String::new();
        while !rest.is_empty() {
            let piece = super::super::text::first(rest);
            assert!(!piece.is_empty());
            assert!(piece.lines().count() <= 32);
            assert!(piece.len() <= 2048 || piece.graphemes(true).count() == 1);
            assert_eq!(
                piece.graphemes(true).next_back(),
                rest.graphemes(true).nth(piece.graphemes(true).count() - 1)
            );
            restored.push_str(piece);
            rest = &rest[piece.len()..];
        }
        assert_eq!(&restored, source);
    }
}

#[tokio::test]
async fn long_stream_updates_only_the_last_pieces_and_keeps_one_owner_for_links() {
    let (out, frames) = watch::channel(None);
    let mut model = model(chat());
    let task = model.reopen.clone().unwrap();
    let source = format!(
        "{}[plan](notes.md)\n{}",
        "Report line\n".repeat(501),
        "x\n".repeat(33)
    );
    let snapshot = model.snapshot.as_mut().unwrap();
    assert_eq!(snapshot.fold([token(&task, &source, 3)]), Paint::Timeline);
    let mut expected = format!("First{source}");
    Publication::publish(&out, Some(model.state(false)), model.rows());
    let mut view = frames::next(frames.clone(), 0)
        .await
        .unwrap()
        .rows
        .unwrap()
        .insert;
    assert!(view.len() > 10);
    let key = view[0].id.clone();
    for revision in 4..=10 {
        let change = "🚲 Review again\n".repeat(20);
        expected.push_str(&change);
        assert_eq!(
            model
                .snapshot
                .as_mut()
                .unwrap()
                .fold([token(&task, &change, revision)]),
            Paint::Timeline
        );
        Publication::publish(&out, None, model.rows());
        let frame = frames::next(frames.clone(), revision - 3).await.unwrap();
        assert!(frame.state.is_none());
        let patch = frame.rows.unwrap();
        assert!(!patch.reset);
        assert_eq!(patch.start as usize, view.len() - 1);
        assert_eq!(patch.remove, 1);
        assert!(patch.insert.len() <= 2);
        view.splice(patch.start as usize.., patch.insert);
        let mut text = String::new();
        for (i, piece) in view.iter().enumerate() {
            assert_eq!(piece.id, key);
            assert_eq!(piece.offset, text.len() as u64);
            assert_eq!(piece.more, i + 1 < view.len());
            assert_eq!(piece.files.len(), usize::from(!piece.more));
            text.push_str(&piece.text);
        }
        assert_eq!(text, expected);
        assert_eq!(view.last().unwrap().files[0].key, "notes.md");
    }
    let all = frames::next(frames, 1).await.unwrap().rows.unwrap();
    assert!(all.reset && all.insert == view);
}

#[tokio::test]
async fn long_inputs_and_tools_have_one_heading_and_retire_together_on_compaction() {
    let (out, frames) = watch::channel(None);
    let mut snapshot = chat();
    let Page::Chat(detail) = &mut snapshot.page else {
        unreachable!()
    };
    let detail = Arc::make_mut(detail);
    let mut input = entry(3).into_item(&detail.session.id);
    let mut tool = entry(11).into_item(&detail.session.id);
    let mut thought = detail.timeline[0].clone();
    thought.item_type = "thinking".into();
    let value = "file.rs: fn example() {}\n".repeat(128);
    thought.text = Some(value.clone());
    input.text = Some(value.clone());
    tool.text = Some(value.clone());
    tool.truncated = Some(value.len() * 2);
    detail.timeline = vec![input, thought, tool];
    let mut model = model(snapshot);
    Publication::publish(&out, Some(model.state(false)), model.rows());
    let first = frames::next(frames.clone(), 0).await.unwrap();
    let rows = first.rows.unwrap().insert;
    let epoch = first.state.unwrap().chat.unwrap().rows_epoch;
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[4].kind, RowKind::Thinking);
    assert!(rows[4].text.is_empty());
    {
        let block = &rows[..4];
        assert!(
            block
                .iter()
                .all(|r| r.id == block[0].id && r.kind == RowKind::User)
        );
        assert_eq!(block.iter().filter(|r| r.title.is_some()).count(), 1);
        assert_eq!(
            block.iter().map(|r| r.text.as_str()).collect::<String>(),
            value
        );
    }
    assert!(rows[5].shortened && !rows[5].more && rows[5].status.is_some());
    assert_eq!(rows[5].kind, RowKind::Tool);
    assert_eq!(rows[5].text, super::super::text::first(&value));
    assert_eq!(ToolReport::from(&model.rows()[2]).result, Some(value));
    let mut compacted = chat();
    let Page::Chat(detail) = &mut compacted.page else {
        unreachable!()
    };
    Arc::make_mut(detail).rows_epoch = epoch + 1;
    model.install(compacted, true);
    Publication::publish(&out, Some(model.state(false)), model.rows());
    let next = frames::next(frames, 1).await.unwrap();
    assert_eq!(next.state.unwrap().chat.unwrap().rows_epoch, epoch + 1);
    let patch = next.rows.unwrap();
    assert_eq!((patch.start, patch.remove, patch.insert.len()), (0, 6, 1));
}

#[tokio::test]
async fn rich_text_carries_structure_across_pieces_without_rewriting_source() {
    let source = format!(
        "# Deployment\n\n1. **Fast** and *safe*\n2. `literal`\n\n> [Docs](https://example.org)\n\n| A | B |\n|---|---|\n|alpha|beta|\n\n```swift\n{}```\n\n[No](javascript:alert) [Project](notes.md)\n",
        "let name = \"👨🏽‍💻\"\n".repeat(120)
    );
    let mut item = entry(2).into_item("task");
    item.text = Some(source.clone());
    let (out, rx) = watch::channel(None);
    Publication::publish(&out, Some(model(chat()).state(false)), &[item]);
    let rows = frames::next(rx, 0).await.unwrap().rows.unwrap().insert;
    assert_eq!(
        rows.iter().map(|r| r.text.as_str()).collect::<String>(),
        source
    );
    let blocks: Vec<_> = rows
        .iter()
        .flat_map(|r| r.blocks.as_ref().unwrap())
        .collect();
    let spans: Vec<_> = blocks.iter().flat_map(|b| b.spans.iter()).collect();
    assert_eq!(blocks[0].style, BlockStyle::Heading { level: 1 });
    assert!(blocks.iter().any(|b| b.marker.as_deref() == Some("2.")));
    assert!(blocks.iter().any(|b| b.quote));
    assert!(spans.iter().any(|s| s.mono && s.text == "literal"));
    assert!(spans.iter().any(|s| s.bold && s.text == "Fast"));
    assert!(spans.iter().any(|s| s.italic && s.text == "safe"));
    assert!(spans.iter().any(|s| s.column == 1 && s.text == "beta"));
    assert_eq!(
        spans
            .iter()
            .filter_map(|s| s.link.as_deref())
            .collect::<Vec<_>>(),
        vec!["https://example.org"]
    );
    assert_eq!(rows.last().unwrap().files[0].key, "notes.md");
    let code: Vec<_> = blocks
        .iter()
        .filter(|b| matches!(b.style, BlockStyle::Code { .. }))
        .collect();
    assert!(code.len() >= 4);
    assert!(code.iter().all(|b| b.style == code[0].style));
    assert_eq!(
        code.iter()
            .flat_map(|b| &b.spans)
            .map(|s| s.text.as_str())
            .collect::<String>(),
        "let name = \"👨🏽‍💻\"\n".repeat(120)
    );
}

#[tokio::test]
async fn only_an_explicit_skip_on_the_current_ordinary_card_can_clear_it() {
    let mut s = chat();
    let t = s.task().unwrap().to_owned();
    s.navigation.pending_questions.push(
        serde_json::from_value(json!({"Question":{
            "session_id":t,"request_id":"current","questions":[{"id":"topic","header":"Pick",
            "question":"Which?","multiSelect":false,"options":[]}]
        }}))
        .unwrap(),
    );
    let mut m = model(s);
    assert!(
        m.accept(Intent::SkipQuestion {
            request: "stale".into()
        })
        .is_none()
    );
    assert!(m.accept(Intent::DismissPanel).is_none());
    assert!(
        matches!(m.accept(Intent::SkipQuestion{request:"current".into()}),Some(Request::Remote(Action::On(_, Operation::Skip{task,..}))) if task==t)
    );
}

#[tokio::test]
async fn fence_header_follows_its_body_into_the_next_layout_piece() {
    let mut item = entry(2).into_item("task");
    let prefix = format!("{}```rust\n", "a\n".repeat(31));
    item.text = Some(format!("{prefix}fn main() {{}}\n```"));
    let (out, rx) = watch::channel(None);
    Publication::publish(&out, Some(model(chat()).state(false)), &[item]);
    let rows = frames::next(rx, 0).await.unwrap().rows.unwrap().insert;
    assert_eq!(
        rows[1].blocks.as_ref().unwrap()[0].style,
        BlockStyle::Code {
            language: "rust".into(),
            start: rows[1].offset
        }
    );
}

#[test]
fn action_reads_only_text_from_mixed_content() {
    let mut item = entry(11).into_item("task");
    item.text = None;
    item.output = Some(
        json!({"content":[{"type":"text","text":"done"},{"type":"image","dataOmitted":true},{"type":"text","text":"ok"}]}),
    );
    let report = ToolReport::from(&item);
    assert_eq!(report.omitted_images, 1);
    assert_eq!(report.result.as_deref(), Some("done\nok"));
}
