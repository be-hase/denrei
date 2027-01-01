//! Best-effort reading of agent transcripts: assistant text written between tool calls, and
//! the turns a conversation has that the session didn't mirror.
//!
//! The formats are not stable contracts (docs/open-questions.md Q5): anything that doesn't
//! parse is skipped, and the final reply still comes from the `Stop` hook.

use std::io::{Read, Seek, SeekFrom};

use serde_json::Value;

/// An offset past any file: the next read starts from the file's end (see
/// [`read_new_assistant_texts`]). Kept within `i64` for the store.
pub const FROM_THE_END: u64 = i64::MAX as u64;

/// How many bytes before an offset its mark covers.
const MARK_BYTES: u64 = 64;

/// Most of a file read at once after an offset.
const READ_MAX: u64 = 16 * 1024 * 1024;

/// The assistant text appended to a transcript after `offset`, which `mark` names when known:
/// what the engine wants read for a report, done outside its lock
/// (docs/spec/02-agent-adapters.md).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Want {
    pub path: String,
    pub offset: u64,
    pub mark: Option<String>,
}

/// The result of a [`Want`], for `HookCall::transcript`: the complete lines after `offset`,
/// where each ends, and its assistant texts. `mark`: the place `end` is, when a line was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    pub path: String,
    pub offset: u64,
    pub lines: Vec<(u64, Vec<String>)>,
    pub end: u64,
    pub mark: Option<String>,
}

impl Want {
    /// Blocking file I/O: call it off the engine lock.
    pub fn read(self) -> Reading {
        let Want { path, offset, mark } = self;
        let (lines, end, mark) = match read_records(&path, offset, mark.as_deref(), None, None) {
            Records::Read(records, _, _) => {
                let end = records.last().map_or(offset, |r| r.end);
                let mark = records.last().map(|r| r.mark.clone());
                let lines = records
                    .into_iter()
                    .map(|r| (r.end, r.own_texts()))
                    .collect();
                (lines, end, mark)
            }
            Records::Rewritten(len) => (Vec::new(), len, None),
            Records::Gone | Records::Unchanged => (Vec::new(), offset, None),
        };
        Reading {
            path,
            offset,
            lines,
            end,
            mark,
        }
    }
}

/// Opens a transcript to read: a regular file, the path's last part never a symbolic link.
fn open(path: &str) -> Option<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    f.metadata().ok()?.file_type().is_file().then_some(f)
}

/// Current length of the file, used as the starting offset when a session connects.
pub fn len(path: &str) -> u64 {
    open(path)
        .and_then(|f| f.metadata().ok())
        .map_or(0, |m| m.len())
}

/// Reads complete lines appended after `offset`. Returns the assistant texts found and the
/// new offset (just after the last complete line).
pub fn read_new_assistant_texts(path: &str, offset: u64) -> (Vec<String>, u64) {
    match read_records(path, offset, None, None, None) {
        Records::Read(records, _, _) => {
            let end = records.last().map_or(offset, |r| r.end);
            (records.into_iter().flat_map(|r| r.texts).collect(), end)
        }
        Records::Rewritten(len) => (Vec::new(), len),
        Records::Gone | Records::Unchanged => (Vec::new(), offset),
    }
}

/// 64-bit FNV-1a.
fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The key a prompt is recognised by: its text, without the space around it.
pub fn prompt_key(text: &str) -> u64 {
    fnv(text.trim().as_bytes())
}

/// The place an offset is in a transcript, `dev:ino:fp`: the file by its identity, and a
/// fingerprint of the bytes right before the offset (`before`, the last of them).
fn mark_of(meta: &std::fs::Metadata, before: &[u8]) -> String {
    use std::os::unix::fs::MetadataExt;
    let n = before.len().min(MARK_BYTES as usize);
    let fp = fnv(&before[before.len() - n..]);
    format!("{}:{}:{fp:016x}", meta.dev(), meta.ino())
}

/// The bytes right before `offset` in `f` (at most `MARK_BYTES`), if `offset` is still the
/// place `mark` names: the same file, the end of a line, and the same bytes before it. With
/// no mark (or one that names only the file), the end of a line is enough.
fn at_mark(
    f: &mut std::fs::File,
    meta: &std::fs::Metadata,
    offset: u64,
    mark: Option<&str>,
) -> Option<Vec<u8>> {
    use std::os::unix::fs::MetadataExt;
    if offset > meta.len() {
        return None;
    }
    let from = offset.saturating_sub(MARK_BYTES);
    let mut before = Vec::new();
    f.seek(SeekFrom::Start(from)).ok()?;
    (&mut *f)
        .take(offset - from)
        .read_to_end(&mut before)
        .ok()?;
    if before.len() as u64 != offset - from || (offset > 0 && before.last() != Some(&b'\n')) {
        return None;
    }
    if let Some(mark) = mark {
        let mut parts = mark.split(':');
        let file = format!("{}:{}", meta.dev(), meta.ino());
        let named = format!("{}:{}", parts.next()?, parts.next()?);
        if named != file {
            return None;
        }
        if let Some(fp) = parts.next()
            && fp != format!("{:016x}", fnv(&before))
        {
            return None;
        }
    }
    Some(before)
}

/// One complete line of a transcript, as the readers see it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Record {
    /// The offsets of the line's start, and just after it.
    start: u64,
    end: u64,
    /// The place `end` is.
    mark: String,
    /// Its assistant texts (never thinking or reasoning).
    texts: Vec<String>,
    /// The agent's own output (a message, a tool call, thinking): the turn went on to it.
    model: bool,
    /// Its last content block is text: it may be the turn's final reply.
    ends_in_text: bool,
    /// A part of the conversation as its user saw it (not a subagent's, nor what the agent
    /// adds to a prompt).
    shown: bool,
    /// The prompt the user typed, if it is one.
    prompt: Option<String>,
    /// Claude Code: a part of the message that ends the turn (its `stop_reason` isn't a
    /// tool call).
    ends_turn: bool,
    /// Claude Code wrote it itself: why the model couldn't be asked.
    failure: bool,
    /// Codex: a turn starts (`task_started`), or ends (`task_complete`, `turn_aborted`),
    /// and its id.
    turn_starts: bool,
    turn_ends: bool,
    turn_id: Option<String>,
    /// Claude Code: written by a process the daemon doesn't run, one at the Mac.
    from_mac: bool,
    /// Claude Code: the tool calls in it, and the results.
    tools: Vec<MacItem>,
    /// Claude Code: the model it came from.
    by_model: Option<String>,
}

/// Whether a record of a Claude Code transcript was written by a process at the Mac: each
/// record names what started its process, `sdk-cli` for one of the daemon's.
fn from_mac(v: &Value) -> bool {
    v.get("entrypoint")
        .and_then(Value::as_str)
        .is_some_and(|e| e != "sdk-cli")
}

impl Record {
    /// Its assistant texts, if the daemon's process wrote them.
    fn own_texts(self) -> Vec<String> {
        if self.from_mac {
            Vec::new()
        } else {
            self.texts
        }
    }

    fn parse(line: &[u8], start: u64, end: u64, mark: String) -> Record {
        let v = serde_json::from_slice::<Value>(line).unwrap_or(Value::Null);
        let event = (v.get("type").and_then(Value::as_str) == Some("event_msg"))
            .then(|| v.pointer("/payload/type").and_then(Value::as_str))
            .flatten();
        let stop = v.pointer("/message/stop_reason").and_then(Value::as_str);
        Record {
            start,
            end,
            mark,
            texts: assistant_texts(&v),
            model: is_model_output(&v),
            ends_in_text: ends_in_text(&v),
            shown: shown_record(&v),
            prompt: prompt_of(&v),
            ends_turn: v.get("type").and_then(Value::as_str) == Some("assistant")
                && stop.is_some_and(|s| s != "tool_use"),
            failure: v.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true),
            turn_starts: event == Some("task_started"),
            turn_ends: matches!(event, Some("task_complete" | "turn_aborted")),
            turn_id: event
                .and(v.pointer("/payload/turn_id"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            from_mac: from_mac(&v),
            by_model: model_of(&v),
            tools: tools_of(v),
        }
    }
}

/// Whether Claude Code record `v` is a part of the conversation: others (what was sent to the
/// API, say) may repeat what one has.
pub fn said(v: &Value) -> bool {
    matches!(
        v.get("type").and_then(Value::as_str),
        Some("user" | "assistant")
    )
}

/// The tool calls in a Claude Code record, or their results.
fn tools_of(mut v: Value) -> Vec<MacItem> {
    if !said(&v) {
        return Vec::new();
    }
    let Some(Value::Array(blocks)) = v.pointer_mut("/message/content").map(Value::take) else {
        return Vec::new();
    };
    let tool = |mut b: Value| {
        let s = |b: &Value, k: &str| b.get(k).and_then(Value::as_str).map(str::to_owned);
        match s(&b, "type").as_deref() {
            Some("tool_use") => Some(MacItem::Call {
                id: s(&b, "id")?,
                name: s(&b, "name")?,
                input: b.get_mut("input").map(Value::take).unwrap_or(Value::Null),
            }),
            Some("tool_result") => {
                let failed = b.get("is_error").and_then(Value::as_bool) == Some(true);
                let id = s(&b, "tool_use_id")?;
                let mut given = b.get_mut("content").map(Value::take).unwrap_or(Value::Null);
                let image = crate::attach::image_block_data(&given).map(str::to_owned);
                if let Value::Array(blocks) = &mut given {
                    blocks.retain(|b| s(b, "type").as_deref() == Some("text"));
                }
                Some(MacItem::Result {
                    id,
                    ok: !failed,
                    given,
                    image,
                })
            }
            Some("text") if s(&b, "text")?.starts_with("[Request interrupted") => {
                Some(MacItem::Interrupted)
            }
            _ => None,
        }
    };
    blocks.into_iter().filter_map(tool).collect()
}

enum Records {
    /// Not there, or not a regular file; or not the conversation's (`owner`), as far as can
    /// be told.
    Gone,
    /// Its length is `offset`, or the file and length the caller already knows.
    Unchanged,
    /// Shorter than `offset` (rewritten or replaced), or `offset` is no longer the
    /// place its mark names: its length, where reading goes on.
    Rewritten(u64),
    /// The complete lines after `offset`, the file as read, and whether all of what
    /// followed `offset` was read (but for a line still being written).
    Read(Vec<Record>, Option<Known>, bool),
}

/// The complete lines after `offset` (at most 16 MiB): a last line still being written waits
/// for its newline. `mark`: the place `offset` was, checked before reading on from it.
/// `known`: a file and length already read, which read as unchanged. `owner`: the agent's id
/// of the conversation, when the path alone doesn't make the file the conversation's (a
/// transcript the agent didn't name): read without a mark that names the place, or started
/// over after a rewrite, the open file must name it (`belongs`).
fn read_records(
    path: &str,
    offset: u64,
    mark: Option<&str>,
    known: Option<Known>,
    owner: Option<&str>,
) -> Records {
    let Some(mut f) = open(path) else {
        return Records::Gone;
    };
    let Ok(meta) = f.metadata() else {
        return Records::Gone;
    };
    let fingerprinted = mark.is_some_and(|m| m.split(':').count() == 3);
    let owned = |f: &mut std::fs::File| owner.is_none_or(|id| belongs(f, id));
    if meta.len() < offset {
        // Rewritten (compaction), or to be read from its end: start over from there.
        if !owned(&mut f) {
            return Records::Gone;
        }
        return Records::Rewritten(last_line_end(&mut f, meta.len()));
    }
    if known == Some(Known::of(&meta)) {
        return Records::Unchanged;
    }
    if meta.len() == offset {
        // With a file read before that has since lost what followed `offset`, what it had
        // there is gone.
        return match known {
            Some(_) => Records::Rewritten(offset),
            None => Records::Unchanged,
        };
    }
    let Some(before) = at_mark(&mut f, &meta, offset, mark) else {
        // Not where reading stopped: the file was rewritten.
        if !owned(&mut f) {
            return Records::Gone;
        }
        return Records::Rewritten(last_line_end(&mut f, meta.len()));
    };
    // With no place known to be the conversation's, the file itself names it.
    if !fingerprinted && !owned(&mut f) {
        return Records::Gone;
    }
    if f.seek(SeekFrom::Start(offset)).is_err() {
        return Records::Gone;
    }
    let mut buf = before;
    let lead = buf.len();
    if (&mut f).take(READ_MAX).read_to_end(&mut buf).is_err() {
        return Records::Read(Vec::new(), None, false);
    }
    let base = offset - lead as u64;
    let mut records = Vec::new();
    let mut at = lead;
    while let Some(nl) = buf[at..].iter().position(|b| *b == b'\n') {
        let line = &buf[at..at + nl];
        let start = base + at as u64;
        at += nl + 1;
        let mark = mark_of(&meta, &buf[..at]);
        records.push(Record::parse(line, start, base + at as u64, mark));
    }
    // Held text is known by the file and the length up to the last complete line read.
    let end = records.last().map_or(offset, |r| r.end);
    let file = (end == meta.len()).then(|| Known::of(&meta));
    let whole = meta.len() - offset <= READ_MAX;
    Records::Read(records, file, whole)
}

/// Where the last complete line of transcript `path` ends now, and the mark of that place:
/// where reading "from the end" (`FROM_THE_END`) goes on. Blocking file I/O.
pub fn end_of(path: &str) -> Option<(u64, String)> {
    let mut f = open(path)?;
    let meta = f.metadata().ok()?;
    let end = last_line_end(&mut f, meta.len());
    let before = at_mark(&mut f, &meta, end, None)?;
    Some((end, mark_of(&meta, &before)))
}

/// How much of a transcript's end is looked at for the model of its last reply.
const MODEL_WINDOW: u64 = 4 * 1024 * 1024;

/// The model Claude Code conversation `id`'s last reply in transcript `path` came from
/// (`None`: none in its last 4 MiB, or not the conversation's). Blocking file I/O.
pub fn last_model(path: &str, id: &str) -> Option<String> {
    let mut f = open(path)?;
    let len = f.metadata().ok()?.len();
    if !belongs(&mut f, id) {
        return None;
    }
    let from = len.saturating_sub(MODEL_WINDOW);
    f.seek(SeekFrom::Start(from)).ok()?;
    let mut buf = Vec::new();
    f.take(len - from).read_to_end(&mut buf).ok()?;
    // A line cut off at either end doesn't parse.
    buf.rsplit(|b| *b == b'\n').find_map(|line| {
        let v = serde_json::from_slice::<Value>(line).ok()?;
        shown_record(&v).then(|| model_of(&v)).flatten()
    })
}

/// The model a Claude Code message (a record of the transcript, or of its stream) came from:
/// none for one Claude Code wrote itself, nor for a subagent's in the stream.
pub fn model_of(v: &Value) -> Option<String> {
    if v.get("type").and_then(Value::as_str) != Some("assistant")
        || v.get("parent_tool_use_id").is_some_and(Value::is_string)
    {
        return None;
    }
    v.pointer("/message/model")
        .and_then(Value::as_str)
        .filter(|m| crate::launch::settings::valid_model(m))
        .map(str::to_owned)
}

/// Where the last complete line of `f` (of length `len`) ends: reading goes on from there,
/// never inside a line still being written. Looked for back from the end, at most
/// `READ_MAX`; `len` when no line ends there.
fn last_line_end(f: &mut std::fs::File, len: u64) -> u64 {
    const CHUNK: u64 = 64 * 1024;
    let mut to = len;
    while to > 0 && len - to < READ_MAX {
        let from = to.saturating_sub(CHUNK);
        let mut buf = Vec::new();
        if f.seek(SeekFrom::Start(from)).is_err()
            || (&mut *f).take(to - from).read_to_end(&mut buf).is_err()
            || buf.len() as u64 != to - from
        {
            return len;
        }
        if let Some(i) = buf.iter().rposition(|b| *b == b'\n') {
            return from + i as u64 + 1;
        }
        to = from;
    }
    if to == 0 { 0 } else { len }
}

/// A file and its length, as a read found them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Known {
    dev: u64,
    ino: u64,
    len: u64,
}

impl Known {
    fn of(meta: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Known {
            dev: meta.dev(),
            ino: meta.ino(),
            len: meta.len(),
        }
    }
}

/// A read of a transcript made every so often between hooks
/// (docs/spec/02-agent-adapters.md, "Transcript tail"): of a turn that runs, or of a
/// conversation open at the Mac (`mac`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailWant {
    pub path: String,
    pub offset: u64,
    /// The place `offset` is, when known.
    pub mark: Option<String>,
    /// The file and length the last read found, when text at its end was held back: it
    /// reads as unchanged while it is still the same file of that length.
    pub known: Option<Known>,
    /// The turn the read is for (generation, rc epoch): a read that comes back in another
    /// is dropped.
    pub turn: (i64, i64),
    /// The conversation is open at the Mac: its prompts and replies are read, as turns of
    /// the PC.
    pub mac: bool,
    /// The agent's id of the conversation, when the file must be checked to be its
    /// transcript (`read_records`' `owner`): a conversation open at the Mac, whose path the
    /// daemon worked out rather than heard from the agent.
    pub conversation: Option<String>,
}

/// What a [`TailWant`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tail {
    pub path: String,
    pub offset: u64,
    pub turn: (i64, i64),
    /// Read as a conversation open at the Mac (`TailWant::mac`).
    pub mac: bool,
    pub found: TailFound,
}

/// What a conversation open at the Mac wrote, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacItem {
    /// A prompt the user typed there.
    Prompt(String),
    /// Assistant text; `last`: the turn ends with it; `failure`: it says why the turn failed.
    Text {
        text: String,
        last: bool,
        failure: bool,
    },
    /// A tool call.
    Call {
        id: String,
        name: String,
        input: Value,
    },
    /// What call `id` gave: a string or content blocks. `image`: the first image in it, taken
    /// out.
    Result {
        id: String,
        ok: bool,
        given: Value,
        image: Option<String>,
    },
    /// The user interrupted the turn.
    Interrupted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TailFound {
    /// Not there, or not a regular file.
    Gone,
    /// Nothing new since `offset` (or since the length known).
    Unchanged,
    /// Shorter than the offset, or rewritten: mirroring goes on from its end, `len`.
    Rewritten(u64),
    /// New complete lines. `texts`, up to `settled`, are followed by more of the turn: text
    /// between tool calls. `held`, up to `end`, is the text the transcript ends with, which
    /// may be the final reply. `file`: the file and its length as read. The marks are the
    /// places `settled` and `end` are, when a line ends there.
    New {
        texts: Vec<String>,
        settled: u64,
        settled_mark: Option<String>,
        held: Vec<String>,
        end: u64,
        end_mark: Option<String>,
        file: Option<Known>,
    },
    /// New complete lines of a conversation open at the Mac, up to `end` (at `mark`).
    /// `whole`: read to the file's end (but for a line still being written). `model`: the one
    /// its last reply came from.
    Mac {
        model: Option<String>,
        items: Vec<MacItem>,
        end: u64,
        mark: Option<String>,
        whole: bool,
    },
}

impl TailWant {
    /// Blocking file I/O: call it off the engine lock.
    pub fn read(self) -> Tail {
        let owner = self.conversation.as_deref();
        let found = match read_records(
            &self.path,
            self.offset,
            self.mark.as_deref(),
            self.known,
            owner,
        ) {
            Records::Gone => TailFound::Gone,
            Records::Unchanged => TailFound::Unchanged,
            Records::Rewritten(len) => TailFound::Rewritten(len),
            Records::Read(records, _, whole) if self.mac => mac_items(self.offset, records, whole),
            Records::Read(records, file, _) => split_tail(self.offset, records, file),
        };
        Tail {
            path: self.path,
            offset: self.offset,
            turn: self.turn,
            mac: self.mac,
            found,
        }
    }
}

fn mac_items(offset: u64, records: Vec<Record>, whole: bool) -> TailFound {
    let end = records.last().map_or(offset, |r| r.end);
    let mark = records.last().map(|r| r.mark.clone());
    let mut items = Vec::new();
    let mut model = None;
    for r in records.into_iter().filter(|r| r.shown) {
        model = r.by_model.or(model);
        if let Some(p) = r.prompt {
            items.push(MacItem::Prompt(p));
            continue;
        }
        let n = r.texts.len();
        for (i, text) in r.texts.into_iter().enumerate() {
            let (last, failure) = (r.ends_turn && i + 1 == n, r.failure);
            items.push(MacItem::Text {
                text,
                last,
                failure,
            });
        }
        items.extend(r.tools);
    }
    TailFound::Mac {
        model,
        items,
        end,
        mark,
        whole,
    }
}

/// How much of a Claude Code conversation's transcript a process of the daemon's knows
/// (docs/spec/02-agent-adapters.md#both-at-once): all of it up to `end`, and what it said last,
/// if it said anything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Knows {
    pub end: u64,
    /// The place `end` is (`mark_of`), if it is known.
    mark: Option<String>,
    said: Option<String>,
    /// The records that follow it, each with the one it follows.
    after: Vec<(String, String)>,
    /// The records the daemon's processes said they wrote (`wrote`), by their `uuid`.
    own: std::collections::HashSet<String>,
    /// Claude Code names the records of its answers as it says them.
    names: bool,
}

/// What was written to the transcript since ([`Knows::since`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Since {
    /// What the process knows once it is told of this, as it is of what it wrote itself.
    pub known: Knows,
    /// A process at the Mac said something: the daemon's doesn't know of it.
    pub mac: bool,
    /// Neither what the Mac's process said last nor what the daemon's did follows the other:
    /// the conversation split in two.
    pub split: bool,
    /// What the Mac's process said, and where each ends.
    pub items: Vec<(u64, MacItem)>,
}

impl Knows {
    /// All of transcript `path` as it is now.
    pub fn all_of(path: Option<&str>) -> Self {
        let end = path.and_then(end_of);
        Self::up_to(end.map(|(end, mark)| (end, Some(mark))).unwrap_or_default())
    }

    /// All of a transcript up to a place in it.
    pub fn up_to((end, mark): (u64, Option<String>)) -> Self {
        Self {
            end,
            mark,
            ..Self::default()
        }
    }

    /// The daemon's process wrote record `uuid`, or is to: an instruction given to it under that
    /// name, or something it said (`answer`: the agent's own words).
    pub fn wrote(&mut self, uuid: &str, answer: bool) {
        self.own.insert(uuid.to_owned());
        self.names |= answer;
    }

    /// Forgets the rest, but not which records are the daemon's own.
    pub fn moved_to(self, place: Knows) -> Self {
        Self {
            own: self.own,
            names: self.names,
            ..place
        }
    }

    /// Whether `v`, a record of a process started as the daemon's are (`sdk-cli`), is another
    /// program's: something said that the daemon's process never said, as far as it names what
    /// it says.
    fn others(&self, v: &Value) -> bool {
        self.names
            && v.get("uuid")
                .and_then(Value::as_str)
                .is_some_and(|id| !self.own.contains(id))
            && (is_model_output(v) || (shown_record(v) && prompt_of(v).is_some()))
    }

    /// Reads what was written to transcript `path` since. `None`: it can't be told (rewritten,
    /// or too much of it). Blocking file I/O.
    pub fn since(&self, path: &str) -> Option<Since> {
        let Some(mut f) = open(path) else {
            // Not written yet.
            return (self.end == 0).then(|| Since {
                known: self.clone(),
                ..Since::default()
            });
        };
        let meta = f.metadata().ok()?;
        let before = at_mark(&mut f, &meta, self.end, self.mark.as_deref())?;
        if meta.len() - self.end > READ_MAX {
            return None;
        }
        f.seek(SeekFrom::Start(self.end)).ok()?;
        let mut buf = Vec::new();
        f.take(READ_MAX).read_to_end(&mut buf).ok()?;
        let mut out = Since::default();
        let mut end = self.end;
        // The records in order, each with the one it follows, and what each side said last.
        let mut follows = self.after.clone();
        let (mut own, mut mac) = (self.said.clone(), None);
        for line in buf.split_inclusive(|b| *b == b'\n') {
            if line.last() != Some(&b'\n') {
                break;
            }
            let start = end;
            end += line.len() as u64;
            let Ok(v) = serde_json::from_slice::<Value>(line) else {
                continue;
            };
            let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
            let id = text("uuid");
            // A compaction starts a new chain, and names what it follows.
            if let Some(id) = &id
                && let Some(parent) = text("parentUuid").or_else(|| text("logicalParentUuid"))
            {
                follows.push((id.clone(), parent));
            }
            let said = matches!(
                v.get("type").and_then(Value::as_str),
                Some("user" | "assistant")
            ) && v.get("isSidechain").and_then(Value::as_bool) != Some(true);
            if !said {
                continue;
            }
            let others = !from_mac(&v) && self.others(&v);
            if !from_mac(&v) && !others {
                own = id.or(own);
                continue;
            }
            out.mac = true;
            if others {
                // Its words were mirrored as they were read: nothing tells them apart there.
                mac = id.or(mac);
                continue;
            }
            let r = Record::parse(line, start, end, String::new());
            if r.model || (r.shown && r.prompt.is_some()) {
                mac = id.or(mac);
            }
            if let TailFound::Mac { items, .. } = mac_items(start, vec![r], true) {
                out.items.extend(items.into_iter().map(|i| (end, i)));
            }
        }
        if let (Some(own), Some(mac)) = (&own, &mac) {
            out.split = !after(own, &follows).contains(mac.as_str())
                && !after(mac, &follows).contains(own.as_str());
        }
        let kept = own.as_ref().map(|own| {
            let after = after(own, &follows);
            let kept = follows.iter().filter(|(id, _)| after.contains(id.as_str()));
            kept.cloned().collect()
        });
        let read = [&before[..], &buf[..(end - self.end) as usize]].concat();
        out.known = Knows {
            end,
            mark: Some(mark_of(&meta, &read)),
            after: kept.unwrap_or_default(),
            said: own,
            own: self.own.clone(),
            names: self.names,
        };
        Some(out)
    }
}

/// The records that follow record `id`, however far, as `follows` has them in order.
fn after<'a>(id: &str, follows: &'a [(String, String)]) -> std::collections::HashSet<&'a str> {
    let mut out = std::collections::HashSet::new();
    for (record, parent) in follows {
        if parent == id || out.contains(parent.as_str()) {
            out.insert(record.as_str());
        }
    }
    out
}

/// Splits new lines where the text the transcript ends with starts: the agent's last output,
/// when it ends in text, may be the final reply, which comes from `Stop`. What a process at
/// the Mac wrote meanwhile isn't the turn's ([`Since`] tells of it).
fn split_tail(offset: u64, mut records: Vec<Record>, file: Option<Known>) -> TailFound {
    let end = records.last().map_or(offset, |r| r.end);
    let end_mark = records.last().map(|r| r.mark.clone());
    for r in records.iter_mut().filter(|r| r.from_mac) {
        r.texts.clear();
        r.model = false;
    }
    let last_model = records.iter().rposition(|r| r.model);
    let hold_from =
        last_model.filter(|i| records[*i].ends_in_text && !records[*i].texts.is_empty());
    let (settled, held) = match hold_from {
        Some(i) => records.split_at(i),
        None => (records.as_slice(), &[][..]),
    };
    let (settled_end, settled_mark) = match hold_from {
        Some(0) => (offset, None),
        Some(i) => (records[i - 1].end, Some(records[i - 1].mark.clone())),
        None => (end, end_mark.clone()),
    };
    TailFound::New {
        texts: settled.iter().flat_map(|r| r.texts.clone()).collect(),
        settled: settled_end,
        settled_mark,
        held: held.iter().flat_map(|r| r.texts.clone()).collect(),
        end,
        end_mark,
        file,
    }
}

/// Most exchanges a catch-up shows: the ones before are left out, and a notice says so.
pub const CATCH_UP_EXCHANGES: usize = 20;

/// Most of a transcript a catch-up reads, back from its end.
const CATCH_UP_WINDOW: u64 = 4 * 1024 * 1024;

/// Most of a rollout read on at once while another Codex's turn is followed.
const FOLLOW_WINDOW: u64 = 32 * 1024 * 1024;

/// How many tool calls of the turn the Mac had last are shown.
const AT_MAC_CALLS: usize = 100;

/// Most of a transcript read, back from its end, as a conversation open at the Mac is opened to be
/// read: a turn that works for long writes much more than it says.
const AT_MAC_WINDOW: u64 = 16 * 1024 * 1024;
/// Most texts shown of a turn there whose prompt is before that.
const AT_MAC_TEXTS: usize = 40;

/// How much of a transcript's start is looked at for whose conversation it is.
const OWNER_WINDOW: u64 = 1024 * 1024;

/// A read of what a conversation's transcript has that wasn't mirrored, made as the daemon
/// opens the conversation again (docs/spec/02-agent-adapters.md#mirroring).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatchUpWant {
    pub path: String,
    /// The agent's id of the conversation: the file must be its transcript.
    pub conversation: String,
    /// Where mirroring stopped, and the mark of that place (`None`: not known); `None` to
    /// read from the start.
    pub from: Option<(u64, Option<String>)>,
    /// The session's transcript and offset as the want was made: a read that comes back to
    /// others is dropped.
    pub seen: (Option<String>, u64),
    /// `from` is inside a reply at the Mac whose prompt was mirrored: what follows it, up to
    /// the next prompt, is the rest of that reply.
    pub continues: bool,
    /// Codex: another Codex runs the thread, and the session follows it by its rollout alone. A
    /// turn still open is read as far as it is written, but for a last text that may be its
    /// reply; else reading stops before such a turn.
    pub follow: bool,
    /// Where the file is, when it was moved from `path` (Codex's archive) and may come back.
    pub moved_to: Option<String>,
    /// With `follow`: the other Codex has let go of the thread, so nothing more comes of the turn
    /// that was followed.
    pub over: bool,
    /// With `over`: nothing has the thread any more, so a turn left open is over too, and is shown
    /// as far as it was written. Else it may be one the resident app-server runs, which is caught
    /// up as the daemon opens the thread.
    pub left: bool,
    /// Claude Code: something at the Mac has the conversation, which was just opened to be read
    /// (`Engine::at_mac_unread`).
    pub at_mac: bool,
}

/// A prompt and the assistant text that answered it, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exchange {
    pub prompt: String,
    pub texts: Vec<String>,
    /// The last text says why the turn failed: it is no reply.
    pub failed: bool,
}

/// What a [`CatchUpWant`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaughtUp {
    /// Not there, not a regular file, or not the conversation's transcript (as far as can
    /// be told): nothing is shown, and the cursor stays.
    Refused,
    /// The exchanges written since, the last [`CATCH_UP_EXCHANGES`] of them. `left_out`:
    /// how many before those were left out; `cut`: more before the window read was left out
    /// too, uncounted. `end`: where mirroring goes on, the end of a complete line before
    /// any turn still open (Codex), at `mark`. `lost`: the offset was no longer the place
    /// mirroring stopped (the file rewritten), so nothing was shown and mirroring goes on
    /// from the file's last complete line. `ended`: Codex, the last turns read that ended
    /// (their ids): what is still heard of them live is past. `rest`: with `continues`, the
    /// texts before the first prompt, the rest of a reply whose prompt was shown.
    Read {
        rest: Vec<String>,
        /// The last of them says why the turn failed (as in [`Exchange`]).
        rest_failed: bool,
        exchanges: Vec<Exchange>,
        left_out: usize,
        cut: bool,
        lost: bool,
        ended: Vec<String>,
        end: u64,
        mark: String,
        /// With `follow`: how many of the last exchanges are of a turn still open, `rest` counted
        /// as the one before them.
        open: usize,
        /// Read at the Mac: the tools called in the last exchange (or in `rest`, with none),
        /// and what they gave, each with how many texts come before it.
        tools: Vec<(usize, MacItem)>,
    },
}

impl CatchUpWant {
    /// Blocking file I/O: call it off the engine lock.
    pub fn read(&self) -> CaughtUp {
        catch_up(self).unwrap_or(CaughtUp::Refused)
    }
}

fn catch_up(want: &CatchUpWant) -> Option<CaughtUp> {
    let mut f = open(want.moved_to.as_deref().unwrap_or(&want.path))?;
    let meta = f.metadata().ok()?;
    if !belongs(&mut f, &want.conversation) {
        return None;
    }
    let len = meta.len();
    // From where mirroring stopped, if that is still the place it was; from the start for
    // a conversation the session never mirrored.
    let (start, lost) = match &want.from {
        None => (0, false),
        Some((offset, mark)) => match at_mark(&mut f, &meta, *offset, mark.as_deref()) {
            Some(_) => (*offset, false),
            None => (0, true),
        },
    };
    // What a turn being followed wrote since the last look isn't left out for its size.
    let window = if want.follow && want.from.is_some() {
        FOLLOW_WINDOW
    } else if want.at_mac {
        AT_MAC_WINDOW
    } else {
        CATCH_UP_WINDOW
    };
    let cut = len - start > window;
    let begin = if cut { len - window } else { start };
    let from = begin.saturating_sub(MARK_BYTES);
    f.seek(SeekFrom::Start(from)).ok()?;
    let mut buf = Vec::new();
    (&mut f).take(len - from).read_to_end(&mut buf).ok()?;
    // Cut short since: what was there is gone.
    if (buf.len() as u64) < len - from {
        return None;
    }
    let mut at = (begin - from) as usize;
    // A window that starts within a line starts after it.
    if cut || lost {
        at = buf[at..]
            .iter()
            .position(|b| *b == b'\n')
            .map_or(buf.len(), |i| at + i + 1);
    }
    let mut end = from + at as u64;
    let mut mark = mark_of(&meta, &buf[..at]);
    let mut exchanges: Vec<Exchange> = Vec::new();
    // What comes before the first prompt ends a turn shown already: the rest of a reply whose
    // prompt was shown is shown (`continues`, from where mirroring stopped), others aren't.
    // A launch's check turn (its prompt marked) isn't shown either.
    let mut skipping = true;
    // Followed, a turn whose start is before the window has at least what it wrote since.
    let mut in_rest = !lost
        && if cut {
            want.follow || want.at_mac
        } else {
            want.continues
        };
    let mut rest: Vec<String> = Vec::new();
    let mut rest_failed = false;
    let mut tools: Vec<(usize, MacItem)> = Vec::new();
    // Codex: a turn that started and hasn't ended, from where (its start, and the place
    // and exchanges there). It is followed as it runs, not caught up.
    let mut open_turn: Option<(u64, String, usize)> = None;
    // Following: whether the place read is inside a turn, and the last text there that nothing
    // of the agent's follows: where it is, and how many texts were there before it.
    let mut in_turn = in_rest;
    // How many exchanges came before that turn, and whether it has said nothing yet.
    let mut turn_from: Option<usize> = None;
    let mut fresh = false;
    let mut last_text: Option<(u64, String, usize)> = None;
    let mut ended: Vec<String> = Vec::new();
    while let Some(nl) = buf[at..].iter().position(|b| *b == b'\n') {
        let line_start = from + at as u64;
        let line_mark = mark_of(&meta, &buf[..at]);
        let line = &buf[at..at + nl];
        at += nl + 1;
        end = from + at as u64;
        mark = mark_of(&meta, &buf[..at]);
        let r = Record::parse(line, line_start, end, String::new());
        if r.turn_starts {
            open_turn = Some((line_start, line_mark.clone(), exchanges.len()));
            in_turn = true;
            turn_from = Some(exchanges.len());
            fresh = want.follow;
            in_rest &= !want.follow;
        }
        if r.turn_ends {
            open_turn = None;
            in_turn = false;
            if let Some(id) = r.turn_id.clone() {
                if ended.len() == ENDED_KEPT {
                    ended.remove(0);
                }
                ended.push(id);
            }
        }
        // Lost: nothing is shown, but a turn still open is still followed as it runs.
        if lost || !r.shown {
            continue;
        }
        if r.model || r.prompt.is_some() {
            last_text = None;
        }
        // A turn with no prompt to show (an image alone, or one Codex began by itself).
        if fresh && r.prompt.is_none() && !r.texts.is_empty() {
            (fresh, skipping) = (false, false);
            exchanges.push(Exchange {
                prompt: String::new(),
                texts: Vec::new(),
                failed: false,
            });
        }
        if want.follow && !r.texts.is_empty() && (in_rest || !skipping) {
            let before = match exchanges.last() {
                Some(x) if !in_rest => x.texts.len(),
                _ => rest.len(),
            };
            last_text = Some((line_start, line_mark, before));
        }
        let calls = if want.at_mac && r.shown {
            r.tools
        } else {
            Vec::new()
        };
        if r.prompt.is_some() {
            tools.clear();
        }
        if let Some(prompt) = r.prompt {
            (in_rest, fresh) = (false, false);
            skipping = crate::launch::is_marked(prompt.trim_start());
            if !skipping {
                exchanges.push(Exchange {
                    prompt,
                    texts: Vec::new(),
                    failed: false,
                });
            }
        } else if r.texts.is_empty() {
            // What is written after a text doesn't change what the text is.
        } else if in_rest {
            rest_failed = r.failure;
            rest.extend(r.texts);
        } else if !skipping && let Some(x) = exchanges.last_mut() {
            x.failed = r.failure;
            x.texts.extend(r.texts);
        }
        if in_rest || !skipping {
            let texts = match exchanges.last() {
                Some(x) if !in_rest => x.texts.len(),
                _ => rest.len(),
            };
            tools.extend(calls.into_iter().map(|c| (texts, c)));
        }
    }
    let mut open = 0;
    match open_turn {
        // Its prompt isn't written yet, or it isn't followed here: it is read from its start.
        Some((at, at_mark, before))
            if !want.follow || (want.over && !want.left) || exchanges.len() == before =>
        {
            exchanges.truncate(before);
            end = at;
            mark = at_mark;
        }
        _ if want.follow && in_turn && !lost && !want.over => {
            // One begun before the place read from has `rest` too.
            open = turn_from.map_or(exchanges.len() + 1, |from| exchanges.len() - from);
            // Told once it is known whether it is the turn's reply.
            if let Some((at, at_mark, before)) = last_text {
                let texts = match exchanges.last_mut() {
                    Some(x) if !in_rest => &mut x.texts,
                    _ => &mut rest,
                };
                texts.truncate(before);
                end = at;
                mark = at_mark;
            }
        }
        _ => {}
    }
    if want.at_mac && cut {
        // The end of a turn whose prompt wasn't read, unless enough was said after it.
        if exchanges.len() < CATCH_UP_EXCHANGES {
            let gone = rest.len().saturating_sub(AT_MAC_TEXTS);
            rest.drain(..gone);
            if exchanges.is_empty() {
                for (at, _) in &mut tools {
                    *at = at.saturating_sub(gone);
                }
            }
        } else {
            rest.clear();
        }
    }
    // The latest calls, with what they gave.
    let calls = |t: &(usize, MacItem)| match &t.1 {
        MacItem::Call { id, .. } => Some(id.clone()),
        _ => None,
    };
    let all: Vec<String> = tools.iter().filter_map(calls).collect();
    let left: std::collections::HashSet<&String> = all[..all.len().saturating_sub(AT_MAC_CALLS)]
        .iter()
        .collect();
    tools.retain(|(_, t)| match t {
        MacItem::Call { id, .. } | MacItem::Result { id, .. } => !left.contains(id),
        _ => true,
    });
    let left_out = exchanges.len().saturating_sub(CATCH_UP_EXCHANGES);
    exchanges.drain(..left_out);
    Some(CaughtUp::Read {
        rest,
        rest_failed,
        exchanges,
        left_out,
        cut: cut && !lost,
        lost,
        ended,
        end,
        mark,
        open,
        tools,
    })
}

/// How many of the turns a catch-up read that ended it names (`CaughtUp::Read::ended`).
const ENDED_KEPT: usize = 8;

/// Whether the transcript open as `f` is conversation `id`'s: Claude Code names it in its
/// records (`sessionId`), Codex in the rollout's first line (`session_meta`). Neither found
/// near the start: it can't be told, and it isn't taken to be.
fn belongs(f: &mut std::fs::File, id: &str) -> bool {
    let mut buf = Vec::new();
    if f.seek(SeekFrom::Start(0)).is_err()
        || (&mut *f).take(OWNER_WINDOW).read_to_end(&mut buf).is_err()
    {
        return false;
    }
    // Only complete lines: one cut off by the window is left out.
    let end = buf.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    for (i, line) in buf[..end].split(|b| *b == b'\n').enumerate() {
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if i == 0 && v.get("type").and_then(Value::as_str) == Some("session_meta") {
            return v.pointer("/payload/id").and_then(Value::as_str) == Some(id);
        }
        // Claude Code: the first record that names a session names the file's.
        if let Some(sid) = v.get("sessionId").and_then(Value::as_str) {
            return sid == id;
        }
    }
    false
}

/// Claude Code's records that aren't the conversation as its user saw it: what it adds to
/// the prompt (`isMeta`), a subagent's (`isSidechain`), a compaction's summary.
fn shown_record(v: &Value) -> bool {
    ["isMeta", "isSidechain", "isCompactSummary"]
        .iter()
        .all(|k| v.get(*k).and_then(Value::as_bool) != Some(true))
}

/// The prompt the user typed, if the record is one: not a tool's result, an interruption,
/// or what the agent adds (Codex's `AGENTS.md` instructions; the wrappers `user_text`
/// skips).
fn prompt_of(v: &Value) -> Option<String> {
    if let Some(Value::Array(blocks)) = content_of(v)
        && blocks
            .iter()
            .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
    {
        return None;
    }
    let t = user_text(v)?;
    let s = t.trim_start();
    (!s.starts_with("[Request interrupted") && !s.starts_with("# AGENTS.md instructions"))
        .then_some(t)
}

fn content_of(v: &Value) -> Option<&Value> {
    v.get("message").and_then(|m| m.get("content"))
}

/// Claude Code writes "No response requested." itself, in the name of no model, where a turn
/// ended with nothing said: nobody said it.
fn filler(v: &Value) -> bool {
    v.pointer("/message/model").and_then(Value::as_str) == Some("<synthetic>")
        && v.pointer("/message/content/0/text").and_then(Value::as_str)
            == Some("No response requested.")
}

/// Claude: `{"type":"assistant","message":{"content":[{"type":"text","text":...}]}}`.
/// Codex rollout: `{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":...}]}}`.
/// Each as written (masks see the text whole); only blank ones are left out.
fn assistant_texts(v: &Value) -> Vec<String> {
    if filler(v) {
        return Vec::new();
    }
    let blocks = if v.get("type").and_then(Value::as_str) == Some("assistant") {
        content_of(v)
    } else if v.get("type").and_then(Value::as_str) == Some("response_item")
        && v.pointer("/payload/role").and_then(Value::as_str) == Some("assistant")
    {
        v.pointer("/payload/content")
    } else {
        None
    };
    let Some(Value::Array(blocks)) = blocks else {
        return Vec::new();
    };
    blocks
        .iter()
        .filter(|b| {
            matches!(
                b.get("type").and_then(Value::as_str),
                Some("text" | "output_text")
            )
        })
        .filter_map(|b| b.get("text").and_then(Value::as_str))
        .filter(|t| !t.trim().is_empty())
        .map(str::to_owned)
        .collect()
}

/// The agent's own output: Claude's `assistant` records (text, tool calls, thinking), and
/// Codex's messages, reasoning and tool calls. Tool results, the user's input and Codex's
/// `event_msg` records aren't.
fn is_model_output(v: &Value) -> bool {
    match v.get("type").and_then(Value::as_str) {
        Some("assistant") => true,
        Some("response_item") => match v.pointer("/payload/type").and_then(Value::as_str) {
            Some("message") => {
                v.pointer("/payload/role").and_then(Value::as_str) == Some("assistant")
            }
            Some(
                "reasoning" | "function_call" | "custom_tool_call" | "local_shell_call"
                | "web_search_call",
            ) => true,
            _ => false,
        },
        _ => false,
    }
}

/// Whether the last content block of the agent's output is text.
fn ends_in_text(v: &Value) -> bool {
    let blocks = match v.get("type").and_then(Value::as_str) {
        Some("assistant") => content_of(v),
        Some("response_item") => v.pointer("/payload/content"),
        _ => None,
    };
    let Some(Value::Array(blocks)) = blocks else {
        return false;
    };
    blocks.last().is_some_and(|b| {
        matches!(
            b.get("type").and_then(Value::as_str),
            Some("text" | "output_text")
        )
    })
}

/// The tags of what the agents put in the user's place that the user didn't type: Claude
/// Code's command wrappers, command output, notifications and reminders; Codex's context.
const WRAPPERS: &[&str] = &[
    "command-name",
    "command-message",
    "command-args",
    "local-command-stdout",
    "local-command-stderr",
    "local-command-caveat",
    "bash-input",
    "bash-stdout",
    "bash-stderr",
    "task-notification",
    "system-reminder",
    "user-prompt-submit-hook",
    "environment_context",
    "user_instructions",
    "user_shell_command",
    "turn_aborted",
];

/// Whether `text`, a user message of an agent's, is one the user wrote: not a wrapper of the
/// agent's own, nor a prompt of denrei's that only confirms a launch.
pub fn is_prompt(text: &str) -> bool {
    !text.trim().is_empty() && !is_wrapper(text) && !crate::launch::is_marked(text)
}

/// Whether `text` starts with one of [`WRAPPERS`].
fn is_wrapper(text: &str) -> bool {
    let Some(rest) = text.strip_prefix('<') else {
        return false;
    };
    let tag = rest
        .split(|c: char| c == '>' || c.is_whitespace())
        .next()
        .unwrap_or("");
    WRAPPERS.contains(&tag)
}

/// The user's text of a record, as written: Claude's `user` record (its text, or its first
/// text block), Codex's user message. Not a wrapper of the agent's own.
fn user_text(v: &Value) -> Option<String> {
    let text = match v.get("type").and_then(Value::as_str) {
        Some("user") => match content_of(v)? {
            Value::String(s) => Some(s.clone()),
            Value::Array(blocks) => blocks
                .iter()
                .find(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .and_then(|b| b.get("text").and_then(Value::as_str))
                .map(str::to_owned),
            _ => None,
        },
        Some("response_item")
            if v.pointer("/payload/role").and_then(Value::as_str) == Some("user") =>
        {
            v.pointer("/payload/content")?
                .as_array()?
                .iter()
                .find_map(|b| b.get("text").and_then(Value::as_str))
                .map(str::to_owned)
        }
        _ => None,
    }?;
    let t = text.trim();
    (!t.is_empty() && !is_wrapper(t)).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const ID: &str = "b3372839-fda9-47d8-b7f2-3e6aa5b5761c";

    fn user(text: &str) -> String {
        json_line(serde_json::json!({
            "type": "user", "sessionId": ID, "message": {"content": text}
        }))
    }

    fn said(text: &str, stop: &str) -> String {
        json_line(serde_json::json!({
            "type": "assistant", "sessionId": ID,
            "message": {"content": [{"type": "text", "text": text}], "stop_reason": stop}
        }))
    }

    fn json_line(v: Value) -> String {
        format!("{v}\n")
    }

    fn write(p: &std::path::Path, lines: &[String]) {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .unwrap();
        for l in lines {
            f.write_all(l.as_bytes()).unwrap();
        }
    }

    /// The mark of `offset` in `path`, as a read that stopped there gives it.
    fn mark_at(path: &str, offset: u64) -> String {
        let mut f = open(path).unwrap();
        let meta = f.metadata().unwrap();
        let mut before = Vec::new();
        let from = offset.saturating_sub(MARK_BYTES);
        f.seek(SeekFrom::Start(from)).unwrap();
        (&mut f)
            .take(offset - from)
            .read_to_end(&mut before)
            .unwrap();
        mark_of(&meta, &before)
    }

    #[test]
    fn reads_only_new_complete_lines() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let path = p.to_str().unwrap();
        let mut f = std::fs::File::create(&p).unwrap();
        writeln!(f, r#"{{"type":"user","message":{{"content":"fix it"}}}}"#).unwrap();
        let start = len(path);
        writeln!(f, r#"{{"type":"assistant","message":{{"content":[{{"type":"text","text":"Looking."}},{{"type":"tool_use"}}]}}}}"#).unwrap();
        write!(f, r#"{{"type":"assistant","#).unwrap();
        let (texts, off) = read_new_assistant_texts(path, start);
        assert_eq!(texts, vec!["Looking."]);
        let (again, _) = read_new_assistant_texts(path, off);
        assert!(again.is_empty());
    }

    /// A record of something said, by the process `by` started, after `parent`.
    fn by(by: &str, id: &str, parent: Option<&str>, kind: &str) -> String {
        json_line(serde_json::json!({
            "type": kind, "uuid": id, "parentUuid": parent, "entrypoint": by, "sessionId": ID,
            "message": {"content": [{"type": "text", "text": id}], "stop_reason": "end_turn"}
        }))
    }

    #[test]
    fn what_the_mac_said_since_is_told_from_what_the_daemon_did() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let path = p.to_str().unwrap();
        let mut known = Knows::all_of(Some(path));
        assert_eq!(known.since(path), Some(Since::default()));
        let longer = Knows {
            end: 9,
            ..Knows::default()
        };
        assert_eq!(longer.since(path), None);
        let mut look = |lines: &[String]| {
            write(&p, lines);
            let s = known.since(path).unwrap();
            assert_eq!(s.known.end, len(path));
            known = s.known;
            let items = s.items.len();
            (s.mac, s.split, items)
        };
        let own = |id, parent, kind| by("sdk-cli", id, parent, kind);
        let app = |id, parent, kind| by("claude-desktop", id, parent, kind);
        // The daemon's own turn.
        let turn = [own("u1", None, "user"), own("a1", Some("u1"), "assistant")];
        assert_eq!(look(&turn), (false, false, 0));
        // What the agents add follows it, but isn't said.
        let added = json_line(serde_json::json!({"type": "system", "uuid": "s1",
            "parentUuid": "a1", "entrypoint": "sdk-cli"}));
        assert_eq!(look(&[added]), (false, false, 0));
        // The app went on from it, then the daemon's next process from that.
        assert_eq!(
            look(&[
                app("u2", Some("s1"), "user"),
                app("a2", Some("u2"), "assistant"),
                own("u3", Some("a2"), "user"),
                own("a3", Some("u3"), "assistant"),
            ]),
            (true, false, 2)
        );
        // Both went on from the same place.
        let u4 = own("u4", Some("a3"), "user");
        let u5 = app("u5", Some("a3"), "user");
        assert_eq!(
            look(&[u4, u5, own("a4", Some("u4"), "assistant")]),
            (true, true, 1)
        );
        // After a compaction, whose first record names what it follows.
        let compact = json_line(serde_json::json!({"type": "system", "uuid": "c",
            "parentUuid": null, "logicalParentUuid": "a6"}));
        assert_eq!(
            look(&[
                own("u6", Some("a4"), "user"),
                own("a6", Some("u6"), "assistant"),
                compact,
                app("u7", Some("c"), "user"),
            ]),
            (true, false, 1)
        );
        // The app went on without the daemon's last turn, told of at an earlier look.
        let turn = [
            own("u8", Some("u7"), "user"),
            own("a8", Some("u8"), "assistant"),
        ];
        assert_eq!(look(&turn), (false, false, 0));
        assert_eq!(look(&[app("u9", Some("u7"), "user")]), (true, true, 1));
        // A subagent's words, and lines of no one's, are nothing said.
        let mut side: Value = serde_json::from_str(&app("s", None, "assistant")).unwrap();
        side["isSidechain"] = true.into();
        let meta = json_line(serde_json::json!({"type": "last-prompt"}));
        assert_eq!(look(&[json_line(side), meta]), (false, false, 0));
    }

    fn read_all(path: &str) -> Vec<Record> {
        match read_records(path, 0, None, None, None) {
            Records::Read(records, ..) => records,
            _ => panic!("not read"),
        }
    }

    #[test]
    fn the_macs_words_arent_the_turns() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let path = p.to_str().unwrap();
        write(
            &p,
            &[
                by("sdk-cli", "mine", None, "assistant"),
                by("claude-desktop", "theirs", None, "assistant"),
            ],
        );
        let TailFound::New { held, .. } = split_tail(0, read_all(path), None) else {
            panic!("not new");
        };
        assert_eq!(held, ["mine"]);
        let want = Want {
            path: path.into(),
            offset: 0,
            mark: None,
        };
        let Reading { lines, .. } = want.read();
        let texts: Vec<String> = lines.into_iter().flat_map(|(_, t)| t).collect();
        assert_eq!(texts, ["mine"]);
    }

    #[test]
    fn a_read_from_a_place_that_is_no_longer_there_goes_on_from_the_last_complete_line() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let path = p.to_str().unwrap();
        write(&p, &[user("one"), said("a", "end_turn")]);
        let at = len(path);
        let mark = mark_at(path, at);
        write(&p, &[said("b", "end_turn")]);
        let end = len(path);
        // Read on from a place that is still there.
        let want = |offset, mark: Option<String>| Want {
            path: path.to_owned(),
            offset,
            mark,
        };
        let Reading { lines, end: e, .. } = want(at, Some(mark.clone())).read();
        assert_eq!((lines.len(), e), (1, end));
        // Rewritten in place, to the same length and more, a line ending where one did: the
        // bytes before the offset aren't those it followed.
        let text = std::fs::read_to_string(&p)
            .unwrap()
            .replace(ID, "00000000-0000-0000-0000-000000000000");
        std::fs::OpenOptions::new()
            .write(true)
            .open(&p)
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
        write!(
            std::fs::OpenOptions::new().append(true).open(&p).unwrap(),
            "{{\"type\":"
        )
        .unwrap();
        let Reading { lines, end: e, .. } = want(at, Some(mark)).read();
        assert!(lines.is_empty());
        assert_eq!(e, end, "the last complete line, not the line being written");
        // Read from the end: there, never inside the line being written.
        let Reading { lines, end: e, .. } = want(FROM_THE_END, None).read();
        assert_eq!((lines.len(), e), (0, end));
    }

    fn exchanges(read: &CaughtUp) -> Vec<(String, Vec<String>)> {
        match read {
            CaughtUp::Read { exchanges, .. } => exchanges
                .iter()
                .map(|x| (x.prompt.clone(), x.texts.clone()))
                .collect(),
            CaughtUp::Refused => panic!("refused"),
        }
    }

    fn want(path: &str, from: Option<(u64, Option<String>)>) -> CatchUpWant {
        CatchUpWant {
            path: path.to_owned(),
            conversation: ID.to_owned(),
            from,
            seen: (Some(path.to_owned()), 0),
            continues: false,
            follow: false,
            moved_to: None,
            over: false,
            left: false,
            at_mac: false,
        }
    }

    #[test]
    fn a_catch_up_reads_on_from_where_mirroring_stopped_in_the_same_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let path = p.to_str().unwrap();
        write(&p, &[user("before"), said("old", "end_turn")]);
        let at = len(path);
        let mark = mark_at(path, at);
        // The end of the turn shown already, then two exchanges, a launch's check turn
        // between them, and a line still being written.
        write(
            &p,
            &[
                said("tail", "end_turn"),
                user("one"),
                said("a", "end_turn"),
                user("[denrei abcdefghijklmnopqrstuv] check"),
                said("checked", "end_turn"),
                user("two"),
                said("b", "end_turn"),
            ],
        );
        let end = len(path);
        write(&p, &["{\"type\":\"assistant\",".to_owned()]);
        let read = want(path, Some((at, Some(mark.clone())))).read();
        assert_eq!(
            exchanges(&read),
            [
                ("one".to_owned(), vec!["a".to_owned()]),
                ("two".to_owned(), vec!["b".to_owned()])
            ]
        );
        assert!(
            matches!(&read, CaughtUp::Read { end: e, mark: m, left_out: 0, cut: false, lost: false, .. }
                if *e == end && *m == mark_at(path, end))
        );
        // A place that isn't the one mirroring stopped at (not the end of a line, another
        // file, other bytes before it, past the end): nothing is shown, and mirroring goes
        // on from the last complete line.
        let other = format!("{}:0000000000000000", mark.rsplit_once(':').unwrap().0);
        for from in [
            Some((at - 1, None)),
            Some((at, Some("1:1".to_owned()))),
            Some((at, Some(other))),
            Some((end + 9, None)),
        ] {
            let read = want(path, from.clone()).read();
            assert!(
                matches!(&read, CaughtUp::Read { exchanges, lost: true, end: e, .. }
                    if exchanges.is_empty() && *e == end),
                "{from:?}: {read:?}"
            );
        }
        // Never mirrored: from the start.
        assert_eq!(exchanges(&want(path, None).read())[0].0, "before");
        // The end of a line, the file not known: from there.
        assert_eq!(exchanges(&want(path, Some((at, None))).read())[0].0, "one");
        assert_eq!(want("/nonexistent/t.jsonl", None).read(), CaughtUp::Refused);
    }

    #[test]
    fn a_catch_up_reads_only_the_conversations_own_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let path = p.to_str().unwrap();
        write(&p, &[user("mine"), said("yes", "end_turn")]);
        assert_eq!(exchanges(&want(path, None).read())[0].0, "mine");
        // Named by the first record that names a session, however it is spaced, after
        // records that name none.
        let spaced = dir.path().join("spaced.jsonl");
        std::fs::write(
            &spaced,
            format!(
                "{{\"type\": \"file-history-snapshot\", \"snapshot\": {{}}}}\n{{\"type\": \"user\", \"sessionId\": \"{ID}\", \"message\": {{\"content\": \"spaced\"}}}}\n"
            ),
        )
        .unwrap();
        assert_eq!(
            exchanges(&want(spaced.to_str().unwrap(), None).read())[0].0,
            "spaced"
        );
        // Another conversation's transcript, one that names none, a link to this one.
        let other = dir.path().join("other.jsonl");
        std::fs::write(&other, user("theirs").replace(ID, "another")).unwrap();
        let unnamed = dir.path().join("unnamed.jsonl");
        std::fs::write(
            &unnamed,
            "{\"type\":\"user\",\"message\":{\"content\":\"who\"}}\n",
        )
        .unwrap();
        let link = dir.path().join("link.jsonl");
        std::os::unix::fs::symlink(&p, &link).unwrap();
        for p in [&other, &unnamed, &link] {
            assert_eq!(
                want(p.to_str().unwrap(), None).read(),
                CaughtUp::Refused,
                "{p:?}"
            );
        }
        // Codex names it in the rollout's first line.
        let rollout = dir.path().join("rollout.jsonl");
        let meta = |id: &str| {
            json_line(serde_json::json!({"type": "session_meta", "payload": {"id": id}}))
        };
        let codex_user = json_line(serde_json::json!({"type": "response_item",
            "payload": {"type": "message", "role": "user",
                "content": [{"type": "input_text", "text": "hello"}]}}));
        std::fs::write(&rollout, format!("{}{codex_user}", meta(ID))).unwrap();
        let r = rollout.to_str().unwrap();
        assert_eq!(exchanges(&want(r, None).read())[0].0, "hello");
        std::fs::write(&rollout, format!("{}{codex_user}", meta("another"))).unwrap();
        assert_eq!(want(r, None).read(), CaughtUp::Refused);
    }

    #[test]
    fn a_catch_up_stops_before_a_codex_turn_still_open() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("rollout.jsonl");
        let path = p.to_str().unwrap();
        let event = |kind: &str, turn: &str| {
            json_line(
                serde_json::json!({"type": "event_msg", "payload": {"type": kind, "turn_id": turn}}),
            )
        };
        let message = |role: &str, kind: &str, text: &str| {
            json_line(serde_json::json!({"type": "response_item",
                "payload": {"type": "message", "role": role,
                    "content": [{"type": kind, "text": text}]}}))
        };
        write(
            &p,
            &[
                json_line(serde_json::json!({"type": "session_meta", "payload": {"id": ID}})),
                event("task_started", "t1"),
                message("user", "input_text", "first"),
                message("assistant", "output_text", "done"),
                event("task_complete", "t1"),
            ],
        );
        let open_at = len(path);
        write(
            &p,
            &[
                event("task_started", "t2"),
                message("user", "input_text", "second"),
                message("assistant", "output_text", "working"),
            ],
        );
        let read = want(path, None).read();
        assert_eq!(
            exchanges(&read),
            [("first".to_owned(), vec!["done".to_owned()])]
        );
        // What the open turn wrote is left to be followed as it runs.
        assert!(matches!(&read, CaughtUp::Read { end, mark, ended, .. }
            if *end == open_at && *mark == mark_at(path, open_at) && *ended == ["t1"]));
        // Once it has ended, it is caught up.
        write(&p, &[event("task_complete", "t2")]);
        let read = want(path, None).read();
        assert_eq!(exchanges(&read).len(), 2);
        assert!(matches!(&read, CaughtUp::Read { end, ended, .. }
            if *end == len(path) && *ended == ["t1", "t2"]));
    }

    #[test]
    fn a_turn_too_long_to_read_from_its_start_shows_what_came_since() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("rollout.jsonl");
        let path = p.to_str().unwrap();
        let item = |role: &str, kind: &str, text: &str| {
            json_line(serde_json::json!({"type": "response_item",
                "payload": {"type": "message", "role": role,
                    "content": [{"type": kind, "text": text}]}}))
        };
        let event = |kind: &str| {
            json_line(
                serde_json::json!({"type": "event_msg", "payload": {"type": kind, "turn_id": "t"}}),
            )
        };
        let output = json_line(serde_json::json!({"type": "response_item",
            "payload": {"type": "function_call_output", "call_id": "c",
                "output": "x".repeat(CATCH_UP_WINDOW as usize)}}));
        write(
            &p,
            &[
                json_line(serde_json::json!({"type": "session_meta", "payload": {"id": ID}})),
                event("task_started"),
                item("user", "input_text", "read it all"),
                output,
                item("assistant", "output_text", "read"),
                event("task_complete"),
            ],
        );
        let read = CatchUpWant {
            follow: true,
            ..want(path, None)
        }
        .read();
        assert!(
            matches!(&read, CaughtUp::Read { rest, cut: true, open: 0, .. } if *rest == ["read"]),
            "{read:?}"
        );
    }

    #[test]
    fn a_turn_an_app_was_ended_in_is_shown_as_far_as_it_was_written() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("rollout.jsonl");
        let path = p.to_str().unwrap();
        let event = |kind: &str, turn: &str| {
            json_line(
                serde_json::json!({"type": "event_msg", "payload": {"type": kind, "turn_id": turn}}),
            )
        };
        let message = |role: &str, kind: &str, text: &str| {
            json_line(serde_json::json!({"type": "response_item",
                "payload": {"type": "message", "role": role,
                    "content": [{"type": kind, "text": text}]}}))
        };
        write(
            &p,
            &[json_line(
                serde_json::json!({"type": "session_meta", "payload": {"id": ID}}),
            )],
        );
        let from = Some((len(path), Some(mark_at(path, len(path)))));
        let begun = len(path);
        write(
            &p,
            &[
                event("task_started", "t1"),
                message("user", "input_text", "fix it"),
                message("assistant", "output_text", "looking"),
                message("assistant", "output_text", "found"),
            ],
        );
        // Cut off in the middle of a record.
        let whole = len(path);
        write(&p, &["{\"type\":\"response_item\",\"pay".to_owned()]);
        let look = |from: &Option<(u64, Option<String>)>, left: bool| {
            CatchUpWant {
                follow: true,
                over: true,
                left,
                ..want(path, from.clone())
            }
            .read()
        };
        // Something else may have the thread, and run the turn: it is caught up later.
        assert!(
            matches!(look(&from, false), CaughtUp::Read { exchanges, end, .. }
                if exchanges.is_empty() && end == begun)
        );
        let CaughtUp::Read {
            exchanges: shown,
            end,
            mark,
            open: 0,
            ..
        } = look(&from, true)
        else {
            panic!("not read");
        };
        assert_eq!(shown.len(), 1);
        assert_eq!(
            (shown[0].prompt.as_str(), shown[0].texts.len()),
            ("fix it", 2)
        );
        assert_eq!(end, whole);
        // The next turn, whoever runs it, is read on from there, and nothing twice.
        write(&p, &["\n".to_owned(), event("task_started", "t2")]);
        write(&p, &[message("user", "input_text", "again")]);
        let next = Some((end, Some(mark)));
        assert!(
            matches!(look(&next, false), CaughtUp::Read { exchanges, .. }
            if exchanges.is_empty())
        );
        assert_eq!(
            exchanges(&look(&next, true)),
            [("again".to_owned(), vec![])]
        );
        // One with nothing of its own yet has nothing to show.
        write(&p, &[event("task_started", "t3")]);
        assert_eq!(exchanges(&look(&next, true)).len(), 1);
    }

    #[test]
    fn a_turn_another_codex_runs_is_read_as_it_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("rollout.jsonl");
        let path = p.to_str().unwrap();
        let event = |kind: &str, turn: &str| {
            json_line(
                serde_json::json!({"type": "event_msg", "payload": {"type": kind, "turn_id": turn}}),
            )
        };
        let message = |role: &str, kind: &str, text: &str| {
            json_line(serde_json::json!({"type": "response_item",
                "payload": {"type": "message", "role": role,
                    "content": [{"type": kind, "text": text}]}}))
        };
        let user = |text: &str| message("user", "input_text", text);
        let said = |text: &str| message("assistant", "output_text", text);
        let call = json_line(serde_json::json!({"type": "response_item",
            "payload": {"type": "function_call", "name": "shell", "arguments": "{}", "call_id": "c"}}));
        // Reads on from `at`: what is new, whether the turn is open, and where to go on.
        type At = Option<(u64, Option<String>)>;
        let read =
            |at: &mut At, open: &mut bool| {
                let got = CatchUpWant {
                    follow: true,
                    continues: *open,
                    ..want(path, at.clone())
                }
                .read();
                let CaughtUp::Read {
                    rest,
                    exchanges,
                    end,
                    mark,
                    open: still,
                    lost: false,
                    ..
                } = got
                else {
                    panic!("{got:?}");
                };
                *at = Some((end, Some(mark)));
                *open = still > 0;
                let all: Vec<String> =
                    rest.into_iter()
                        .chain(exchanges.into_iter().flat_map(|x| {
                            std::iter::once(format!("> {}", x.prompt)).chain(x.texts)
                        }))
                        .collect();
                all.join(" | ")
            };
        let (mut at, mut open) = (None, false);
        write(
            &p,
            &[
                json_line(serde_json::json!({"type": "session_meta", "payload": {"id": ID}})),
                event("task_started", "t1"),
                user("first"),
                said("done"),
                event("task_complete", "t1"),
                event("task_started", "t2"),
            ],
        );
        // A turn whose prompt isn't there yet is read from its start next.
        assert_eq!(read(&mut at, &mut open), "> first | done");
        assert!(!open);
        write(&p, &[user("second"), said("looking")]);
        // A text nothing follows may be the reply: it waits.
        assert_eq!(read(&mut at, &mut open), "> second");
        assert!(open);
        assert_eq!(read(&mut at, &mut open), "");
        write(&p, &[call, said("found it")]);
        assert_eq!(read(&mut at, &mut open), "looking");
        // Another prompt goes into the turn.
        write(&p, &[user("and the docs"), said("all done")]);
        assert_eq!(read(&mut at, &mut open), "found it | > and the docs");
        assert!(open);
        write(&p, &[event("task_complete", "t2")]);
        assert_eq!(read(&mut at, &mut open), "all done");
        assert!(!open);
        assert_eq!(at.unwrap().0, len(path));
    }

    #[test]
    fn prompts_are_kept_as_written_and_only_the_agents_own_wrappers_are_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let path = p.to_str().unwrap();
        write(
            &p,
            &[
                user("<task-notification>\n<task-id>x</task-id>\n</task-notification>"),
                user("<system-reminder>be brief</system-reminder>"),
                user("<command-name>/clear</command-name>"),
                user("  <b>bold</b> is it?  "),
                said("  yes  ", "end_turn"),
            ],
        );
        assert_eq!(
            exchanges(&want(path, None).read()),
            [(
                "  <b>bold</b> is it?  ".to_owned(),
                vec!["  yes  ".to_owned()]
            )]
        );
    }

    #[test]
    fn a_conversation_open_at_the_mac_is_read_as_prompts_and_replies() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let path = p.to_str().unwrap();
        write(&p, &[user("before")]);
        let at = len(path);
        write(
            &p,
            &[
                user("look"),
                said("Looking.", "tool_use"),
                json_line(serde_json::json!({"type": "user", "sessionId": ID,
                    "message": {"content": [{"type": "tool_result", "content": "ok"}]}})),
                said("Found it.", "end_turn"),
            ],
        );
        let end = len(path);
        write(&p, &["{\"type\":".to_owned()]);
        let mac = |offset: u64, mark: Option<String>, conversation: &str| {
            TailWant {
                path: path.to_owned(),
                offset,
                mark,
                known: None,
                turn: (0, 0),
                mac: true,
                conversation: Some(conversation.to_owned()),
            }
            .read()
        };
        let tail = mac(at, Some(mark_at(path, at)), ID);
        assert!(tail.mac);
        assert_eq!(
            tail.found,
            TailFound::Mac {
                model: None,
                items: vec![
                    MacItem::Prompt("look".to_owned()),
                    MacItem::Text {
                        text: "Looking.".to_owned(),
                        last: false,
                        failure: false
                    },
                    MacItem::Text {
                        text: "Found it.".to_owned(),
                        last: true,
                        failure: false
                    },
                ],
                end,
                mark: Some(mark_at(path, end)),
                whole: true,
            }
        );
        // With no place known to be the conversation's, the file must name it: another
        // conversation's transcript at that path isn't read.
        assert!(matches!(mac(0, None, ID).found, TailFound::Mac { .. }));
        assert_eq!(mac(0, None, "another").found, TailFound::Gone);
        assert_eq!(mac(at, None, "another").found, TailFound::Gone);
        // At a place it named, it is read on; rewritten, it is checked again before going on
        // from its end.
        assert!(matches!(
            mac(at, Some(mark_at(path, at)), "another").found,
            TailFound::Mac { .. }
        ));
        assert_eq!(mac(end + 100, None, "another").found, TailFound::Gone);
        assert_eq!(mac(end + 100, None, ID).found, TailFound::Rewritten(end));
    }

    #[test]
    fn a_catch_up_inside_a_reply_whose_prompt_was_shown_shows_the_rest_of_it() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let path = p.to_str().unwrap();
        write(&p, &[user("look")]);
        let at = len(path);
        write(
            &p,
            &[
                said("Looking.", "tool_use"),
                said("Found it.", "end_turn"),
                user("next"),
                said("Done.", "end_turn"),
            ],
        );
        let from = Some((at, Some(mark_at(path, at))));
        let read = |continues: bool| {
            let mut w = want(path, from.clone());
            w.continues = continues;
            w.read()
        };
        let CaughtUp::Read {
            rest, exchanges, ..
        } = read(true)
        else {
            panic!("refused");
        };
        assert_eq!(rest, ["Looking.", "Found it."]);
        assert_eq!(exchanges.len(), 1);
        assert_eq!(exchanges[0].prompt, "next");
        // Not inside one: what comes before the first prompt ends a turn shown already.
        let CaughtUp::Read { rest, .. } = read(false) else {
            panic!("refused");
        };
        assert!(rest.is_empty());
    }

    #[test]
    fn a_catch_up_tells_a_turn_that_failed() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let path = p.to_str().unwrap();
        let failure = json_line(serde_json::json!({
            "type": "assistant", "sessionId": ID, "isApiErrorMessage": true,
            "message": {"content": [{"type": "text", "text": "API Error: overloaded"}],
                "stop_reason": "stop_sequence"}
        }));
        let after = json_line(serde_json::json!({
            "type": "system", "sessionId": ID, "subtype": "info"
        }));
        write(&p, &[user("look")]);
        let at = len(path);
        write(
            &p,
            &[
                said("Looking.", "tool_use"),
                failure.clone(),
                after,
                user("again"),
                failure,
                user("and again"),
                said("Done.", "end_turn"),
            ],
        );
        let mut w = want(path, Some((at, Some(mark_at(path, at)))));
        w.continues = true;
        let CaughtUp::Read {
            rest,
            rest_failed,
            exchanges,
            ..
        } = w.read()
        else {
            panic!("refused");
        };
        assert_eq!(rest, ["Looking.", "API Error: overloaded"]);
        assert!(rest_failed);
        let failed: Vec<bool> = exchanges.iter().map(|x| x.failed).collect();
        assert_eq!(failed, [true, false]);
    }

    #[test]
    fn a_catch_up_reads_at_most_its_window_from_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let path = p.to_str().unwrap();
        let mut f = std::io::BufWriter::new(std::fs::File::create(&p).unwrap());
        let pad = "x".repeat(1000);
        let (mut i, mut written) = (0, 0);
        while written < CATCH_UP_WINDOW as usize + 100_000 {
            let line = user(&format!("q{i} {pad}"));
            f.write_all(line.as_bytes()).unwrap();
            written += line.len();
            i += 1;
        }
        drop(f);
        let read = want(path, None).read();
        let CaughtUp::Read {
            exchanges,
            left_out,
            cut,
            end,
            ..
        } = read
        else {
            panic!("refused");
        };
        assert!(cut);
        assert_eq!(exchanges.len(), CATCH_UP_EXCHANGES);
        assert!(left_out > 0);
        assert!(
            exchanges
                .last()
                .unwrap()
                .prompt
                .starts_with(&format!("q{} ", i - 1))
        );
        assert_eq!(end, len(path));
    }

    /// Opened to be read while a long turn runs at the Mac: its prompt is before what is read, and
    /// the end of what it said shows all the same.
    #[test]
    fn a_turn_longer_than_what_is_read_shows_its_last_words() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let id = "b3372839-fda9-47d8-b7f2-3e6aa5b5761c";
        let line = |v: Value| format!("{v}\n");
        let said = |t: &str| {
            line(
                serde_json::json!({"type": "assistant", "sessionId": id, "message": {"role": "assistant",
                "stop_reason": "tool_use", "content": [{"type": "text", "text": t}]}}),
            )
        };
        let result = line(
            serde_json::json!({"type": "user", "sessionId": id, "message": {"role": "user",
            "content": [{"type": "tool_result", "tool_use_id": "t", "content": "x".repeat(1 << 20)}]}}),
        );
        let prompt = line(serde_json::json!({"type": "user", "sessionId": id,
            "message": {"role": "user", "content": "do it all"}}));
        let mut text = prompt + &said("first");
        for n in 0..18 {
            text += &result;
            text += &said(&format!("step {n}"));
        }
        std::fs::write(&path, text).unwrap();
        let read = |at_mac| {
            CatchUpWant {
                at_mac,
                conversation: id.to_owned(),
                ..want(path.to_str().unwrap(), None)
            }
            .read()
        };
        let CaughtUp::Read {
            rest,
            exchanges,
            cut,
            ..
        } = read(true)
        else {
            panic!("read")
        };
        assert!(cut && exchanges.is_empty());
        assert_eq!(rest.last().map(String::as_str), Some("step 17"));
        assert!(rest.len() > 10 && rest.len() <= AT_MAC_TEXTS);
        // As the daemon opens it, only whole exchanges are caught up.
        assert!(matches!(read(false), CaughtUp::Read { rest, .. } if rest.is_empty()));
    }

    #[test]
    fn what_claude_code_fills_in_is_no_reply() {
        let of = |model: &str, text: &str| {
            assistant_texts(&serde_json::json!({"type": "assistant", "message": {
                "model": model, "content": [{"type": "text", "text": text}]}}))
        };
        assert!(of("<synthetic>", "No response requested.").is_empty());
        assert_eq!(of("claude", "No response requested.").len(), 1);
        assert_eq!(of("<synthetic>", "API Error: overloaded").len(), 1);
    }
}
