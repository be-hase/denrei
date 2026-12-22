//! Whether a Claude Code conversation is in use by a process denrei doesn't run, from
//! `claude agents --json --all` (docs/spec/02-agent-adapters.md#resuming-a-conversation):
//! it prints Claude Code's sessions as a JSON array, needs no terminal and starts nothing.
//!
//! A background session (`--bg`) has a `state`: `working` while a turn runs; `done` (its
//! last turn ended), `blocked` (it waits for the user) or `stopped` (its process is gone)
//! when none does. A `done` one whose process still runs, idle, has its `pid` (and a
//! `status`), and is listed without `--all` too; one without a `pid` has exited. An
//! interactive one, a terminal at the Mac, has a `status`, `busy` or `idle`, and its `pid`.
//! Both carry the session id (`sessionId`).

use std::time::Duration;

use serde_json::Value;

/// How long the read may take.
pub const TIMEOUT: Duration = Duration::from_secs(10);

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

/// A `done` entry whose process is still there: it has a `pid`, or a `status` (which only
/// a running process reports).
fn alive(e: &Value) -> bool {
    e.get("pid").is_some_and(|p| !p.is_null()) || e.get("status").is_some_and(|s| !s.is_null())
}

fn field<'a>(e: &'a Value, k: &str) -> Option<&'a str> {
    e.get(k).and_then(Value::as_str)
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
}
