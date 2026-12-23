//! The agents' past conversations (docs/spec/02-agent-adapters.md#resuming-a-conversation):
//! what `launch.history` lists for a candidate directory, where a conversation that
//! `launch.start` resumes ran, and the titles shown for them.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use denrei_proto::Text;
use serde_json::{Value, json};

use super::{Locations, codex_cwd, head_lines, is_marked, is_uuid, mtime_ms, open_regular};

/// How many conversations a page has at most.
pub const PAGE: usize = 25;
/// How many of Claude Code's transcripts a page opens at most.
const MAX_LOOKS: usize = 200;
/// How much of the end of a Claude transcript is read for its title.
const TAIL: u64 = 256 * 1024;
/// How long a title is at most, in characters.
pub const MAX_TITLE: usize = 80;
/// How long the title a launch gives a new Claude Code conversation is at most.
pub const MAX_LAUNCH_TITLE: usize = 50;
/// How long a cursor a device sends back may be.
pub const MAX_CURSOR: usize = 256;
/// How long reading Codex's list of threads may take.
pub const THREADS_TIMEOUT: Duration = Duration::from_secs(10);
/// The kinds of Codex thread listed: those a person started (at a terminal, in an editor,
/// in an app, or with `exec`, as denrei's launches are), not subagents'.
const CODEX_SOURCES: [&str; 4] = ["cli", "vscode", "exec", "appServer"];

/// A past conversation, as the agent's history has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Past {
    pub id: String,
    pub title: Option<String>,
    /// When it was last written (ms since the epoch).
    pub updated_at: i64,
    /// Claude Code: its transcript, read whole, has nothing said in it (`claude_told`).
    pub empty: bool,
    /// Codex: its rollout.
    pub rollout: Option<String>,
}

/// A title as shown: the first line of `text` that isn't empty, with runs of white space
/// as one space, no control characters, and at most `MAX_TITLE` characters (cut with `…`).
pub fn clean_title(text: &str) -> Option<String> {
    clean_title_to(text, MAX_TITLE)
}

/// The text a title read from the agents' history is made of: `text` as it was read, all
/// of it, if it makes a title at all. The engine masks it, then makes the title of it
/// (`clean_title`): a trim, a cut or a line taken first could hide a secret from the
/// masker. What is read is bounded already: the parts of a transcript `claude_title`
/// reads, the lines of Codex's answer.
pub fn raw_title(text: &str) -> Option<String> {
    clean_title(text)?;
    Some(text.to_owned())
}

/// `clean_title` with at most `max` characters. The list of images denrei puts after an
/// instruction is no part of it: left out here, after the masking, so a mask that reaches
/// into it still matches.
fn clean_title_to(text: &str, max: usize) -> Option<String> {
    let text = text
        .split_once(crate::engine::ATTACHED)
        .map_or(text, |(text, _)| text);
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut out: Vec<char> = Vec::new();
    let mut space = false;
    for c in line.chars().take(max * 8) {
        if c.is_whitespace() || c.is_control() {
            space = !out.is_empty();
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(c);
    }
    if out.is_empty() {
        return None;
    }
    if out.len() > max {
        out.truncate(max - 1);
        while out.last() == Some(&' ') {
            out.pop();
        }
        out.push('…');
    }
    Some(out.into_iter().collect())
}

/// The title of a launch: the first line of its first instruction (at most
/// `MAX_LAUNCH_TITLE` characters). `None` without one: it has no title yet.
pub fn launch_title(prompt: &str) -> Option<String> {
    clean_title_to(prompt, MAX_LAUNCH_TITLE).filter(|_| !is_marked(prompt))
}

/// Whether `title` is only the name of directory `dir`, or of the one a worktree Claude Code
/// made (`<dir>/.claude/worktrees/<name>`) is of. Conversations are given such a name when
/// they have none of their own (an earlier version of denrei launches them so), and it tells
/// nothing in a list of that directory's: it counts as no title.
pub fn is_dir_name(title: &str, dir: &str) -> bool {
    let named = |d: &str| {
        Path::new(d)
            .file_name()
            .and_then(|n| clean_title(&n.to_string_lossy()))
    };
    let Some(title) = clean_title(title) else {
        return false;
    };
    named(dir).as_ref() == Some(&title)
        || dir
            .split_once("/.claude/worktrees/")
            .is_some_and(|(of, _)| named(of).as_ref() == Some(&title))
}

/// The page of what is left of `listed` once the engine has left out what isn't shown, with
/// its cursor: at most `PAGE`, and then the place after the last of them. With no more than
/// that, `next`, the cursor read with them (only Claude Code's list is ever longer).
pub fn cut(mut listed: Vec<Past>, next: Option<String>) -> (Vec<Past>, Option<String>) {
    if listed.len() <= PAGE {
        return (listed, next);
    }
    listed.truncate(PAGE);
    let next = listed.last().map(|p| claude_cursor(p.updated_at, &p.id));
    (listed, next)
}

// ------------------------------------------------------------------------- Claude Code

/// A transcript in a project directory: its conversation's id, and when it was last written.
struct Transcript {
    path: PathBuf,
    id: String,
    at: i64,
}

/// The transcripts that may be of conversations in one of `dirs` (resolved paths), newest
/// first, not opened.
/// Claude Code keeps a project directory for each working directory; those looked in are
/// the projects whose newest transcript ran in one of `dirs` (as for the candidates) and
/// those named after them as Claude Code names them. Only regular files named by a session
/// id, in directories that aren't links; subagents' transcripts are in directories of their
/// own.
fn claude_transcripts(loc: &Locations, dirs: &mut Dirs) -> Vec<Transcript> {
    let named: Vec<String> = dirs.dirs.iter().map(|d| project_name(d)).collect();
    let mut out = Vec::new();
    for (project, cwd, _) in super::claude_projects(loc) {
        let by_name = project
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| named.iter().any(|m| m == n));
        if !by_name && !dirs.lead_to(&cwd) {
            continue;
        }
        for path in super::entries(&project, false) {
            let id = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if path.extension().is_none_or(|e| e != "jsonl") || !is_uuid(id) {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_file() {
                out.push(Transcript {
                    id: id.to_owned(),
                    at: mtime_ms(&meta),
                    path,
                });
            }
        }
    }
    out.sort_by(|a, b| {
        b.at.cmp(&a.at)
            .then_with(|| a.id.cmp(&b.id))
            .then_with(|| a.path.cmp(&b.path))
    });
    out
}

/// The directories a list is of, and where the paths looked at lead.
struct Dirs<'a> {
    dirs: Vec<&'a str>,
    resolved: std::collections::HashMap<String, bool>,
}

impl<'a> Dirs<'a> {
    fn new(dir: &'a str, worktrees: &'a [String]) -> Self {
        Self {
            dirs: std::iter::once(dir)
                .chain(worktrees.iter().map(String::as_str))
                .collect(),
            resolved: Default::default(),
        }
    }

    /// Whether `cwd` resolves to one of them.
    fn lead_to(&mut self, cwd: &str) -> bool {
        let dirs = &self.dirs;
        *self.resolved.entry(cwd.to_owned()).or_insert_with(|| {
            Path::new(cwd).is_absolute()
                && std::fs::canonicalize(cwd)
                    .ok()
                    .and_then(|r| r.to_str().map(|r| dirs.contains(&r)))
                    .unwrap_or(false)
        })
    }
}

/// The name Claude Code gives the project directory of working directory `dir`: each
/// character that isn't an ASCII letter or digit as `-`.
fn project_name(dir: &str) -> String {
    dir.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// The cursor of the page after conversation `id`, last written at `at`: its place in the
/// order of the list, so that it holds whatever is written or deleted meanwhile.
fn claude_cursor(at: i64, id: &str) -> String {
    format!("{at}|{id}")
}

/// Claude Code's conversations in `dir` after `cursor` (`None`: from the first), with their
/// titles, newest first: up to one more than a page of those with something said in them,
/// and the empty ones among them. Whether an empty one is shown is the engine's to say (it
/// may run), and then `cut` makes the page. A conversation is one of `dir`'s when the `cwd`
/// its transcript records resolves to it: a project can hold transcripts of other
/// directories. At most `MAX_LOOKS` transcripts are opened, and none after `until` but the
/// first: the cursor then goes on after the last one looked at. `None`: not a cursor of
/// this list.
pub fn claude_page(
    loc: &Locations,
    dir: &str,
    worktrees: &[String],
    cursor: Option<&str>,
    until: Instant,
) -> Option<(Vec<Past>, Option<String>)> {
    let after = match cursor {
        Some(c) => {
            let (at, id) = c.split_once('|')?;
            Some((at.parse::<i64>().ok()?, Some(id).filter(|id| is_uuid(id))?))
        }
        None => None,
    };
    let mut dirs = Dirs::new(dir, worktrees);
    let left = claude_transcripts(loc, &mut dirs)
        .into_iter()
        .skip_while(|t| after.is_some_and(|(at, id)| (-t.at, t.id.as_str()) <= (-at, id)));
    let mut out = Vec::new();
    let mut said = 0;
    let mut last: Option<String> = None;
    for (looks, t) in left.enumerate() {
        if looks >= MAX_LOOKS || (looks > 0 && Instant::now() >= until) {
            return Some((out, last));
        }
        last = Some(claude_cursor(t.at, &t.id));
        if !super::claude_cwd(&t.path).is_some_and(|c| dirs.lead_to(&c)) {
            continue;
        }
        let (title, empty) = claude_told(&t.path, dir);
        out.push(Past {
            id: t.id,
            title,
            updated_at: t.at,
            empty,
            rollout: None,
        });
        said += usize::from(!empty);
        if said > PAGE {
            // `cut` leaves the one too many for the next page.
            return Some((out, last));
        }
    }
    Some((out, None))
}

/// The text of a user record of the main conversation (not a subagent's, not Claude Code's
/// own), as typed, or as a device sent it to a session of the plugin's
/// (`device_instruction`).
fn user_prompt(v: &Value) -> Option<String> {
    if v.get("type")?.as_str()? != "user"
        || v.get("isSidechain").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    if v.get("isMeta").and_then(Value::as_bool) == Some(true) {
        return device_instruction(v).map(str::to_owned);
    }
    let content = v.get("message")?.get("content")?;
    let text = match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks.iter().find_map(|b| {
            (b.get("type")?.as_str()? == "text")
                .then(|| b.get("text")?.as_str().map(str::to_owned))?
        })?,
        _ => return None,
    };
    // Tool results, commands and Claude Code's own notes start with a tag.
    (!text.trim_start().starts_with('<')).then_some(text)
}

/// The instruction of a device in a record Claude Code wrote of the plugin's `Stop` hook,
/// which delivers them to a session at a terminal: whole, with the list of its images.
fn device_instruction(v: &Value) -> Option<&str> {
    let text = v.pointer("/message/content")?.as_str()?;
    text.strip_prefix("Stop hook feedback:\n")?
        .strip_prefix(crate::engine::PREFIX)
}

/// Whether `text` is, whole, what Claude Code writes of a command it runs itself: the
/// command (`<command-name>/model</command-name>`, then its `<command-message>` and
/// `<command-args>`), or what it said (`<local-command-stdout>`…). A custom command's record
/// starts with `<command-message>`. Text a user typed that only begins like one isn't.
fn local_command(text: &str) -> bool {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix("<local-command-") {
        return rest.split_once('>').is_some_and(|(kind, body)| {
            !kind.is_empty()
                && kind.chars().all(|c| c.is_ascii_lowercase() || c == '-')
                && body.find("</local-command-").is_some_and(|end| {
                    body[end..]
                        .strip_prefix("</local-command-")
                        .and_then(|r| r.strip_prefix(kind))
                        == Some(">")
                })
        });
    }
    let command = || {
        let (name, rest) = text
            .strip_prefix("<command-name>/")?
            .split_once("</command-name>")?;
        let (message, rest) = rest
            .trim_start()
            .strip_prefix("<command-message>")?
            .split_once("</command-message>")?;
        let args = rest
            .trim_start()
            .strip_prefix("<command-args>")?
            .strip_suffix("</command-args>")?;
        Some(!name.is_empty() && name == message && !args.contains("</command-args>"))
    };
    command() == Some(true)
}

/// What a record of a Claude transcript shows was said in the conversation.
#[derive(Debug, PartialEq, Eq)]
enum Said {
    /// Nothing: Claude Code's own records, and the commands it runs itself (`/resume`,
    /// `/model`; `local_command`). A custom command, which is for the model, is a prompt.
    Nothing,
    /// The check prompt an earlier version of denrei launched a session with.
    Check,
    /// A prompt, a queued one included.
    Prompt,
    /// A reply, or a tool call's result.
    Reply,
}

fn said(v: &Value) -> Said {
    let text = |t: &str| {
        if t.trim().is_empty() || local_command(t) {
            Said::Nothing
        } else if is_marked(t.trim_start()) {
            Said::Check
        } else {
            Said::Prompt
        }
    };
    let of = |key: &str| {
        v.get(key)
            .and_then(Value::as_str)
            .map_or(Said::Nothing, text)
    };
    match v.get("type").and_then(Value::as_str) {
        Some("assistant") => Said::Reply,
        Some("last-prompt") => of("lastPrompt"),
        Some("queue-operation") => of("content"),
        Some("user") if v.get("isMeta").and_then(Value::as_bool) == Some(true) => {
            device_instruction(v).map_or(Said::Nothing, |_| Said::Prompt)
        }
        Some("user") => match v.pointer("/message/content") {
            Some(Value::String(s)) => text(s),
            Some(Value::Array(blocks)) => blocks
                .iter()
                .map(|b| match b.get("type").and_then(Value::as_str) {
                    Some("text") => text(b.get("text").and_then(Value::as_str).unwrap_or("")),
                    Some("tool_result") => Said::Reply,
                    // An image, say.
                    _ => Said::Prompt,
                })
                .find(|s| *s != Said::Nothing)
                .unwrap_or(Said::Nothing),
            _ => Said::Prompt,
        },
        _ => Said::Nothing,
    }
}

/// What a Claude transcript says it is called. Claude Code writes the title records again
/// as a session goes on, so the last of them is near the end: the start of the transcript
/// (`head_lines`) gives its first prompt, its last `TAIL` bytes the latest title. A title
/// the user set (`/rename`, `--name`) comes first, then the one Claude Code made, then the
/// first prompt, then the last. One set that is only the name of the directory (`dir`, or
/// where it ran) is none (`is_dir_name`). A conversation an earlier version of denrei launched may
/// begin with its check prompt: the title made of it, and that prompt, are left out. Whole,
/// as read: the engine masks it, then cuts it.
pub fn claude_title(path: &Path, dir: &str) -> Option<String> {
    claude_told(path, dir).0
}

/// `claude_title`, and whether the transcript was read whole (it is no longer than `TAIL`)
/// and has nothing said in it: no prompt, and no reply but to denrei's check prompt.
fn claude_told(path: &Path, dir: &str) -> (Option<String>, bool) {
    let mut first = None;
    let mut cwd = None;
    let mut launched = false;
    let mut custom = None;
    let mut made = None;
    let mut last_prompt = None;
    let mut note = |v: &Value, custom: &mut Option<String>, made: &mut Option<String>| match v
        .get("type")
        .and_then(Value::as_str)
    {
        Some("custom-title") => {
            if let Some(t) = v.get("customTitle").and_then(Value::as_str) {
                *custom = raw_title(t).or(custom.take());
            }
        }
        Some("ai-title") => {
            if let Some(t) = v.get("aiTitle").and_then(Value::as_str) {
                *made = raw_title(t).or(made.take());
            }
        }
        Some("last-prompt") => {
            if let Some(t) = v.get("lastPrompt").and_then(Value::as_str) {
                last_prompt = Some(t.to_owned());
            }
        }
        _ => {}
    };
    for line in head_lines(path) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        note(&v, &mut custom, &mut made);
        if cwd.is_none() {
            cwd = v.get("cwd").and_then(Value::as_str).map(str::to_owned);
        }
        if first.is_none()
            && let Some(p) = user_prompt(&v)
        {
            launched |= is_marked(&p);
            first = Some(p).filter(|p| !is_marked(p) && clean_title(p).is_some());
        }
    }
    let mut empty = false;
    if let Some((tail, whole)) = read_tail(path) {
        empty = whole;
        let (mut check, mut reply) = (false, false);
        for line in tail.split(|b| *b == b'\n') {
            let Ok(v) = serde_json::from_slice::<Value>(line) else {
                // A record that can't be read may be anything.
                empty &= line.trim_ascii().is_empty();
                continue;
            };
            match said(&v) {
                Said::Nothing => {}
                Said::Check => check = true,
                Said::Prompt => empty = false,
                Said::Reply => reply = true,
            }
            note(&v, &mut custom, &mut made);
            // The first prompt comes after the start read, behind what hooks add, say.
            if first.is_none() {
                first = user_prompt(&v).filter(|p| !is_marked(p) && clean_title(p).is_some());
            }
        }
        empty &= !reply || check;
    }
    let last_prompt = last_prompt.filter(|p| !is_marked(p));
    let title = custom
        .filter(|t| !is_dir_name(t, dir) && !cwd.is_some_and(|c| is_dir_name(t, &c)))
        .or(made.filter(|_| !launched))
        .or_else(|| first.as_deref().and_then(raw_title))
        .or_else(|| last_prompt.as_deref().and_then(raw_title));
    (title, empty)
}

/// The last `TAIL` bytes of a regular file, from its first whole line, and whether that is
/// all of it.
fn read_tail(path: &Path) -> Option<(Vec<u8>, bool)> {
    let mut f = open_regular(path)?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.take(TAIL).read_to_end(&mut buf).ok()?;
    if start > 0 {
        let nl = buf.iter().position(|b| *b == b'\n')?;
        buf.drain(..=nl);
    }
    Some((buf, start == 0))
}

/// Where Claude Code keeps the transcript of session `sid` (`claude:<uuid>`) that runs in
/// `cwd`, whether it is written yet or not.
pub fn claude_transcript_path(loc: &Locations, cwd: &str, sid: &str) -> Option<String> {
    let uuid = sid.strip_prefix("claude:").unwrap_or(sid);
    if !is_uuid(uuid) || !Path::new(cwd).is_absolute() {
        return None;
    }
    let path = loc
        .claude
        .join("projects")
        .join(project_name(cwd))
        .join(format!("{uuid}.jsonl"));
    path.to_str().map(str::to_owned)
}

/// The transcript of Claude Code session `uuid`, a regular file in one of the project
/// directories (not a link to one). `None`: none.
pub fn claude_transcript(loc: &Locations, uuid: &str) -> Option<PathBuf> {
    if !is_uuid(uuid) {
        return None;
    }
    super::root_entries(&loc.claude.join("projects"), true)
        .into_iter()
        .map(|project| project.join(format!("{uuid}.jsonl")))
        .find(|path| open_regular(path).is_some())
}

// ------------------------------------------------------------------------------- Codex

/// The directory Codex thread `id` ran in: the `cwd` of its rollout's `session_meta`, for
/// a rollout among the newest that `codex_history` reads. `None`: no rollout of it there.
pub fn codex_conversation_cwd(loc: &Locations, id: &str) -> Option<Option<String>> {
    Some(codex_cwd(&codex_rollout(loc, id)?))
}

/// The rollout of Codex thread `id`, a regular file among the newest.
pub fn codex_rollout(loc: &Locations, id: &str) -> Option<PathBuf> {
    if !is_uuid(id) {
        return None;
    }
    let suffix = format!("-{id}.jsonl");
    let rollout = super::codex_rollouts(loc).into_iter().find(|f| {
        f.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("rollout-") && n.ends_with(&suffix))
    })?;
    open_regular(&rollout)?;
    Some(rollout)
}

/// Whether Codex thread `id` is archived: its rollout is among those Codex put away.
pub fn codex_archived(loc: &Locations, id: &str) -> bool {
    codex_archived_rollout(loc, id).is_some()
}

/// The rollout of Codex thread `id` among those Codex put away.
pub fn codex_archived_rollout(loc: &Locations, id: &str) -> Option<PathBuf> {
    if !is_uuid(id) {
        return None;
    }
    let suffix = format!("-{id}.jsonl");
    std::fs::read_dir(loc.codex.join("archived_sessions"))
        .ok()?
        .filter_map(Result::ok)
        .find(|e| e.file_name().to_str().is_some_and(|n| n.ends_with(&suffix)))
        .map(|e| e.path())
}

/// The title of a copy of the conversation titled `title`: "Copy: " before it, or "Copy 2: " and so
/// on, the first that `taken` doesn't have. Before it, since the end of a long title is cut off
/// where it is shown.
pub fn copy_title(title: &str, taken: impl Fn(&str) -> bool) -> String {
    // A copy of a copy is another copy of the same.
    let base = title
        .strip_prefix("Copy")
        .and_then(|t| t.split_once(": "))
        .filter(|(n, _)| {
            n.is_empty()
                || n.strip_prefix(' ')
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
        .map_or(title, |(_, base)| base);
    let named = |n: usize| {
        let mark = if n == 1 {
            "Copy".to_owned()
        } else {
            format!("Copy {n}")
        };
        let title = format!("{mark}: {base}");
        clean_title(&title).unwrap_or(title)
    };
    (1..100)
        .map(named)
        .find(|t| !taken(t))
        .unwrap_or_else(|| named(100))
}

/// The title of a Codex thread of `thread/list`: its name, unless that is only the name of
/// its directory (`is_dir_name`), else its first prompt (`preview`) unless that is denrei's
/// check prompt. Whole, as `claude_title`.
pub fn codex_title(thread: &Value) -> Option<String> {
    let name = thread.get("name").and_then(Value::as_str);
    let preview = thread.get("preview").and_then(Value::as_str);
    let cwd = thread.get("cwd").and_then(Value::as_str).unwrap_or("");
    name.filter(|n| !is_dir_name(n, cwd))
        .and_then(raw_title)
        .or_else(|| preview.filter(|p| !is_marked(p)).and_then(raw_title))
}

/// The `thread/list` request for the threads of `dirs` (a directory and its agents'
/// worktrees), newest first.
pub fn thread_list(dirs: &[&str], cursor: Option<&str>) -> Value {
    let cwd = match dirs {
        [one] => json!(one),
        _ => json!(dirs),
    };
    let mut params = json!({
        "cwd": cwd,
        "limit": PAGE,
        "sortKey": "updated_at",
        "sourceKinds": CODEX_SOURCES,
        "useStateDbOnly": true,
    });
    if let Some(c) = cursor {
        params["cursor"] = json!(c);
    }
    params
}

/// A page of a `thread/list` result: its threads that ran in one of `dirs`, and its cursor.
pub fn codex_page(result: &Value, dirs: &[&str]) -> (Vec<Past>, Option<String>) {
    let threads = result
        .get("data")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let page = threads
        .iter()
        .filter(|t| {
            t.get("cwd")
                .and_then(Value::as_str)
                .is_some_and(|c| dirs.contains(&c))
        })
        .filter(|t| t.get("ephemeral").and_then(Value::as_bool) != Some(true))
        .filter_map(|t| {
            let id = t.get("id")?.as_str()?;
            is_uuid(id).then(|| Past {
                id: id.to_owned(),
                title: codex_title(t),
                // Seconds.
                updated_at: t.get("updatedAt").and_then(Value::as_i64).unwrap_or(0) * 1000,
                // Codex leaves out threads nothing was said in itself.
                empty: false,
                rollout: t.get("path").and_then(Value::as_str).map(str::to_owned),
            })
        })
        .collect();
    let next = result
        .get("nextCursor")
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty() && c.len() <= MAX_CURSOR)
        .map(str::to_owned);
    (page, next)
}

/// Whether Codex's rejection `e` of a `thread/list` that was sent a cursor is of that
/// cursor: Codex answers an invalid request (-32600) that names the cursor.
pub fn cursor_rejected(e: &Value) -> bool {
    let code = e.get("code").and_then(Value::as_i64);
    let message = e.get("message").and_then(Value::as_str).unwrap_or("");
    code == Some(-32600) || message.to_ascii_lowercase().contains("cursor")
}

/// Codex's `thread/list` of `dir`'s threads, over a `codex app-server` of the daemon's own
/// (from `/`, with hooks off), which reads Codex's index of threads and writes nothing.
/// `None`: Codex rejected the cursor given, which isn't one of its.
pub async fn codex_threads(
    bin: &Path,
    dir: &str,
    worktrees: &[String],
    cursor: Option<&str>,
) -> Result<Option<(Vec<Past>, Option<String>)>, Text> {
    let dirs: Vec<&str> = std::iter::once(dir)
        .chain(worktrees.iter().map(String::as_str))
        .collect();
    let init = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize",
        "params": {"clientInfo": super::codex::client(), "capabilities": null}});
    let mut result = None;
    let mut failed = None;
    let mut bad_cursor = false;
    let list = thread_list(&dirs, cursor);
    super::slash::run_lines(
        bin,
        &["app-server", "--disable", "hooks"].map(str::to_owned),
        Path::new("/"),
        vec![init.to_string()],
        THREADS_TIMEOUT,
        Some(&super::slash::READ_SLOTS),
        None,
        |v| match v.get("id").and_then(Value::as_u64) {
            Some(0) => {
                if v.get("error").is_some() {
                    failed = Some(());
                    return super::slash::Flow::Done;
                }
                super::slash::Flow::Send(vec![
                    json!({"jsonrpc": "2.0", "method": "initialized"}).to_string(),
                    json!({"jsonrpc": "2.0", "id": 1, "method": "thread/list", "params": list})
                        .to_string(),
                ])
            }
            Some(1) => {
                result = v.get("result").cloned();
                bad_cursor = cursor.is_some() && v.get("error").is_some_and(cursor_rejected);
                super::slash::Flow::Done
            }
            _ => super::slash::Flow::Next,
        },
    )
    .await
    .map_err(|e| {
        tracing::info!(error = %e, "codex thread/list failed");
        Text::history_unreadable()
    })?;
    match (failed, result) {
        (None, Some(r)) => Ok(Some(codex_page(&r, &dirs))),
        (None, None) if bad_cursor => Ok(None),
        _ => Err(Text::history_unreadable()),
    }
}

/// Takes Codex thread `id` out of the archive (`thread/unarchive`), with an app-server of its own
/// that ends with it. Whether Codex did.
pub async fn codex_unarchive(bin: &Path, id: &str) -> bool {
    let init = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize",
        "params": {"clientInfo": super::codex::client(), "capabilities": null}});
    let mut done = false;
    let ran = super::slash::run_lines(
        bin,
        &["app-server", "--disable", "hooks"].map(str::to_owned),
        Path::new("/"),
        vec![init.to_string()],
        THREADS_TIMEOUT,
        None,
        None,
        |v| match v.get("id").and_then(Value::as_u64) {
            Some(0) if v.get("error").is_none() => super::slash::Flow::Send(vec![
                json!({"jsonrpc": "2.0", "method": "initialized"}).to_string(),
                json!({"jsonrpc": "2.0", "id": 1, "method": "thread/unarchive",
                    "params": {"threadId": id}})
                .to_string(),
            ]),
            Some(0) => super::slash::Flow::Done,
            Some(1) => {
                match v.get("error") {
                    Some(e) => tracing::warn!(error = %e, "codex thread/unarchive was refused"),
                    None => done = true,
                }
                super::slash::Flow::Done
            }
            _ => super::slash::Flow::Next,
        },
    )
    .await;
    if let Err(e) = ran {
        tracing::warn!(error = %e, "codex thread/unarchive failed");
    }
    done
}

// ----------------------------------------------------------------------------- both

/// Where a conversation that ran in `recorded` goes on, for a launch in candidate `dir`
/// (resolved): `dir` itself, or a worktree of its repository that an agent made (under a
/// `.claude/worktrees/` directory, or under `$CODEX_HOME/worktrees/`) and that is still
/// there. Resolved, like the candidates.
pub fn resume_dir(recorded: &str, dir: &str, loc: &Locations) -> Result<String, Text> {
    let real = super::resolve_dir(recorded).map_err(|_| Text::resume_other_dir())?;
    if real == dir {
        return Ok(real);
    }
    if agent_linked_worktree(&real, loc) && super::worktree_of(Path::new(&real), Path::new(dir)) {
        return Ok(real);
    }
    Err(Text::resume_other_dir())
}

/// Whether resolved directory `real` is in a linked worktree (`linked_worktree_root`) whose
/// root an agent made (`agent_worktree`): a directory that only lies under
/// `.claude/worktrees/`, in the repository's own work tree, isn't one.
pub fn agent_linked_worktree(real: &str, loc: &Locations) -> bool {
    super::linked_worktree_root(Path::new(real))
        .and_then(|root| root.to_str().map(|r| agent_worktree(r, loc)))
        .unwrap_or(false)
}

/// How many worktrees of a directory its past conversations are looked for in, at most.
const MAX_WORKTREES: usize = 64;
/// How many directories are looked at, at most, to find them.
const MAX_WORKTREE_LOOKS: usize = 512;

/// The directories in `dir` that are directories and not links, read as they are listed
/// (`entries` reads them all first).
fn subdirs(dir: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
}

/// The worktrees agents made of the repository of candidate `dir` (resolved), whose
/// conversations `launch.history` lists with `dir`'s: the directories in a
/// `.claude/worktrees/` of `dir` or of the repository's main work tree, and those two
/// levels under `$CODEX_HOME/worktrees/`, that are linked worktrees of that repository and
/// not links. Resolved. Best effort: at most `MAX_WORKTREES` are found, and once
/// `MAX_WORKTREE_LOOKS` directories were looked at (in the order the file system lists
/// them), the rest aren't.
pub fn agent_worktrees(dir: &str, loc: &Locations) -> Vec<String> {
    let Some(common) = super::common_git_dir(Path::new(dir)) else {
        return Vec::new();
    };
    let mut places = vec![Path::new(dir).join(".claude/worktrees")];
    if let Some(main) = common.parent() {
        places.push(main.join(".claude/worktrees"));
    }
    let codex = std::fs::canonicalize(&loc.codex)
        .unwrap_or_else(|_| loc.codex.clone())
        .join("worktrees");
    // The history's root is not followed if it is a link.
    let codex_root = std::fs::symlink_metadata(&codex).is_ok_and(|m| m.is_dir());
    let claude = places.into_iter().flat_map(|p| subdirs(&p));
    let codex = codex_root
        .then(|| subdirs(&codex).flat_map(|each| subdirs(&each)))
        .into_iter()
        .flatten();
    let mut out: Vec<String> = Vec::new();
    for wt in claude.chain(codex).take(MAX_WORKTREE_LOOKS) {
        if out.len() >= MAX_WORKTREES {
            break;
        }
        let Ok(real) = super::resolve_dir(&wt.to_string_lossy()) else {
            continue;
        };
        if real != dir
            && !out.contains(&real)
            && super::linked_worktree_root(Path::new(&real)).as_deref() == Some(Path::new(&real))
            && agent_worktree(&real, loc)
            && super::common_git_dir(Path::new(&real)).as_deref() == Some(common.as_path())
        {
            out.push(real);
        }
    }
    out
}

/// Whether resolved directory `real` is in a worktree an agent made: under a
/// `.claude/worktrees/` directory, or under `$CODEX_HOME/worktrees/`.
pub fn agent_worktree(real: &str, loc: &Locations) -> bool {
    let codex_worktrees = std::fs::canonicalize(&loc.codex)
        .unwrap_or_else(|_| loc.codex.clone())
        .join("worktrees");
    real.contains("/.claude/worktrees/") || Path::new(real).starts_with(&codex_worktrees)
}

/// For a resume whose `path` is not a candidate: the candidate it stands for, when `real`
/// (the path, resolved) is a worktree an agent made of that candidate's repository, as a
/// session that ran in a worktree has it. The newest such candidate.
pub fn worktree_candidate(
    real: &str,
    candidates: &[super::Candidate],
    loc: &Locations,
) -> Option<String> {
    if !agent_linked_worktree(real, loc) {
        return None;
    }
    candidates
        .iter()
        .filter(|c| c.git)
        .find(|c| super::worktree_of(Path::new(real), Path::new(&c.path)))
        .map(|c| c.path.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_one_short_line() {
        assert_eq!(
            clean_title("  Fix\tthe   build\nmore").as_deref(),
            Some("Fix the build")
        );
        assert_eq!(clean_title("\n\n  \n"), None);
        assert_eq!(clean_title("a\u{7}b").as_deref(), Some("a b"));
        let long = "x".repeat(200);
        let t = clean_title(&long).unwrap();
        assert_eq!(t.chars().count(), MAX_TITLE);
        assert!(t.ends_with('…'));
        assert_eq!(launch_title(" \n"), None);
        assert_eq!(
            launch_title("Add tests\nplease").as_deref(),
            Some("Add tests")
        );
        assert_eq!(launch_title("[denrei abc] check"), None);
        let long = "word ".repeat(30);
        let t = launch_title(&long).unwrap();
        assert_eq!(t.chars().count(), MAX_LAUNCH_TITLE);
        assert!(t.ends_with('…'));
    }

    #[test]
    fn a_copy_says_that_it_is_one() {
        let none = |_: &str| false;
        assert_eq!(copy_title("Fix the build", none), "Copy: Fix the build");
        assert_eq!(
            copy_title("Copy: Fix the build", none),
            "Copy: Fix the build"
        );
        let taken = ["Copy: Fix the build", "Copy 2: Fix the build"];
        let taken = |t: &str| taken.contains(&t);
        assert_eq!(copy_title("Fix the build", taken), "Copy 3: Fix the build");
        assert_eq!(
            copy_title("Copy 2: Fix the build", taken),
            "Copy 3: Fix the build"
        );
        let long = copy_title(&"x".repeat(MAX_TITLE), none);
        assert_eq!(long.chars().count(), MAX_TITLE);
        assert!(long.starts_with("Copy: x"));
        assert_eq!(copy_title("Copying: how", none), "Copy: Copying: how");
    }

    #[test]
    fn a_directorys_name_is_no_title() {
        assert!(is_dir_name("app", "/Users/me/app"));
        assert!(is_dir_name(" app\n", "/Users/me/app/"));
        assert!(is_dir_name("app", "/Users/me/app/.claude/worktrees/w1"));
        assert!(is_dir_name("w1", "/Users/me/app/.claude/worktrees/w1"));
        assert!(!is_dir_name("App", "/Users/me/app"));
        assert!(!is_dir_name("app tests", "/Users/me/app"));
        assert!(!is_dir_name("me", "/Users/me/app"));
        assert!(!is_dir_name("", "/"));
    }

    #[test]
    fn a_transcript_with_nothing_said_is_told_only_when_read_whole() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let user = |c: Value| json!({"type": "user", "cwd": "/x", "message": {"content": c}});
        let opened = [
            json!({"type": "mode", "cwd": "/x"}),
            json!({"type": "user", "isMeta": true, "message": {"content": "Caveat: …"}}),
            user(json!(
                "<command-name>/model</command-name>\n            <command-message>model</command-message>\n            <command-args>opus</command-args>"
            )),
            user(
                json!([{"type": "text", "text": "<local-command-stdout>ok</local-command-stdout>"}]),
            ),
            json!({"type": "last-prompt", "leafUuid": "u"}),
        ];
        write(&p, &opened);
        assert_eq!(claude_told(&p, "/x"), (None, true));
        for said in [
            user(json!("hello")),
            user(json!("<div> is broken")),
            // Typed, and only beginning as Claude Code's record of a command does.
            user(json!(
                "<command-name>/model</command-name> is what it printed"
            )),
            user(json!("<command-name>/model</command-name>")),
            user(json!(
                "<command-name>/model</command-name>\n<command-message>model</command-message>\n<command-args></command-args>\nWhy?"
            )),
            user(json!(
                "<local-command-stdout>ok</local-command-stdout> what is this?"
            )),
            user(json!("<local-command-stdout>ok")),
            user(json!(
                "<command-message>review</command-message>\n<command-name>/review</command-name>"
            )),
            user(json!([{"type": "image"}])),
            json!({"type": "assistant", "message": {"content": []}}),
            json!({"type": "last-prompt", "lastPrompt": "hello"}),
            json!({"type": "queue-operation", "operation": "enqueue", "content": "hello"}),
            user(json!([{"type": "tool_result", "content": "ok"}])),
            json!({"type": "user", "isMeta": true,
                "message": {"content": "Stop hook feedback:\n[denrei] hello"}}),
        ] {
            let mut lines = opened.to_vec();
            lines.push(said.clone());
            write(&p, &lines);
            assert!(!claude_told(&p, "/x").1, "{said}");
        }
        // Only denrei's check prompt and what it was answered with.
        let check = "[denrei abcdefghijklmnopqrstuvwxyz234567] denrei launch check.";
        let mut lines = opened.to_vec();
        lines.push(user(json!(check)));
        lines.push(json!({"type": "assistant", "message": {"content": []}}));
        lines.push(json!({"type": "last-prompt", "lastPrompt": check}));
        write(&p, &lines);
        assert_eq!(claude_told(&p, "/x"), (None, true));
        // A device's instruction to it is a prompt, and titles it, however far down it is.
        for _ in 0..80 {
            lines.push(json!({"type": "attachment"}));
        }
        let sent = |t: &str| {
            json!({"type": "user", "isMeta": true,
                "message": {"content": format!("Stop hook feedback:\n[denrei] {t}")}})
        };
        lines.push(sent(&format!(
            "{} (view them before answering):\n- /a.png",
            crate::engine::ATTACHED
        )));
        write(&p, &lines);
        assert_eq!(claude_told(&p, "/x"), (None, false));
        lines.push(sent("Look at the logs"));
        lines.push(sent("And the tests"));
        write(&p, &lines);
        assert_eq!(
            claude_told(&p, "/x"),
            (Some("Look at the logs".to_owned()), false)
        );
        // A record that can't be read may be anything.
        std::fs::write(&p, "{\"type\": \"user\", \"mess").unwrap();
        assert!(!claude_told(&p, "/x").1);
        // Too long to be read whole: what lies between the two reads isn't known.
        let long = json!({"type": "attachment", "text": "x".repeat(TAIL as usize)});
        write(&p, &[opened[0].clone(), long, opened[2].clone()]);
        assert!(!claude_told(&p, "/x").1);
    }

    fn later() -> Instant {
        Instant::now() + Duration::from_secs(60)
    }

    fn write(path: &Path, lines: &[Value]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn claude_titles_prefer_the_users_then_claudes_then_the_first_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let user = |text: &str| json!({"type": "user", "cwd": "/x", "message": {"role": "user", "content": text}});
        write(
            &p,
            &[
                user("<command-name>/clear</command-name>"),
                user("Fix the login bug"),
                json!({"type": "ai-title", "aiTitle": "Login bug fix"}),
            ],
        );
        assert_eq!(claude_title(&p, "/x").as_deref(), Some("Login bug fix"));
        write(
            &p,
            &[
                user("Fix the login bug"),
                json!({"type": "ai-title", "aiTitle": "Login bug fix"}),
                json!({"type": "custom-title", "customTitle": "old"}),
                json!({"type": "custom-title", "customTitle": "Auth work"}),
            ],
        );
        assert_eq!(claude_title(&p, "/x").as_deref(), Some("Auth work"));
        write(&p, &[user("Fix the login bug")]);
        assert_eq!(claude_title(&p, "/x").as_deref(), Some("Fix the login bug"));
        // An older denrei's launch: its check prompt, and the title made of it, are left out.
        write(
            &p,
            &[
                user("[denrei abcdefghijklmnopqrstuvwxyz234567] denrei launch check."),
                json!({"type": "ai-title", "aiTitle": "denrei launch check"}),
            ],
        );
        assert_eq!(claude_title(&p, "/x"), None);
    }

    #[test]
    fn a_history_root_that_is_a_link_holds_nothing() {
        let home = tempfile::tempdir().unwrap();
        let work = std::fs::canonicalize(home.path()).unwrap().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let cwd = work.to_str().unwrap();
        let loc = Locations {
            home: home.path().into(),
            claude: home.path().join(".claude"),
            codex: home.path().join(".codex"),
        };
        let a = "0b1f6c2e-1111-4222-8333-444455556666";
        let elsewhere = home.path().join("elsewhere");
        write(
            &elsewhere.join(format!("p/{a}.jsonl")),
            &[json!({"type": "user", "cwd": cwd, "message": {"content": "linked"}})],
        );
        std::fs::create_dir_all(&loc.claude).unwrap();
        std::os::unix::fs::symlink(&elsewhere, loc.claude.join("projects")).unwrap();
        let (page, _) = claude_page(&loc, cwd, &[], None, later()).unwrap();
        assert!(page.is_empty());
        assert_eq!(claude_transcript(&loc, a), None);
        // The same tree, not linked, is read.
        std::fs::remove_file(loc.claude.join("projects")).unwrap();
        std::fs::rename(&elsewhere, loc.claude.join("projects")).unwrap();
        assert_eq!(
            claude_page(&loc, cwd, &[], None, later()).unwrap().0.len(),
            1
        );
        assert!(claude_transcript(&loc, a).is_some());

        let id = "01a29b1c-2614-7d71-9349-f4a87b8c52f6";
        let rollouts = home.path().join("rollouts");
        write(
            &rollouts.join(format!("2026/12/15/rollout-2026-12-15T00-00-00-{id}.jsonl")),
            &[json!({"type": "session_meta", "payload": {"cwd": cwd}})],
        );
        std::fs::create_dir_all(&loc.codex).unwrap();
        std::os::unix::fs::symlink(&rollouts, loc.codex.join("sessions")).unwrap();
        assert_eq!(codex_conversation_cwd(&loc, id), None);
        std::fs::remove_file(loc.codex.join("sessions")).unwrap();
        std::fs::rename(&rollouts, loc.codex.join("sessions")).unwrap();
        assert_eq!(codex_conversation_cwd(&loc, id), Some(Some(cwd.to_owned())));
    }

    #[test]
    fn claude_conversations_of_a_directory() {
        let home = tempfile::tempdir().unwrap();
        let work = home.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let work_real = std::fs::canonicalize(&work).unwrap();
        let loc = Locations {
            home: home.path().into(),
            claude: home.path().join(".claude"),
            codex: home.path().join(".codex"),
        };
        let a = "0b1f6c2e-1111-4222-8333-444455556666";
        let b = "0b1f6c2e-1111-4222-8333-444455557777";
        let cwd = work_real.to_str().unwrap();
        let proj = loc.claude.join("projects").join(project_name(cwd));
        let rec = |t: &str| json!({"type": "user", "cwd": cwd, "message": {"content": t}});
        write(&proj.join(format!("{a}.jsonl")), &[rec("first")]);
        std::thread::sleep(std::time::Duration::from_millis(20));
        write(&proj.join(format!("{b}.jsonl")), &[rec("second")]);
        write(&proj.join("not-a-session.jsonl"), &[rec("x")]);
        let other = loc.claude.join("projects/-other");
        write(
            &other.join(format!("{a}.jsonl")),
            &[json!({"type": "user", "cwd": "/elsewhere", "message": {"content": "x"}})],
        );
        // In the same project, but recorded in another directory: not this one's.
        let c = "0b1f6c2e-1111-4222-8333-444455558888";
        let gone = home.path().join("gone");
        std::fs::create_dir_all(&gone).unwrap();
        let gone = std::fs::canonicalize(&gone).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        write(
            &proj.join(format!("{c}.jsonl")),
            &[json!({"type": "user", "cwd": gone, "message": {"content": "elsewhere"}})],
        );
        // The project is the directory's by its name, though its newest transcript isn't;
        // another one by where its newest transcript ran.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let d = "0b1f6c2e-1111-4222-8333-444455559999";
        write(
            &loc.claude.join(format!("projects/-moved/{d}.jsonl")),
            &[rec("by its newest")],
        );
        // A link to a project directory, or to a transcript, isn't followed.
        let outside = home.path().join("outside");
        let e = "0b1f6c2e-1111-4222-8333-44445555aaaa";
        write(&outside.join(format!("{e}.jsonl")), &[rec("linked")]);
        std::os::unix::fs::symlink(&outside, loc.claude.join("projects/-linked")).unwrap();
        std::os::unix::fs::symlink(
            outside.join(format!("{e}.jsonl")),
            proj.join(format!("{e}.jsonl")),
        )
        .unwrap();
        let (page, next) = claude_page(&loc, cwd, &[], None, later()).unwrap();
        let got: Vec<(&str, Option<&str>)> = page
            .iter()
            .map(|p| (p.id.as_str(), p.title.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                (d, Some("by its newest")),
                (b, Some("second")),
                (a, Some("first"))
            ]
        );
        assert_eq!(claude_transcript(&loc, e), None);
        assert_eq!(next, None);
        for bad in [
            "9",
            "1|",
            "x|0b1f6c2e-1111-4222-8333-444455556666",
            "1|../a",
        ] {
            assert!(
                claude_page(&loc, cwd, &[], Some(bad), later()).is_none(),
                "{bad}"
            );
        }
        let path = claude_transcript(&loc, b).unwrap();
        assert_eq!(super::super::claude_cwd(&path), Some(cwd.to_owned()));
        assert_eq!(claude_transcript(&loc, "nope"), None);
        assert_eq!(resume_dir(cwd, cwd, &loc), Ok(cwd.to_owned()));
        assert_eq!(resume_dir("/", cwd, &loc), Err(Text::resume_other_dir()));
    }

    #[test]
    fn codex_pages_keep_the_directorys_threads() {
        let r = json!({"data": [
            {"id": "01a29b1c-2614-7d71-9349-f4a87b8c52f6", "name": null, "preview": "Review the diff\nplease",
             "updatedAt": 1797898867, "cwd": "/w"},
            {"id": "01a29b1c-2614-7d71-9349-f4a87b8c52f7", "name": "Named", "preview": "x",
             "updatedAt": 1797898000, "cwd": "/w"},
            {"id": "01a29b1c-2614-7d71-9349-f4a87b8c52f8", "preview": "[denrei abcdefghijklmnopqrstuvwxyz234567] denrei launch check.",
             "updatedAt": 1, "cwd": "/w"},
            {"id": "01a29b1c-2614-7d71-9349-f4a87b8c52fa", "name": "w", "preview": "Named by denrei",
             "updatedAt": 1, "cwd": "/w"},
            {"id": "01a29b1c-2614-7d71-9349-f4a87b8c52f9", "preview": "elsewhere", "updatedAt": 1, "cwd": "/v"},
            {"id": "bad", "preview": "x", "updatedAt": 1, "cwd": "/w"}
        ], "nextCursor": "c|1"});
        let (page, next) = codex_page(&r, &["/w"]);
        let got: Vec<(&str, Option<&str>, i64)> = page
            .iter()
            .map(|p| (&p.id[p.id.len() - 2..], p.title.as_deref(), p.updated_at))
            .collect();
        assert_eq!(
            got,
            [
                // Whole: the engine masks it before it takes the first line.
                ("f6", Some("Review the diff\nplease"), 1797898867000),
                ("f7", Some("Named"), 1797898000000),
                ("f8", None, 1000),
                // Its directory's name is no title.
                ("fa", Some("Named by denrei"), 1000),
            ]
        );
        assert_eq!(next.as_deref(), Some("c|1"));
        assert_eq!(thread_list(&["/w"], Some("c|1"))["cursor"], "c|1");
        // Codex's answer to a cursor that isn't one of its.
        assert!(cursor_rejected(
            &json!({"code": -32600, "message": "invalid cursor: garbage"})
        ));
        assert!(!cursor_rejected(
            &json!({"code": -32603, "message": "state db unavailable"})
        ));
    }

    /// A project of `n` transcripts of `cwd`, the newest first by number, each with `line`.
    fn project(loc: &Locations, cwd: &str, n: usize, line: impl Fn(usize) -> Value) {
        let dir = loc.claude.join("projects").join(project_name(cwd));
        let now = std::time::SystemTime::now();
        for i in 0..n {
            let path = dir.join(format!("{}.jsonl", numbered(i)));
            write(&path, &[line(i)]);
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(now - Duration::from_secs(i as u64))
                .unwrap();
        }
    }

    fn numbered(n: usize) -> String {
        format!("0b1f6c2e-1111-4222-8333-{n:012}")
    }

    fn lab() -> (tempfile::TempDir, Locations, String) {
        let home = tempfile::tempdir().unwrap();
        let work = std::fs::canonicalize(home.path()).unwrap().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let loc = Locations {
            home: home.path().into(),
            claude: home.path().join(".claude"),
            codex: home.path().join(".codex"),
        };
        let cwd = work.to_str().unwrap().to_owned();
        (home, loc, cwd)
    }

    #[test]
    fn a_page_opens_so_many_transcripts_and_goes_on_where_it_stopped() {
        let (_home, loc, cwd) = lab();
        // Opened and closed again, but for the last.
        let n = MAX_LOOKS + 10;
        project(&loc, &cwd, n, |i| {
            if i + 1 == n {
                json!({"type": "user", "cwd": cwd, "message": {"content": "the oldest"}})
            } else {
                json!({"type": "mode", "cwd": cwd})
            }
        });
        let page = |cursor: Option<&str>, until| {
            claude_page(&loc, &cwd, &[], cursor, until).expect("its cursor")
        };
        let (first, next) = page(None, later());
        assert_eq!(first.len(), MAX_LOOKS);
        assert!(first.iter().all(|p| p.empty));
        let (rest, end) = page(next.as_deref(), later());
        assert_eq!((rest.len(), end), (10, None));
        assert_eq!(rest[0].id, numbered(MAX_LOOKS));
        assert_eq!(rest[9].title.as_deref(), Some("the oldest"));
        // Out of time: one is read, so that the pages still get to the end.
        let (one, next) = page(None, Instant::now());
        assert_eq!(one.len(), 1);
        let (two, _) = page(next.as_deref(), Instant::now());
        assert_eq!(two[0].id, numbered(1));
    }

    #[test]
    fn a_cursor_holds_whatever_is_deleted_or_written_meanwhile() {
        let (_home, loc, cwd) = lab();
        project(
            &loc,
            &cwd,
            40,
            |i| json!({"type": "user", "cwd": cwd, "message": {"content": format!("task {i}")}}),
        );
        let (listed, next) = claude_page(&loc, &cwd, &[], None, later()).unwrap();
        let (first, next) = cut(listed, next);
        assert_eq!(first.len(), PAGE);
        // One of the first page's is deleted, the last of it included, and one is written.
        let dir = loc.claude.join("projects").join(project_name(&cwd));
        for gone in [3, PAGE - 1] {
            std::fs::remove_file(dir.join(format!("{}.jsonl", numbered(gone)))).unwrap();
        }
        write(
            &dir.join(format!("{}.jsonl", numbered(5))),
            &[json!({"type": "user", "cwd": cwd, "message": {"content": "more"}})],
        );
        let (rest, _) = claude_page(&loc, &cwd, &[], next.as_deref(), later()).unwrap();
        let ids: Vec<String> = rest.into_iter().map(|p| p.id).collect();
        assert_eq!(ids, (PAGE..40).map(numbered).collect::<Vec<_>>());
    }
}
