use serde_json::{Map, Value};

const CREDIT_PER_APPEND: usize = 256;
const CREDIT_PER_CHARACTER: usize = 8;
const MAX_PENDING_SCALAR_LENGTH: usize = 64;
/// Matches `serde_json`'s default recursion limit so partial snapshots never construct a
/// recursively-dropped `serde_json::Value` deeper than strict parsing can accept.
const MAX_NESTING_DEPTH: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Slot {
    Root,
    Member(String),
    Element(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Key,
    Colon,
    Value,
    Comma,
}

#[derive(Debug)]
enum FrameKind {
    Object {
        map: Map<String, Value>,
        key: Option<String>,
    },
    Array {
        items: Vec<Value>,
    },
    Detached {
        is_array: bool,
    },
}

#[derive(Debug)]
struct Frame {
    kind: FrameKind,
    slot: Option<Slot>,
    phase: Phase,
    cost: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StringTarget {
    Key,
    Value,
}

#[derive(Debug)]
struct OpenString {
    target: StringTarget,
    slot: Option<Slot>,
    text: String,
    escape: String,
    pending_high_surrogate: Option<u16>,
}

/// Incremental, tolerant JSON parser for text arriving in chunks (such as streamed
/// tool-call arguments).
///
/// [`Self::append`] scans each piece once in time linear in the piece's length.
/// [`Self::snapshot`] returns the value parsed so far, using copy-credit throttling so
/// cumulative snapshot work over a stream stays linear in total input size even for large
/// open containers or strings.
#[derive(Debug, Default)]
pub struct StreamingJsonParser {
    root: Option<Value>,
    done: bool,
    stack: Vec<Frame>,
    open_string: Option<OpenString>,
    scalar: String,
    scalar_slot: Option<Slot>,
    committed_cost: usize,
    credit: usize,
    dirty: bool,
    snapshot: Option<Value>,
    revision: u64,
}

impl StreamingJsonParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed the next piece of JSON text. Runs in time linear in `text.len()`.
    pub fn append(&mut self, text: &str) {
        self.credit = self
            .credit
            .saturating_add(CREDIT_PER_APPEND)
            .saturating_add(CREDIT_PER_CHARACTER.saturating_mul(text.len()));
        let bytes = text.as_bytes();
        let mut index = 0;
        while index < bytes.len() && !self.done {
            if self.open_string.is_some() {
                index = self.read_string(text, index);
            } else if !self.scalar.is_empty() {
                index = self.read_scalar(text, index);
            } else {
                let ch = text[index..].chars().next().expect("index < len");
                index += ch.len_utf8();
                self.structural(ch);
            }
        }
    }

    /// Return the value of the text read so far, or `None` before any value has started.
    ///
    /// Returns the previous snapshot when nothing changed or when a fresh copy would
    /// exceed the earned copy credit.
    pub fn snapshot(&mut self) -> Option<&Value> {
        if !self.dirty {
            return self.snapshot.as_ref();
        }
        let pending = self.pending_scalar();
        let slot_cost = |slot: &Slot| match slot {
            Slot::Member(key) => 1 + key.len(),
            Slot::Root | Slot::Element(_) => 0,
        };
        let open_str_cost = self
            .open_string
            .as_ref()
            .filter(|open| open.target == StringTarget::Value)
            .and_then(|open| {
                open.slot
                    .as_ref()
                    .map(|slot| slot_cost(slot) + 1 + open.text.len())
            })
            .unwrap_or(0);
        let pending_cost = pending.as_ref().map_or(0, |(slot, _)| slot_cost(slot) + 1);
        let cost = self.committed_cost + open_str_cost + pending_cost;
        if cost > self.credit {
            return self.snapshot.as_ref();
        }
        self.credit -= cost;
        self.dirty = false;
        self.snapshot = self.materialize(pending);
        self.revision += 1;
        self.snapshot.as_ref()
    }

    /// Force an up-to-date snapshot ignoring credit throttling (used when closing a call).
    pub(crate) fn snapshot_unthrottled(&mut self) -> Option<&Value> {
        if self.dirty {
            let pending = self.pending_scalar();
            self.dirty = false;
            self.snapshot = self.materialize(pending);
            self.revision += 1;
        }
        self.snapshot.as_ref()
    }

    /// Monotonic counter incremented whenever [`Self::snapshot`] produces a new value.
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    fn read_string(&mut self, text: &str, start: usize) -> usize {
        let mut open = self.open_string.take().expect("open string");
        let before_len = open.text.len();
        let mut run_start = start;
        let slice = &text[start..];
        for (rel, ch) in slice.char_indices() {
            let index = start + rel;
            if !open.escape.is_empty() {
                if continue_escape(&mut open, ch) {
                    run_start = index + ch.len_utf8();
                    continue;
                }
                run_start = index;
            }
            if ch == '"' {
                if index > run_start {
                    append_open_string(&mut open, &text[run_start..index]);
                }
                flush_pending_surrogate(&mut open);
                self.end_string(open);
                return index + 1;
            }
            if ch == '\\' {
                if index > run_start {
                    append_open_string(&mut open, &text[run_start..index]);
                }
                open.escape.push('\\');
                run_start = index + 1;
            }
        }
        if text.len() > run_start {
            append_open_string(&mut open, &text[run_start..]);
        }
        if open.target == StringTarget::Value
            && open.slot.is_some()
            && open.text.len() != before_len
        {
            self.dirty = true;
        }
        self.open_string = Some(open);
        text.len()
    }

    fn read_scalar(&mut self, text: &str, start: usize) -> usize {
        let bytes = text.as_bytes();
        let mut end = start;
        while end < bytes.len() && !is_delimiter_byte(bytes[end]) {
            end += 1;
        }
        if end > start {
            self.scalar.push_str(&text[start..end]);
            if self.scalar_slot.is_some() {
                self.dirty = true;
            }
        }
        if end < bytes.len() {
            self.end_scalar();
        }
        end
    }

    fn structural(&mut self, ch: char) {
        match ch {
            ' ' | '\t' | '\n' | '\r' => {}
            '"' => self.start_string(),
            '{' => self.open_container(false),
            '[' => self.open_container(true),
            '}' | ']' => self.close_container(),
            ':' => {
                if let Some(frame) = self.stack.last_mut()
                    && !frame.is_array()
                    && frame.phase == Phase::Colon
                {
                    frame.phase = Phase::Value;
                }
            }
            ',' => {
                if let Some(frame) = self.stack.last_mut() {
                    frame.phase = if frame.is_array() {
                        Phase::Value
                    } else {
                        Phase::Key
                    };
                }
            }
            other => {
                self.scalar.push(other);
                self.scalar_slot = self.value_slot();
                if self.scalar_slot.is_some() {
                    self.dirty = true;
                }
            }
        }
    }

    fn value_slot(&self) -> Option<Slot> {
        let Some(frame) = self.stack.last() else {
            return self.root.is_none().then_some(Slot::Root);
        };
        match &frame.kind {
            FrameKind::Detached { .. } => None,
            FrameKind::Array { items } => Some(Slot::Element(items.len())),
            FrameKind::Object { key, .. } => {
                if matches!(frame.phase, Phase::Value | Phase::Colon) {
                    key.as_ref().map(|k| Slot::Member(k.clone()))
                } else {
                    None
                }
            }
        }
    }

    fn start_string(&mut self) {
        let is_key = self.stack.last().is_some_and(|frame| {
            !frame.is_array() && matches!(frame.phase, Phase::Key | Phase::Comma)
        });
        if is_key {
            self.open_string = Some(OpenString {
                target: StringTarget::Key,
                slot: None,
                text: String::new(),
                escape: String::new(),
                pending_high_surrogate: None,
            });
            return;
        }
        let slot = self.value_slot();
        if slot.is_some() {
            self.dirty = true;
        }
        self.open_string = Some(OpenString {
            target: StringTarget::Value,
            slot,
            text: String::new(),
            escape: String::new(),
            pending_high_surrogate: None,
        });
    }

    fn end_string(&mut self, open: OpenString) {
        match open.target {
            StringTarget::Key => {
                if let Some(frame) = self.stack.last_mut() {
                    if let FrameKind::Object { key, .. } = &mut frame.kind {
                        *key = Some(open.text);
                    }
                    frame.phase = Phase::Colon;
                }
            }
            StringTarget::Value => {
                let cost = 1 + open.text.len();
                self.place(open.slot, Value::String(open.text), cost);
                self.value_ended();
            }
        }
    }

    fn end_scalar(&mut self) {
        let token = std::mem::take(&mut self.scalar);
        let slot = self.scalar_slot.take();
        if let Some(value) = scalar_value(&token) {
            self.place(slot, value, 1);
        } else if slot.is_some() {
            self.dirty = true;
        }
        self.value_ended();
    }

    fn pending_scalar(&self) -> Option<(Slot, Value)> {
        let slot = self.scalar_slot.as_ref()?;
        if self.scalar.is_empty() || self.scalar.len() > MAX_PENDING_SCALAR_LENGTH {
            return None;
        }
        let value = pending_scalar_value(&self.scalar)?;
        Some((slot.clone(), value))
    }

    fn open_container(&mut self, is_array: bool) {
        let slot = (self.stack.len() < MAX_NESTING_DEPTH)
            .then(|| self.value_slot())
            .flatten();
        let attached = slot.is_some();
        let kind = if !attached {
            FrameKind::Detached { is_array }
        } else if is_array {
            FrameKind::Array { items: Vec::new() }
        } else {
            FrameKind::Object {
                map: Map::new(),
                key: None,
            }
        };
        let cost = usize::from(attached);
        if attached {
            self.committed_cost += 1;
            self.dirty = true;
        }
        self.stack.push(Frame {
            kind,
            slot,
            phase: if is_array { Phase::Value } else { Phase::Key },
            cost,
        });
    }

    fn close_container(&mut self) {
        let Some(frame) = self.stack.pop() else {
            return;
        };
        let value = match frame.kind {
            FrameKind::Object { map, .. } => Some(Value::Object(map)),
            FrameKind::Array { items } => Some(Value::Array(items)),
            FrameKind::Detached { .. } => None,
        };
        if let (Some(slot), Some(value)) = (frame.slot, value) {
            self.place_closed_container(slot, value, frame.cost);
        }
        self.value_ended();
    }

    fn value_ended(&mut self) {
        match self.stack.last_mut() {
            Some(frame) => frame.phase = Phase::Comma,
            None => {
                if self.root.is_some() {
                    self.done = true;
                }
            }
        }
    }

    fn place(&mut self, slot: Option<Slot>, value: Value, val_cost: usize) {
        let Some(slot) = slot else {
            return;
        };
        self.dirty = true;
        match slot {
            Slot::Root => {
                self.root = Some(value);
                self.committed_cost = val_cost;
            }
            Slot::Element(index) => {
                if let Some(frame) = self.stack.last_mut()
                    && let FrameKind::Array { items } = &mut frame.kind
                {
                    if index == items.len() {
                        items.push(value);
                        frame.cost += val_cost;
                        self.committed_cost += val_cost;
                    } else if index < items.len() {
                        let old_cost = value_cost(&items[index]);
                        items[index] = value;
                        frame.cost = frame.cost.saturating_sub(old_cost) + val_cost;
                        self.committed_cost =
                            self.committed_cost.saturating_sub(old_cost) + val_cost;
                    }
                }
            }
            Slot::Member(key) => {
                if let Some(frame) = self.stack.last_mut()
                    && let FrameKind::Object { map, .. } = &mut frame.kind
                {
                    let key_len = key.len();
                    if let Some(old) = map.insert(key, value) {
                        let old_cost = value_cost(&old);
                        frame.cost = frame.cost.saturating_sub(old_cost) + val_cost;
                        self.committed_cost =
                            self.committed_cost.saturating_sub(old_cost) + val_cost;
                    } else {
                        let added = 1 + key_len + val_cost;
                        frame.cost += added;
                        self.committed_cost += added;
                    }
                }
            }
        }
    }

    /// Move an already-accounted attached container into its parent slot.
    fn place_closed_container(&mut self, slot: Slot, value: Value, container_cost: usize) {
        self.dirty = true;
        match slot {
            Slot::Root => {
                self.root = Some(value);
            }
            Slot::Element(index) => {
                if let Some(frame) = self.stack.last_mut()
                    && let FrameKind::Array { items } = &mut frame.kind
                {
                    if index == items.len() {
                        items.push(value);
                        frame.cost += container_cost;
                    } else if index < items.len() {
                        let old_cost = value_cost(&items[index]);
                        items[index] = value;
                        frame.cost = frame.cost.saturating_sub(old_cost) + container_cost;
                        self.committed_cost = self.committed_cost.saturating_sub(old_cost);
                    }
                }
            }
            Slot::Member(key) => {
                if let Some(frame) = self.stack.last_mut()
                    && let FrameKind::Object { map, .. } = &mut frame.kind
                {
                    let key_len = key.len();
                    if let Some(old) = map.insert(key, value) {
                        let old_cost = value_cost(&old);
                        frame.cost = frame.cost.saturating_sub(old_cost) + container_cost;
                        self.committed_cost = self.committed_cost.saturating_sub(old_cost);
                    } else {
                        let key_overhead = 1 + key_len;
                        frame.cost += key_overhead + container_cost;
                        self.committed_cost += key_overhead;
                    }
                }
            }
        }
    }

    fn materialize(&self, pending: Option<(Slot, Value)>) -> Option<Value> {
        let open_leaf: Option<(Slot, Value)> = self
            .open_string
            .as_ref()
            .filter(|open| open.target == StringTarget::Value)
            .and_then(|open| {
                open.slot
                    .clone()
                    .map(|slot| (slot, Value::String(open.text.clone())))
            })
            .or(pending);

        if self.stack.is_empty() {
            return match open_leaf {
                Some((Slot::Root, value)) => Some(value),
                _ => self.root.clone(),
            };
        }

        let mut child: Option<(Slot, Value)> = None;
        for depth in (0..self.stack.len()).rev() {
            let frame = &self.stack[depth];
            let mut value = match &frame.kind {
                FrameKind::Object { map, .. } => Value::Object(map.clone()),
                FrameKind::Array { items } => Value::Array(items.clone()),
                FrameKind::Detached { .. } => {
                    child = None;
                    continue;
                }
            };
            if depth == self.stack.len() - 1
                && let Some((slot, leaf)) = open_leaf.as_ref()
            {
                apply_slot(&mut value, slot, leaf.clone());
            }
            if let Some((child_slot, child_value)) = child.take() {
                apply_slot(&mut value, &child_slot, child_value);
            }
            if let Some(slot) = frame.slot.clone() {
                child = Some((slot, value));
            }
        }

        match child {
            Some((Slot::Root, value)) => Some(value),
            _ => self.root.clone(),
        }
    }
}

impl Frame {
    fn is_array(&self) -> bool {
        matches!(
            self.kind,
            FrameKind::Array { .. } | FrameKind::Detached { is_array: true }
        )
    }
}

fn apply_slot(container: &mut Value, slot: &Slot, value: Value) {
    match (container, slot) {
        (Value::Object(map), Slot::Member(key)) => {
            map.insert(key.clone(), value);
        }
        (Value::Array(items), Slot::Element(index)) => {
            if *index == items.len() {
                items.push(value);
            } else if *index < items.len() {
                items[*index] = value;
            }
        }
        _ => {}
    }
}

fn value_cost(value: &Value) -> usize {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => 1,
        Value::String(s) => 1 + s.len(),
        Value::Array(items) => 1 + items.iter().map(value_cost).sum::<usize>(),
        Value::Object(map) => {
            1 + map
                .iter()
                .map(|(k, v)| 1 + k.len() + value_cost(v))
                .sum::<usize>()
        }
    }
}

fn should_store_string(open: &OpenString) -> bool {
    open.target == StringTarget::Key || open.slot.is_some()
}

fn flush_pending_surrogate(open: &mut OpenString) {
    if open.pending_high_surrogate.take().is_some() && should_store_string(open) {
        open.text.push(char::REPLACEMENT_CHARACTER);
    }
}

fn append_open_string(open: &mut OpenString, piece: &str) {
    if piece.is_empty() {
        return;
    }
    flush_pending_surrogate(open);
    if should_store_string(open) {
        open.text.push_str(piece);
    }
}

/// Continue an escape sequence with `ch`. Returns `true` if `ch` was consumed as part of
/// the escape, or `false` if `ch` is not part of the escape and must be processed as a
/// normal string character.
fn continue_escape(open: &mut OpenString, ch: char) -> bool {
    if open.escape == "\\" {
        let simple = match ch {
            '"' => Some("\""),
            '\\' => Some("\\"),
            '/' => Some("/"),
            'b' => Some("\u{0008}"),
            'f' => Some("\u{000c}"),
            'n' => Some("\n"),
            'r' => Some("\r"),
            't' => Some("\t"),
            _ => None,
        };
        if let Some(decoded) = simple {
            open.escape.clear();
            append_open_string(open, decoded);
            return true;
        }
        if ch == 'u' {
            open.escape.push('u');
            return true;
        }
        open.escape.clear();
        append_open_string(open, "\\");
        return false;
    }
    if ch.is_ascii_hexdigit() {
        open.escape.push(ch);
        if open.escape.len() < 6 {
            return true;
        }
        let code_unit = u16::from_str_radix(&open.escape[2..6], 16).unwrap_or(0);
        open.escape.clear();
        if (0xD800..=0xDBFF).contains(&code_unit) {
            flush_pending_surrogate(open);
            open.pending_high_surrogate = Some(code_unit);
        } else if (0xDC00..=0xDFFF).contains(&code_unit) {
            if let Some(hi) = open.pending_high_surrogate.take() {
                let cp =
                    0x10000 + (((u32::from(hi) - 0xD800) << 10) | (u32::from(code_unit) - 0xDC00));
                if should_store_string(open) {
                    open.text
                        .push(char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER));
                }
            } else if should_store_string(open) {
                open.text.push(char::REPLACEMENT_CHARACTER);
            }
        } else {
            flush_pending_surrogate(open);
            if should_store_string(open) {
                open.text.push(
                    char::from_u32(u32::from(code_unit)).unwrap_or(char::REPLACEMENT_CHARACTER),
                );
            }
        }
        return true;
    }
    let literal = std::mem::take(&mut open.escape);
    append_open_string(open, &literal);
    false
}

fn is_delimiter_byte(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t' | b'\n' | b'\r' | b',' | b':' | b'{' | b'}' | b'[' | b']' | b'"'
    )
}

fn scalar_value(token: &str) -> Option<Value> {
    match token {
        "true" => Some(Value::Bool(true)),
        "false" => Some(Value::Bool(false)),
        "null" => Some(Value::Null),
        _ => parse_json_number(token),
    }
}

fn pending_scalar_value(token: &str) -> Option<Value> {
    for (literal, value) in [
        ("true", Value::Bool(true)),
        ("false", Value::Bool(false)),
        ("null", Value::Null),
    ] {
        if literal.starts_with(token) {
            return Some(value);
        }
    }
    if let Some(number) = parse_json_number(token) {
        return Some(number);
    }
    // Incomplete exponent: e.g. "1e", "1.5E+", "-2e-".
    let mantissa = token
        .strip_suffix(['+', '-'])
        .unwrap_or(token)
        .strip_suffix(['e', 'E'])?;
    if !mantissa.contains(['e', 'E']) {
        parse_json_number(mantissa)
    } else {
        None
    }
}

fn parse_json_number(token: &str) -> Option<Value> {
    match serde_json::from_str::<Value>(token) {
        Ok(value @ Value::Number(_)) => Some(value),
        _ => None,
    }
}

/// The arguments of one streaming tool call: holds the raw argument text for the single
/// strict parse when the call finishes, and a [`StreamingJsonParser`] for incremental
/// partial arguments while the call streams.
#[derive(Debug, Default)]
pub struct ToolCallArgumentsStream {
    text: String,
    parser: StreamingJsonParser,
    arguments: Map<String, Value>,
    last_revision: u64,
}

impl ToolCallArgumentsStream {
    pub fn new() -> Self {
        Self::default()
    }

    /// Raw argument text received so far.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Append a piece of argument text and return the current partial arguments object.
    pub fn append(&mut self, delta: &str) -> &Map<String, Value> {
        let _ = self.append_if_changed(delta);
        &self.arguments
    }

    /// Feed a delta without triggering a throttled snapshot or cloning the partial map.
    pub(crate) fn push_delta(&mut self, delta: &str) {
        self.text.push_str(delta);
        self.parser.append(delta);
    }

    /// Append a piece of argument text, returning `Some(&arguments)` only when the
    /// throttled snapshot actually changed.
    pub(crate) fn append_if_changed(&mut self, delta: &str) -> Option<&Map<String, Value>> {
        self.text.push_str(delta);
        self.parser.append(delta);
        let _ = self.parser.snapshot();
        let rev = self.parser.revision();
        if rev == self.last_revision {
            return None;
        }
        self.last_revision = rev;
        self.sync_arguments_from_snapshot();
        Some(&self.arguments)
    }

    /// Force an unthrottled partial snapshot (used when a call closes before finishing).
    pub(crate) fn partial_unthrottled(&mut self) -> Map<String, Value> {
        let _ = self.parser.snapshot_unthrottled();
        self.last_revision = self.parser.revision();
        self.sync_arguments_from_snapshot();
        self.arguments.clone()
    }

    /// Strictly parse the complete accumulated text when the tool call finishes.
    pub fn finish(&self) -> Result<Map<String, Value>, String> {
        parse_tool_call_arguments(&self.text)
    }

    fn sync_arguments_from_snapshot(&mut self) {
        self.arguments = match self.parser.snapshot.as_ref() {
            Some(Value::Object(map)) => map.clone(),
            _ => Map::new(),
        };
    }
}

/// Parse tool-call arguments that may have been cut off mid-stream.
///
/// Complete JSON parses normally. Strings with raw control characters or backslashes
/// that start no valid escape are repaired. Truncated JSON is closed off at the last
/// complete value: an unfinished string is closed, a dangling key is dropped, a partial
/// literal is completed and open containers are closed. Anything that still does not
/// parse, or is not an object, yields an empty object.
pub fn parse_streaming_json(raw: &str) -> Map<String, Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Map::new();
    }
    let parse = |json: &str| match serde_json::from_str(json) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    };
    let strings_repaired = repair_strings(trimmed);
    let changed = strings_repaired != trimmed;
    parse(trimmed)
        .or_else(|| changed.then(|| parse(&strings_repaired)).flatten())
        .or_else(|| parse(&repair(trimmed)))
        .or_else(|| changed.then(|| parse(&repair(&strings_repaired))).flatten())
        .unwrap_or_default()
}

/// Parse the complete argument text of a finished tool call, as Pi's
/// `parseToolCallArguments`. Unlike [`parse_streaming_json`], text that is not a JSON
/// object, even after its strings are repaired, is not cut back to a valid prefix: the
/// error describes it and includes the text, so validation can show the model what it
/// sent.
pub fn parse_tool_call_arguments(raw: &str) -> Result<Map<String, Value>, String> {
    if raw.trim().is_empty() {
        return Ok(Map::new());
    }
    let parsed = serde_json::from_str::<Value>(raw).or_else(|error| {
        let repaired = repair_strings(raw);
        if repaired == raw {
            return Err(error);
        }
        serde_json::from_str::<Value>(&repaired)
    });
    match parsed {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(format!(
            "Tool arguments must be a JSON object\n\nReceived arguments:\n{raw}"
        )),
        Err(error) => Err(format!("{error}\n\nReceived arguments:\n{raw}")),
    }
}

/// Escape what JSON does not allow inside strings: raw control characters, and
/// backslashes that start no valid escape.
fn repair_strings(json: &str) -> String {
    let mut repaired = String::with_capacity(json.len());
    let mut in_string = false;
    let mut chars = json.char_indices().peekable();
    while let Some((offset, ch)) = chars.next() {
        if !in_string {
            repaired.push(ch);
            in_string = ch == '"';
            continue;
        }
        match ch {
            '"' => {
                repaired.push(ch);
                in_string = false;
            }
            '\\' => match chars.peek().map(|(_, next)| *next) {
                Some('u')
                    if json
                        .get(offset + 2..offset + 6)
                        .is_some_and(|digits| digits.bytes().all(|b| b.is_ascii_hexdigit())) =>
                {
                    repaired.push_str(&json[offset..offset + 6]);
                    chars.nth(4);
                }
                // `\u` without four hex digits, as in `\usepackage`, is no escape either.
                Some(next @ ('"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't')) => {
                    repaired.push('\\');
                    repaired.push(next);
                    chars.next();
                }
                // Any other backslash stands for itself.
                _ => repaired.push_str("\\\\"),
            },
            '\u{8}' => repaired.push_str("\\b"),
            '\u{c}' => repaired.push_str("\\f"),
            '\n' => repaired.push_str("\\n"),
            '\r' => repaired.push_str("\\r"),
            '\t' => repaired.push_str("\\t"),
            control if control < ' ' => {
                repaired.push_str(&format!("\\u{:04x}", u32::from(control)));
            }
            other => repaired.push(other),
        }
    }
    repaired
}

#[derive(Clone, Copy, PartialEq)]
enum RepairFrame {
    Object,
    Array,
}

fn repair(input: &str) -> String {
    let mut out = String::from(input);
    let mut stack = Vec::new();
    let mut in_string = false;
    let mut escaped = false;
    let mut string_start = 0;
    let mut string_is_key = false;
    // In an object, whether the next string is a key (after `{` or `,`).
    let mut expecting_key = false;
    // The byte offset of a complete key still waiting for its `:`.
    let mut pending_key: Option<usize> = None;

    for (offset, ch) in input.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
                if string_is_key {
                    pending_key = Some(string_start);
                }
            }
            continue;
        }
        match ch {
            '"' => {
                in_string = true;
                string_start = offset;
                string_is_key = stack.last() == Some(&RepairFrame::Object) && expecting_key;
            }
            '{' => {
                stack.push(RepairFrame::Object);
                expecting_key = true;
            }
            '[' => {
                stack.push(RepairFrame::Array);
                expecting_key = false;
            }
            '}' | ']' => {
                stack.pop();
                expecting_key = false;
            }
            ',' => expecting_key = stack.last() == Some(&RepairFrame::Object),
            ':' => {
                expecting_key = false;
                pending_key = None;
            }
            _ => {}
        }
    }

    if in_string {
        if string_is_key {
            out.truncate(string_start);
        } else {
            drop_partial_escape(&mut out, string_start);
            out.push('"');
        }
    } else if let Some(key_start) = pending_key {
        out.truncate(key_start);
    }

    loop {
        let before = out.len();
        let trimmed_len = out.trim_end().len();
        out.truncate(trimmed_len);
        if out.ends_with(',') {
            out.pop();
        } else if out.ends_with(':') {
            out.push_str("null");
        } else {
            complete_literal(&mut out);
            strip_partial_number(&mut out);
        }
        if out.len() == before {
            break;
        }
    }

    for frame in stack.iter().rev() {
        out.push(match frame {
            RepairFrame::Object => '}',
            RepairFrame::Array => ']',
        });
    }
    out
}

/// Drop a trailing backslash or an incomplete `\u` escape from an unterminated string.
fn drop_partial_escape(out: &mut String, string_start: usize) {
    let body = &out[string_start + 1..];
    if let Some(slash) = body.rfind('\\') {
        let escape = &body[slash..];
        let complete = match escape.chars().nth(1) {
            None => false,
            Some('u') => escape.len() >= 6,
            Some(_) => true,
        };
        // A backslash that is itself escaped (`\\`) ends a complete escape.
        let preceding = body[..slash]
            .chars()
            .rev()
            .take_while(|c| *c == '\\')
            .count();
        if !complete && preceding % 2 == 0 {
            out.truncate(string_start + 1 + slash);
        }
    }
}

fn complete_literal(out: &mut String) {
    for literal in ["true", "false", "null"] {
        for len in 1..literal.len() {
            let prefix = &literal[..len];
            if out.ends_with(prefix) {
                let before = out[..out.len() - len].chars().next_back();
                if matches!(before, Some(':' | ',' | '[' | ' ' | '\n' | '\t' | '\r')) {
                    out.push_str(&literal[len..]);
                    return;
                }
            }
        }
    }
}

fn strip_partial_number(out: &mut String) {
    while out.ends_with(['-', '+', '.', 'e', 'E']) {
        let before = out[..out.len() - 1].chars().next_back();
        // `e`/`E` only belong to a number when a digit precedes them.
        if out.ends_with(['e', 'E']) && !before.is_some_and(|c| c.is_ascii_digit()) {
            break;
        }
        out.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(raw: &str) -> Value {
        Value::Object(parse_streaming_json(raw))
    }

    #[test]
    fn complete_json_parses_as_is() {
        assert_eq!(
            parse(r#"{"a": [1, {"b": "c"}]}"#),
            json!({"a": [1, {"b": "c"}]})
        );
    }

    #[test]
    fn truncated_json_is_closed_at_the_last_complete_value() {
        assert_eq!(parse(r#"{"path": "/tmp/fi"#), json!({"path": "/tmp/fi"}));
        assert_eq!(parse(r#"{"a": 1, "b"#), json!({"a": 1}));
        assert_eq!(parse(r#"{"a": 1, "b""#), json!({"a": 1}));
        assert_eq!(parse(r#"{"a": [1, 2"#), json!({"a": [1, 2]}));
        assert_eq!(parse(r#"{"a": tr"#), json!({"a": true}));
        assert_eq!(parse(r#"{"a": nu"#), json!({"a": null}));
        assert_eq!(parse(r#"{"a":"#), json!({"a": null}));
        assert_eq!(parse(r#"{"a": 1,"#), json!({"a": 1}));
        assert_eq!(parse(r#"{"a": -1."#), json!({"a": -1}));
        assert_eq!(parse(r#"{"a": "x\"#), json!({"a": "x"}));
        assert_eq!(parse(r#"{"a": "x\u00"#), json!({"a": "x"}));
        assert_eq!(parse(r#"{"a": "x\\"#), json!({"a": "x\\"}));
        assert_eq!(
            parse(r#"{"a": {"b": {"c": "d"#),
            json!({"a": {"b": {"c": "d"}}})
        );
    }

    #[test]
    fn raw_control_characters_and_invalid_escapes_are_repaired() {
        assert_eq!(
            parse("{\"path\":\"A\\H\",\"text\":\"col1\tcol2\"}"),
            json!({ "path": "A\\H", "text": "col1\tcol2" })
        );
        assert_eq!(
            parse("{\"a\": \"line1\nline2\u{1}\", \"b\": \"x\\\"y\\\\z\\u00e9\\/\"}"),
            json!({ "a": "line1\nline2\u{1}", "b": "x\"y\\z\u{e9}/" })
        );
        // Cut off as well.
        assert_eq!(
            parse("{\"a\": \"line1\nline2"),
            json!({ "a": "line1\nline2" })
        );
        assert_eq!(
            parse("{\"a\": \"C:\\dir\", \"b\": [1"),
            json!({ "a": "C:\\dir", "b": [1] })
        );
    }

    #[test]
    fn a_backslash_u_without_hex_digits_stays_literal() {
        assert_eq!(
            parse(r#"{"text":"\url{x}"}"#),
            json!({ "text": "\\url{x}" })
        );
        // The fields after it are kept.
        assert_eq!(
            parse(r#"{"path":"a.tex","content":"\usepackage{x}","mode":"w"}"#),
            json!({ "path": "a.tex", "content": "\\usepackage{x}", "mode": "w" })
        );
        assert_eq!(
            parse(r#"{"text":"caf\u00e9 \url"}"#),
            json!({ "text": "caf\u{e9} \\url" })
        );
        assert_eq!(parse(r#"{"text":"ab\u00"#), json!({ "text": "ab" }));
    }

    #[test]
    fn finished_arguments_are_parsed_strictly() {
        assert_eq!(
            parse_tool_call_arguments(r#"{"kind":"seek","note":"\url"}"#),
            Ok(json!({ "kind": "seek", "note": "\\url" })
                .as_object()
                .cloned()
                .unwrap())
        );
        assert_eq!(parse_tool_call_arguments(" "), Ok(Map::new()));
        // Neither the valid prefix of malformed JSON nor cut-off JSON is kept.
        for raw in [
            r#"{"action":"apply","actions":[{"kind":"seek","time":.5}]}"#,
            r#"{"kind":"seek","clipId":"clip-fl"#,
        ] {
            let error = parse_tool_call_arguments(raw).unwrap_err();
            assert!(
                error.ends_with(&format!("\n\nReceived arguments:\n{raw}")),
                "{error}"
            );
        }
        assert_eq!(
            parse_tool_call_arguments("[1,2]"),
            Err("Tool arguments must be a JSON object\n\nReceived arguments:\n[1,2]".into())
        );
    }

    #[test]
    fn non_objects_and_garbage_become_empty() {
        assert_eq!(parse(""), json!({}));
        assert_eq!(parse("[1, 2]"), json!({}));
        assert_eq!(parse("not json"), json!({}));
    }

    fn stream_chunks(text: &str, chunk_size: usize) -> Option<Value> {
        let mut parser = StreamingJsonParser::new();
        let chars: Vec<char> = text.chars().collect();
        for chunk in chars.chunks(chunk_size) {
            let piece: String = chunk.iter().collect();
            parser.append(&piece);
            let _ = parser.snapshot();
        }
        parser.snapshot_unthrottled().cloned()
    }

    #[test]
    fn streaming_parser_handles_chunk_boundaries_escapes_and_surrogates() {
        let doc = r#"{"path":"a/b.txt","text":"line1\nline2\t\"quoted\" \\ caf\u00e9 \uD83D\uDE00 \usepackage{x}","nested":{"arr":[1, -2.5, 3e2, true, false, null]}}"#;
        let expected = json!({
            "path": "a/b.txt",
            "text": "line1\nline2\t\"quoted\" \\ caf\u{e9} \u{1F600} \\usepackage{x}",
            "nested": { "arr": [1, -2.5, 3e2, true, false, null] }
        });
        for chunk_size in [1, 2, 3, 5, 7, 13, doc.len()] {
            assert_eq!(
                stream_chunks(doc, chunk_size),
                Some(expected.clone()),
                "chunk_size={chunk_size}"
            );
        }
    }

    #[test]
    fn streaming_parser_matches_partial_rules_across_1_byte_chunks() {
        let mut parser = StreamingJsonParser::new();
        parser.append(r#"{"a": "hi "#);
        // Trailing whitespace inside an unterminated string is preserved.
        assert_eq!(parser.snapshot(), Some(&json!({ "a": "hi " })));
        // Partial escape is held back until complete.
        parser.append(r"\");
        assert_eq!(parser.snapshot(), Some(&json!({ "a": "hi " })));
        parser.append("u00");
        assert_eq!(parser.snapshot(), Some(&json!({ "a": "hi " })));
        parser.append("e9");
        assert_eq!(parser.snapshot(), Some(&json!({ "a": "hi \u{e9}" })));
        parser.append(r#"", "b": tr"#);
        assert_eq!(
            parser.snapshot(),
            Some(&json!({ "a": "hi \u{e9}", "b": true }))
        );
        parser.append(r#"ue, "c": fa"#);
        assert_eq!(
            parser.snapshot(),
            Some(&json!({ "a": "hi \u{e9}", "b": true, "c": false }))
        );
        parser.append(r#"lse, "d": nu"#);
        assert_eq!(
            parser.snapshot(),
            Some(&json!({ "a": "hi \u{e9}", "b": true, "c": false, "d": null }))
        );
        parser.append(r#"ll, "e": 1.5e+"#);
        assert_eq!(
            parser.snapshot(),
            Some(&json!({ "a": "hi \u{e9}", "b": true, "c": false, "d": null, "e": 1.5 }))
        );
        parser.append(r#"2} trailing garbage"#);
        assert_eq!(
            parser.snapshot(),
            Some(&json!({ "a": "hi \u{e9}", "b": true, "c": false, "d": null, "e": 1.5e+2 }))
        );
    }

    #[test]
    fn streaming_parser_tolerates_missing_commas_colons_raw_control_and_drops_nan() {
        assert_eq!(
            stream_chunks(r#"{"a" 1 "b" "x"}"#, 1),
            Some(json!({ "a": 1, "b": "x" }))
        );
        assert_eq!(
            stream_chunks("{\"a\": \"line1\nline2\", \"b\": NaN, \"c\": Infinity}", 1),
            Some(json!({ "a": "line1\nline2" }))
        );
        assert_eq!(
            stream_chunks(r#"{"a": 1, {"dropped": 2}, "b": 3}"#, 1),
            Some(json!({ "a": 1, "b": 3 }))
        );
    }

    #[test]
    fn tool_call_arguments_stream_handles_large_payload_in_linear_time() {
        let mut stream = ToolCallArgumentsStream::new();
        let body = "x".repeat(100_000);
        let full = format!(r#"{{"path":"big.txt","content":"{body}"}}"#);
        let started = std::time::Instant::now();
        for chunk in full.as_bytes().chunks(16) {
            let piece = std::str::from_utf8(chunk).unwrap();
            let _ = stream.append(piece);
        }
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "100 KiB streamed tool call took {elapsed:?}, expected linear time"
        );
        let finished = stream.finish().unwrap();
        assert_eq!(finished["path"], "big.txt");
        assert_eq!(finished["content"].as_str().unwrap().len(), 100_000);
    }

    #[test]
    fn deeply_nested_streamed_arguments_do_not_overflow_stack() {
        // Run on a constrained stack to make deep-recursion safety deterministic.
        let handle = std::thread::Builder::new()
            .name("deep-json-stream".into())
            .stack_size(512 * 1024)
            .spawn(|| {
                use crate::stream::{AssistantMessageAccumulator, AssistantMessageEvent};
                use crate::types::{AssistantMessage, StopReason, Usage};

                let depth = 8_000;
                let unfinished = format!(r#"{{"deep":{}"#, "[".repeat(depth));
                let completed = format!("{}{}}}", unfinished, "]".repeat(depth));

                // 1. StreamingJsonParser: unfinished & completed deep input.
                let mut parser = StreamingJsonParser::new();
                for chunk in unfinished.as_bytes().chunks(64) {
                    parser.append(std::str::from_utf8(chunk).unwrap());
                    let _ = parser.snapshot();
                }
                assert!(parser.snapshot_unthrottled().is_some());
                drop(parser);

                // 2. ToolCallArgumentsStream: partial snapshots stay bounded, strict
                // finish() rejects over-depth input cleanly with a controlled error.
                let mut stream = ToolCallArgumentsStream::new();
                for chunk in completed.as_bytes().chunks(128) {
                    let _ = stream.append(std::str::from_utf8(chunk).unwrap());
                }
                let _ = stream.partial_unthrottled();
                let err = stream
                    .finish()
                    .expect_err("strict finish must reject over-depth JSON");
                assert!(err.contains("recursion limit exceeded"), "{err}");

                // 3. AssistantMessageAccumulator: streaming deltas + drop stay safe.
                let initial = AssistantMessage {
                    content: Vec::new(),
                    api: "openai-completions".into(),
                    provider: "test".into(),
                    model: "test".into(),
                    response_id: None,
                    thinking_level: None,
                    usage: Usage::default(),
                    stop_reason: StopReason::Stop,
                    error_message: None,
                    timestamp: 0,
                };
                let mut acc = AssistantMessageAccumulator::new(initial);
                acc.apply(&AssistantMessageEvent::ToolCallStart {
                    index: 0,
                    id: "call_1".into(),
                    name: "demo".into(),
                });
                for chunk in unfinished.as_bytes().chunks(128) {
                    acc.apply(&AssistantMessageEvent::ToolCallDelta {
                        index: 0,
                        delta: std::str::from_utf8(chunk).unwrap().to_string(),
                    });
                }
                assert_eq!(acc.into_message().content.len(), 1);

                // 4. Sibling fields after closing an over-depth value still parse.
                let with_sibling = format!(
                    r#"{{"deep":{}{},"after":"ok"}}"#,
                    "[".repeat(300),
                    "]".repeat(300)
                );
                let mut parser = StreamingJsonParser::new();
                parser.append(&with_sibling);
                let snap = parser.snapshot_unthrottled().unwrap();
                assert_eq!(snap["after"], "ok");
            })
            .unwrap();
        handle.join().unwrap();
    }
}
