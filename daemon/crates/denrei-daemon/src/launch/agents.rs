//! Whether a Claude Code session is idle, right before denrei stops its process to wake it
//! (docs/spec/02-agent-adapters.md#waking-a-claude-session). A wake stops the session's
//! process and resumes it, which would end a turn that still runs, so the daemon first asks
//! Claude Code: `claude agents --json --all` prints its sessions as a JSON array, needs no
//! terminal and starts nothing.
//!
//! A background session (`--bg`) has a `state`: `working` while a turn runs; `done` (its
//! last turn ended), `blocked` (it waits for the user) or `stopped` (its process is gone)
//! when none does. A `done` one whose process still runs, idle, has its `pid` (and a
//! `status`), and is listed without `--all` too; one without a `pid` has exited. An
//! interactive one, a terminal at the Mac, has a `status`, `busy` or `idle`, and its `pid`.
//! Both carry the session id (`sessionId`).
//!
//! `blocked` is the end of a turn that asked the user something, and also a turn that waits
//! at a permission prompt or a question tool at the Mac. Only the session's transcript tells
//! them apart: a turn that ended has a last assistant message that ended it, with no tool
//! call left unanswered.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

/// How long the read may take.
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// How long reading the end of the transcript may take.
const TRANSCRIPT_TIMEOUT: Duration = Duration::from_secs(5);
/// How much of the end of a transcript is read for how its last turn ended.
const TAIL: u64 = 1024 * 1024;

/// What `claude agents` says a session is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Activity {
    /// No turn runs: each entry of the session is a background one that is done or
    /// stopped (one at least done), or `blocked` after a turn its transcript shows ended.
    Idle,
    /// Each entry of the session is a background one that is `stopped`: its process was
    /// stopped (by `claude stop`, denrei's or another's).
    Stopped,
    /// An entry is `blocked`, and the transcript doesn't show that the turn ended: it may
    /// wait at a permission prompt or a question at the Mac.
    Blocked,
    /// A turn runs: a background entry is `working`, or an interactive one `busy`.
    Busy,
    /// It is open in a terminal at the Mac (an interactive entry that isn't busy).
    AtMac,
    /// A background entry is `working`, but its transcript shows the turn ended: it is
    /// parked in a `Stop` hook (`read_parked`).
    Parked,
    /// It can't be told; why, for the log.
    Unknown(String),
}

/// What output `out` of `claude agents --json --all` says of the session with id `uuid`.
/// A turn running wins over anything else; a session that isn't listed, an entry of a
/// kind or state not known here, an entry that names no session (or an empty one) but may
/// be running (it may be this one), or output that isn't such a list can't be told.
pub fn parse(out: &[u8], uuid: &str) -> Activity {
    let Ok(Value::Array(entries)) = serde_json::from_slice::<Value>(out) else {
        return Activity::Unknown("claude agents didn't print a JSON array".into());
    };
    let mut mine = Vec::new();
    let mut unnamed = None;
    for e in &entries {
        match e.get("sessionId").and_then(Value::as_str) {
            Some(id) if id.eq_ignore_ascii_case(uuid) => mine.push(e),
            Some(id) if !id.is_empty() => {}
            // A background session that is over can't be running this one's turn.
            _ if field(e, "kind") == Some("background")
                && matches!(field(e, "state"), Some("done" | "stopped")) => {}
            _ => unnamed = Some("claude agents lists a session it doesn't name".to_owned()),
        }
    }
    if mine.is_empty() {
        return Activity::Unknown(
            unnamed.unwrap_or_else(|| "claude agents doesn't list the session".into()),
        );
    }
    let mut busy = false;
    let mut at_mac = false;
    let mut blocked = false;
    let mut done = false;
    let mut unknown = unnamed;
    for e in mine {
        match (field(e, "kind"), field(e, "state"), field(e, "status")) {
            (Some("background"), Some("working"), _) => busy = true,
            (Some("background"), Some("done"), _) => done = true,
            (Some("background"), Some("stopped"), _) => {}
            (Some("background"), Some("blocked"), _) => blocked = true,
            (Some("interactive"), _, Some("busy")) => busy = true,
            (Some("interactive"), _, _) => at_mac = true,
            (kind, state, status) => {
                unknown = Some(format!(
                    "claude agents lists it as kind {kind:?}, state {state:?}, status {status:?}"
                ));
            }
        }
    }
    if busy {
        Activity::Busy
    } else if at_mac {
        Activity::AtMac
    } else if let Some(why) = unknown {
        Activity::Unknown(why)
    } else if blocked {
        Activity::Blocked
    } else if done {
        Activity::Idle
    } else {
        Activity::Stopped
    }
}

/// For session `uuid` (of an ended launch, or one a wake stops): whether output `out` of
/// `claude agents --json --all` shows a process of it that may run. An interactive entry
/// may (it is open in a terminal); so may a background one that is `working`, whatever
/// else is known; so may any other background one that isn't `done` or `stopped`, unless
/// the background service doesn't run (`service_gone`: one Claude Code retired still reads
/// `blocked`); and so may an entry that names no session (it may be this one). A session
/// not listed runs nothing. `None`: output that isn't a JSON array.
pub fn may_run(out: &[u8], uuid: &str, service_gone: bool) -> Option<bool> {
    let Ok(Value::Array(entries)) = serde_json::from_slice::<Value>(out) else {
        return None;
    };
    Some(entries.iter().any(|e| {
        let named = e.get("sessionId").and_then(Value::as_str);
        if named.is_some_and(|id| !id.is_empty() && !id.eq_ignore_ascii_case(uuid)) {
            return false;
        }
        match (field(e, "kind"), field(e, "state")) {
            (Some("background"), Some("done" | "stopped")) => false,
            (Some("background"), Some("working")) => true,
            (Some("background"), _) => !service_gone,
            _ => true,
        }
    }))
}

/// Whether `out` is what `claude agents --json --all` prints: a JSON array.
pub fn is_roster(out: &[u8]) -> bool {
    matches!(serde_json::from_slice::<Value>(out), Ok(Value::Array(_)))
}

/// For session `uuid` to resume: whether output `out` of `claude agents --json --all`
/// shows a process of it that may run (`may_run`) or that is there, idle: a background
/// entry `done` with a `pid` or a `status`. Claude Code resumes a session whose process is
/// there as a copy. With the background service known gone (`service_gone`, read after
/// `out`), no background process of it is there: only a `working` entry, or an
/// interactive one, is in use. `None`: output that isn't a JSON array.
pub fn in_use(out: &[u8], uuid: &str, service_gone: bool) -> Option<bool> {
    let runs = may_run(out, uuid, service_gone)?;
    if service_gone {
        return Some(runs);
    }
    let Ok(Value::Array(entries)) = serde_json::from_slice::<Value>(out) else {
        return None;
    };
    Some(
        runs || entries.iter().any(|e| {
            e.get("sessionId")
                .and_then(Value::as_str)
                .is_some_and(|id| id.eq_ignore_ascii_case(uuid))
                && field(e, "kind") == Some("background")
                && alive(e)
        }),
    )
}

/// Whether output `out` of `claude agents --json --all` lists session `uuid` as a
/// background session: Claude Code keeps the options it was started with, and
/// `claude --bg --resume` of it with any flag starts a copy.
pub fn is_background(out: &[u8], uuid: &str) -> bool {
    let Ok(Value::Array(entries)) = serde_json::from_slice::<Value>(out) else {
        return false;
    };
    entries.iter().any(|e| {
        e.get("sessionId")
            .and_then(Value::as_str)
            .is_some_and(|id| id.eq_ignore_ascii_case(uuid))
            && field(e, "kind") == Some("background")
    })
}

/// A `done` entry whose process is still there: it has a `pid`, or a `status` (which only
/// a running process reports).
fn alive(e: &Value) -> bool {
    e.get("pid").is_some_and(|p| !p.is_null()) || e.get("status").is_some_and(|s| !s.is_null())
}

fn field<'a>(e: &'a Value, k: &str) -> Option<&'a str> {
    e.get(k).and_then(Value::as_str)
}

/// Whether the end of transcript `tail` (whole JSON lines) shows that the session's last
/// turn ended: its last message (a user's or the assistant's, not a subagent's) is the
/// assistant's, calls no tool, and either ended the turn (`stop_reason` `end_turn`) or is
/// followed by the record Claude Code writes when a turn is over (the `Stop` hooks'
/// summary, or the turn's duration). `None`: a line after the last message, or before any,
/// isn't JSON (damaged, or still being written), so it can't be told.
pub fn turn_ended(tail: &[u8]) -> Option<bool> {
    let mut over = false;
    let mut damaged = false;
    for line in tail.split(|b| *b == b'\n').rev() {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            // It may be the record that tells.
            damaged = true;
            continue;
        };
        if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        match field(&v, "type") {
            Some("system") => {
                if matches!(
                    field(&v, "subtype"),
                    Some("stop_hook_summary" | "turn_duration")
                ) {
                    over = true;
                }
            }
            Some("assistant") if !damaged => {
                let Some(m) = v.get("message") else {
                    return Some(false);
                };
                let calls = m
                    .get("content")
                    .and_then(Value::as_array)
                    .is_some_and(|c| c.iter().any(|b| field(b, "type") == Some("tool_use")));
                return Some(!calls && (over || field(m, "stop_reason") == Some("end_turn")));
            }
            // A prompt, or a tool's result: the turn went on after it.
            Some("user") if !damaged => return Some(false),
            Some("assistant" | "user") => return None,
            _ => {}
        }
    }
    (!damaged).then_some(false)
}

/// Reads the last part of the transcript at `path`, if it is a regular file, from the
/// start of a line. Opened without blocking, so a path that names a pipe can't hold it.
fn read_tail(path: &Path) -> Option<Vec<u8>> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let start = meta.len().saturating_sub(TAIL);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut out = Vec::new();
    f.take(TAIL).read_to_end(&mut out).ok()?;
    // A line cut by where the read began.
    if start > 0 {
        let first = out
            .iter()
            .position(|b| *b == b'\n')
            .map_or(out.len(), |i| i + 1);
        out.drain(..first);
    }
    Some(out)
}

/// Reads what Claude Code command `bin` says of session `uuid`, within `TIMEOUT`, by the
/// caller that holds one of the runner's places. A `blocked` session is idle when its
/// transcript at `transcript` shows that its last turn ended; it can't be told when the
/// transcript's end is damaged, or isn't read within `TRANSCRIPT_TIMEOUT`.
pub async fn read(bin: &Path, uuid: &str, transcript: Option<&Path>) -> Activity {
    read_with(bin, uuid, transcript, false).await
}

/// Like `read`, for a session the daemon holds in its `Stop` hook: when every entry of it
/// is a background one and one is `working`, a transcript that shows the turn ended makes it
/// `Parked` (the hook keeps the turn open); one that shows anything else, `Busy`.
pub async fn read_parked(bin: &Path, uuid: &str, transcript: Option<&Path>) -> Activity {
    read_with(bin, uuid, transcript, true).await
}

async fn read_with(bin: &Path, uuid: &str, transcript: Option<&Path>, parked: bool) -> Activity {
    let (activity, out) =
        match super::models::run_in_place(bin, &["agents", "--json", "--all"], TIMEOUT).await {
            Ok(out) => (parse(&out, uuid), out),
            Err(e) => return Activity::Unknown(format!("claude agents: {e}")),
        };
    let to_check = match activity {
        Activity::Blocked => true,
        Activity::Busy => parked && only_in_background(&out, uuid),
        _ => false,
    };
    if !to_check {
        return activity;
    }
    let path = transcript.map(Path::to_owned);
    let read = tokio::task::spawn_blocking(move || {
        path.as_deref().and_then(read_tail).map(|t| turn_ended(&t))
    });
    let (ended, not) = if activity == Activity::Busy {
        (Activity::Parked, Activity::Busy)
    } else {
        (Activity::Idle, Activity::Blocked)
    };
    match tokio::time::timeout(TRANSCRIPT_TIMEOUT, read).await {
        Ok(Ok(Some(Some(true)))) => ended,
        // No transcript, or one that shows no end of the turn.
        Ok(Ok(None | Some(Some(false)))) => not,
        Ok(Ok(Some(None))) => Activity::Unknown("the end of its transcript is damaged".into()),
        Ok(Err(_)) | Err(_) => Activity::Unknown("its transcript couldn't be read in time".into()),
    }
}

/// Whether every entry of session `uuid` in `out` is a background one, and none is
/// interactive.
fn only_in_background(out: &[u8], uuid: &str) -> bool {
    let Ok(Value::Array(entries)) = serde_json::from_slice::<Value>(out) else {
        return false;
    };
    let mine: Vec<&Value> = entries
        .iter()
        .filter(|e| {
            e.get("sessionId")
                .and_then(Value::as_str)
                .is_some_and(|id| id.eq_ignore_ascii_case(uuid))
        })
        .collect();
    !mine.is_empty() && mine.iter().all(|e| field(e, "kind") == Some("background"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const UUID: &str = "6957dcd3-a1a2-45c8-8a1a-d00a968439f3";

    /// What `claude agents --json --all` printed on a Mac with a few background sessions
    /// and two terminals (directories and names shortened).
    fn sample(state_of_mine: &str) -> String {
        format!(
            r#"[
  {{"id":"0ace83dc","cwd":"/Users/u/a","kind":"background","startedAt":1797588983708,"sessionId":"0ace83dc-9bc1-486a-a683-8b4aa9882db0","name":"a","state":"done"}},
  {{"id":"4482226a","cwd":"/Users/u/b","kind":"background","startedAt":1797644551739,"sessionId":"4482226a-42bf-44c3-9577-887955f1e4e8","name":"b","state":"stopped"}},
  {{"pid":64150,"cwd":"/Users/u/c","kind":"interactive","startedAt":1797698408667,"sessionId":"0f6cc522-385f-5f7c-8370-59a822e52202","name":"c","status":"busy"}},
  {{"pid":85736,"cwd":"/Users/u/d","kind":"interactive","startedAt":1797772864635,"sessionId":"185f47ca-db49-4aaf-bd17-7cfd3957c335","name":"d","status":"idle"}},
  {{"id":"6957dcd3","cwd":"/Users/u/e","kind":"background","startedAt":1797809085688,"sessionId":"{UUID}","name":"e","state":"{state_of_mine}"}}
]"#
        )
    }

    #[test]
    fn a_background_session_is_idle_once_its_turn_is_over() {
        assert_eq!(parse(sample("blocked").as_bytes(), UUID), Activity::Blocked);
        assert_eq!(parse(sample("done").as_bytes(), UUID), Activity::Idle);
        // Its process was stopped: told apart, since who stopped it matters.
        assert_eq!(parse(sample("stopped").as_bytes(), UUID), Activity::Stopped);
        // A process stopped and another whose turn is over: idle.
        let both = format!(
            r#"[{{"id":"6957dcd3","kind":"background","sessionId":"{UUID}","state":"stopped"}},
               {{"id":"6957dcd3","kind":"background","sessionId":"{UUID}","state":"done"}}]"#
        );
        assert_eq!(parse(both.as_bytes(), UUID), Activity::Idle);
        // The id is compared whatever its case.
        assert_eq!(
            parse(sample("done").as_bytes(), &UUID.to_uppercase()),
            Activity::Idle
        );
        assert_eq!(parse(sample("working").as_bytes(), UUID), Activity::Busy);
    }

    #[test]
    fn what_isnt_known_is_not_idle() {
        assert!(matches!(
            parse(sample("compacting").as_bytes(), UUID),
            Activity::Unknown(_)
        ));
        // Not listed: the other sessions say nothing of this one.
        assert!(matches!(
            parse(
                sample("done").as_bytes(),
                "b3372839-fda9-47d8-b7f2-3e6aa5b5761c"
            ),
            Activity::Unknown(_)
        ));
        for out in [
            &b""[..],
            b"Usage: claude agents [options]",
            b"{\"sessions\": []}",
            b"[",
        ] {
            assert!(matches!(parse(out, UUID), Activity::Unknown(_)), "{out:?}");
        }
        let odd = format!(r#"[{{"kind":"cloud","sessionId":"{UUID}","state":"done"}}]"#);
        assert!(matches!(parse(odd.as_bytes(), UUID), Activity::Unknown(_)));
        let no_state = format!(r#"[{{"kind":"background","sessionId":"{UUID}"}}]"#);
        assert!(matches!(
            parse(no_state.as_bytes(), UUID),
            Activity::Unknown(_)
        ));
    }

    #[test]
    fn a_terminal_on_the_same_session_counts() {
        let both = |status: &str, state: &str| {
            format!(
                r#"[{{"id":"6957dcd3","kind":"background","sessionId":"{UUID}","state":"{state}"}},
                   {{"pid":1,"kind":"interactive","sessionId":"{UUID}","status":"{status}"}}]"#
            )
        };
        assert_eq!(
            parse(both("idle", "done").as_bytes(), UUID),
            Activity::AtMac
        );
        assert_eq!(parse(both("busy", "done").as_bytes(), UUID), Activity::Busy);
        // A turn running wins over what can't be told.
        assert_eq!(
            parse(both("busy", "compacting").as_bytes(), UUID),
            Activity::Busy
        );
        assert_eq!(
            parse(both("idle", "working").as_bytes(), UUID),
            Activity::Busy
        );
    }

    #[test]
    fn a_session_it_doesnt_name_may_be_this_one() {
        // A row with no session id that may run: the session's own entry says nothing.
        let mixed = format!(
            r#"[{{"id":"6957dcd3","kind":"background","sessionId":"{UUID}","state":"done"}},
               {{"id":"77777777","kind":"background","state":"working"}}]"#
        );
        assert!(matches!(
            parse(mixed.as_bytes(), UUID),
            Activity::Unknown(_)
        ));
        let terminal = format!(
            r#"[{{"id":"6957dcd3","kind":"background","sessionId":"{UUID}","state":"done"}},
               {{"pid":1,"kind":"interactive","sessionId":null,"status":"idle"}}]"#
        );
        assert!(matches!(
            parse(terminal.as_bytes(), UUID),
            Activity::Unknown(_)
        ));
        let not_an_entry = format!(
            r#"[{{"id":"6957dcd3","kind":"background","sessionId":"{UUID}","state":"done"}}, 7]"#
        );
        assert!(matches!(
            parse(not_an_entry.as_bytes(), UUID),
            Activity::Unknown(_)
        ));
        // Nor one whose session id is empty.
        let empty = format!(
            r#"[{{"id":"6957dcd3","kind":"background","sessionId":"{UUID}","state":"done"}},
               {{"id":"77777777","kind":"background","sessionId":"","state":"working"}}]"#
        );
        assert!(matches!(
            parse(empty.as_bytes(), UUID),
            Activity::Unknown(_)
        ));
        // One that is over can't be.
        let over = format!(
            r#"[{{"id":"6957dcd3","kind":"background","sessionId":"{UUID}","state":"done"}},
               {{"id":"77777777","kind":"background","state":"stopped"}}]"#
        );
        assert_eq!(parse(over.as_bytes(), UUID), Activity::Idle);
        // A turn running wins all the same.
        let running = format!(
            r#"[{{"id":"6957dcd3","kind":"background","sessionId":"{UUID}","state":"working"}},
               {{"id":"77777777","kind":"background","state":"working"}}]"#
        );
        assert_eq!(parse(running.as_bytes(), UUID), Activity::Busy);
    }

    #[test]
    fn an_ended_session_may_run_only_if_something_of_it_is_listed_running() {
        let entry = |kind: &str, field: &str, value: &str| {
            format!(r#"[{{"kind":"{kind}","sessionId":"{UUID}","{field}":"{value}"}}]"#)
        };
        for (out, gone, runs) in [
            (entry("background", "state", "done"), false, false),
            (entry("background", "state", "stopped"), false, false),
            (entry("background", "state", "working"), false, true),
            (entry("background", "state", "blocked"), false, true),
            // Retired with its service: it still reads blocked.
            (entry("background", "state", "blocked"), true, false),
            // A turn shown running wins over a supervisor that seems gone.
            (entry("background", "state", "working"), true, true),
            (entry("interactive", "status", "idle"), true, true),
            ("[]".to_owned(), false, false),
            // Other sessions, running or not, say nothing of it.
            (sample("done"), false, false),
        ] {
            assert_eq!(
                may_run(out.as_bytes(), UUID, gone),
                Some(runs),
                "{out} {gone}"
            );
        }
        assert_eq!(may_run(b"oops", UUID, true), None);
    }

    #[test]
    fn a_session_to_resume_is_in_use_while_its_process_is_there() {
        let done = |extra: &str| {
            format!(r#"[{{"kind":"background","sessionId":"{UUID}","state":"done"{extra}}}]"#)
        };
        // Its last turn ended, and its process exited (listed only with `--all`).
        assert_eq!(in_use(done("").as_bytes(), UUID, false), Some(false));
        // Its process is still there, idle.
        assert_eq!(
            in_use(
                done(r#","status":"idle","pid":34300"#).as_bytes(),
                UUID,
                false
            ),
            Some(true)
        );
        assert_eq!(
            in_use(done(r#","pid":34300"#).as_bytes(), UUID, false),
            Some(true)
        );
        // Whatever may run is in use too, the background service taken as running.
        let blocked =
            format!(r#"[{{"kind":"background","sessionId":"{UUID}","state":"blocked"}}]"#);
        assert_eq!(in_use(blocked.as_bytes(), UUID, false), Some(true));
        // Retired with its service: it still reads blocked, but nothing of it is there.
        assert_eq!(in_use(blocked.as_bytes(), UUID, true), Some(false));
        assert_eq!(
            in_use(done(r#","pid":34300"#).as_bytes(), UUID, true),
            Some(false)
        );
        let working =
            format!(r#"[{{"kind":"background","sessionId":"{UUID}","state":"working"}}]"#);
        assert_eq!(in_use(working.as_bytes(), UUID, true), Some(true));
        let at_mac = format!(r#"[{{"kind":"interactive","sessionId":"{UUID}","status":"idle"}}]"#);
        assert_eq!(in_use(at_mac.as_bytes(), UUID, false), Some(true));
        assert_eq!(in_use(at_mac.as_bytes(), UUID, true), Some(true));
        let stopped =
            format!(r#"[{{"kind":"background","sessionId":"{UUID}","state":"stopped"}}]"#);
        assert_eq!(in_use(stopped.as_bytes(), UUID, false), Some(false));
        // Another session's process says nothing of it.
        let other = r#"[{"kind":"background","sessionId":"0b1f6c2e-1111-4222-8333-444455556666","state":"done","pid":1}]"#;
        assert_eq!(in_use(other.as_bytes(), UUID, false), Some(false));
        assert_eq!(in_use(b"oops", UUID, false), None);
    }

    /// The end of a transcript, in the shape Claude Code writes it (contents shortened):
    /// `last` are the records after the prompt.
    fn transcript(last: &[&str]) -> String {
        let mut lines = vec![
            r#"{"type":"api-request-blob","blob":"xxxxxxxx"}"#.to_owned(),
            r#"{"type":"user","message":{"role":"user","content":"do it"},"isSidechain":false}"#
                .to_owned(),
        ];
        lines.extend(last.iter().map(|l| (*l).to_owned()));
        lines.join("\n") + "\n"
    }

    const THINKING: &str = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":""}],"stop_reason":"end_turn"},"isSidechain":false}"#;
    const ANSWER: &str = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Which one?"}],"stop_reason":"end_turn"},"isSidechain":false}"#;
    const ANSWER_UNKNOWN_END: &str = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Which one?"}],"stop_reason":null},"isSidechain":false}"#;
    const CALL: &str = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"rm -rf build"}}],"stop_reason":"tool_use"},"isSidechain":false}"#;
    const RESULT: &str = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"ok"}]},"isSidechain":false}"#;
    const SUMMARY: &str =
        r#"{"type":"system","subtype":"stop_hook_summary","hookCount":1,"isSidechain":false}"#;
    const DURATION: &str =
        r#"{"type":"system","subtype":"turn_duration","durationMs":4000,"isSidechain":false}"#;
    const LAST_PROMPT: &str = r#"{"type":"last-prompt","lastPrompt":"do it"}"#;
    const SUBAGENT: &str = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"found it"}],"stop_reason":"end_turn"},"isSidechain":true}"#;

    #[test]
    fn a_turn_that_ended_shows_in_its_transcript() {
        // As a turn that asked something ends (what `blocked` showed after a `Stop` hook
        // that waited returned with the daemon).
        for last in [
            &[THINKING, ANSWER, SUMMARY, DURATION, LAST_PROMPT][..],
            &[ANSWER][..],
            &[ANSWER_UNKNOWN_END, SUMMARY][..],
            &[CALL, RESULT, ANSWER, DURATION][..],
        ] {
            assert_eq!(
                turn_ended(transcript(last).as_bytes()),
                Some(true),
                "{last:?}"
            );
        }
        // Damaged before the last message: that doesn't matter.
        let t = transcript(&[THINKING, ANSWER, SUMMARY]);
        assert_eq!(turn_ended(&t.as_bytes()[20..]), Some(true));
    }

    #[test]
    fn a_turn_that_may_still_run_doesnt() {
        for last in [
            // A tool call waiting for its permission prompt (or a question tool's answer).
            &[CALL][..],
            &[CALL, SUMMARY][..],
            &[ANSWER, CALL][..],
            // Its result came: the turn went on.
            &[CALL, RESULT][..],
            // Just prompted.
            &[][..],
            // How it ended isn't written.
            &[ANSWER_UNKNOWN_END][..],
            // A subagent's reply isn't the turn's.
            &[CALL, SUBAGENT][..],
        ] {
            assert_eq!(
                turn_ended(transcript(last).as_bytes()),
                Some(false),
                "{last:?}"
            );
        }
        assert_eq!(turn_ended(b""), Some(false));
    }

    #[test]
    fn a_damaged_end_cant_tell() {
        // A record after the last message that isn't JSON (cut, or still being written) may
        // be the prompt or the tool call that tells: an older end of a turn doesn't count.
        for last in [
            &[ANSWER, SUMMARY, r#"{"type":"user","message":{"role":"us"#][..],
            &[
                ANSWER,
                r#"{"type":"assistant","message":{"content":[{"type":"tool_u"#,
            ][..],
            &[ANSWER, "\u{0}\u{1}garbage", DURATION][..],
        ] {
            assert_eq!(turn_ended(transcript(last).as_bytes()), None, "{last:?}");
        }
        assert_eq!(turn_ended(b"not json\n"), None);
    }

    fn fake_claude(dir: &Path, out: &str) -> std::path::PathBuf {
        let bin = dir.join("claude");
        let file = dir.join("out.json");
        std::fs::write(&file, out).unwrap();
        let log = dir.join("args");
        std::fs::write(
            &bin,
            format!(
                "#!/bin/sh\necho \"$@\" > '{}'\ncat '{}'\n",
                log.display(),
                file.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin
    }

    #[tokio::test]
    async fn read_runs_claude_agents() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_claude(tmp.path(), &sample("done"));
        assert_eq!(read(&bin, UUID, None).await, Activity::Idle);
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("args"))
                .unwrap()
                .trim(),
            "agents --json --all"
        );
        // A failure can't be told from a session that runs.
        std::fs::write(&bin, "#!/bin/sh\nexit 1\n").unwrap();
        assert!(matches!(read(&bin, UUID, None).await, Activity::Unknown(_)));
        assert!(matches!(
            read(&tmp.path().join("missing"), UUID, None).await,
            Activity::Unknown(_)
        ));
    }

    #[tokio::test]
    async fn blocked_is_idle_only_when_the_transcript_shows_the_turn_ended() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_claude(tmp.path(), &sample("blocked"));
        let path = tmp.path().join("t.jsonl");
        std::fs::write(&path, transcript(&[THINKING, ANSWER, SUMMARY])).unwrap();
        assert_eq!(read(&bin, UUID, Some(&path)).await, Activity::Idle);
        std::fs::write(&path, transcript(&[CALL])).unwrap();
        assert_eq!(read(&bin, UUID, Some(&path)).await, Activity::Blocked);
        // No transcript, or none to read: nothing shows it.
        assert_eq!(read(&bin, UUID, None).await, Activity::Blocked);
        assert_eq!(
            read(&bin, UUID, Some(&tmp.path().join("gone.jsonl"))).await,
            Activity::Blocked
        );
        assert_eq!(read(&bin, UUID, Some(tmp.path())).await, Activity::Blocked);
        // A damaged end: can't be told.
        std::fs::write(&path, transcript(&[ANSWER, SUMMARY, "{\"type\":\"us"])).unwrap();
        assert!(matches!(
            read(&bin, UUID, Some(&path)).await,
            Activity::Unknown(_)
        ));
        // A pipe in its place doesn't hold the read.
        let fifo = tmp.path().join("fifo.jsonl");
        let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert_eq!(read(&bin, UUID, Some(&fifo)).await, Activity::Blocked);
        // A large transcript: only its end is read.
        let mut big = "x".repeat(3 * TAIL as usize);
        big.push('\n');
        big.push_str(&transcript(&[ANSWER, DURATION]));
        std::fs::write(&path, big).unwrap();
        assert_eq!(read(&bin, UUID, Some(&path)).await, Activity::Idle);
    }

    #[tokio::test]
    async fn working_in_a_held_stop_hook_is_parked_once_the_turn_ended() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_claude(tmp.path(), &sample("working"));
        let path = tmp.path().join("t.jsonl");
        std::fs::write(&path, transcript(&[ANSWER, DURATION])).unwrap();
        assert_eq!(read_parked(&bin, UUID, Some(&path)).await, Activity::Parked);
        // Only for a read that asks: otherwise it is busy.
        assert_eq!(read(&bin, UUID, Some(&path)).await, Activity::Busy);
        // A turn that goes on, or no transcript to show it ended: busy.
        std::fs::write(&path, transcript(&[CALL])).unwrap();
        assert_eq!(read_parked(&bin, UUID, Some(&path)).await, Activity::Busy);
        assert_eq!(read_parked(&bin, UUID, None).await, Activity::Busy);
        // Also open in a terminal at the Mac: not parked.
        std::fs::write(&path, transcript(&[ANSWER, DURATION])).unwrap();
        let both = sample("working").replace(
            "\"sessionId\":\"185f47ca-db49-4aaf-bd17-7cfd3957c335\"",
            &format!("\"sessionId\":\"{UUID}\""),
        );
        let bin = fake_claude(tmp.path(), &both);
        assert_ne!(read_parked(&bin, UUID, Some(&path)).await, Activity::Parked);
    }
}
