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
//!
//! It doesn't say what started an interactive one, so Claude Code's session records are read
//! beside it (`with_records`): an idle process of the Claude desktop app doesn't count.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use serde_json::Value;

use crate::owned::mac::{Live, MacHold, Seen, held_in, idle_apps};

/// How long the read may take.
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// What `claude agents --json --all` printed, by session: which conversations are in use.
#[derive(Debug, Clone, Default)]
pub struct Roster {
    /// The sessions (in lower case) with a process that may run, or that is there, and the
    /// pid of each such process, where one is listed.
    in_use: HashMap<String, Vec<Option<u32>>>,
    /// Who has a conversation at the Mac, as the session records say (`with_records`).
    holds: HashMap<String, MacHold>,
    /// An entry that may run names no session: it may be any.
    unnamed: bool,
}

impl Roster {
    /// Reads the output `out`; `None`: it isn't a JSON array.
    ///
    /// An entry may run when it is an interactive one (it is open in a terminal), a
    /// background one that is `working`, whatever else is known, and any other background
    /// one that isn't `done` or `stopped`, unless the background service doesn't run
    /// (`service_gone`, read after `out`: one Claude Code retired still reads `blocked`).
    /// Claude Code resumes a session whose process is there, idle, as a copy: so a background
    /// entry `done` with a `pid` or a `status` is in use too, unless the service is gone.
    pub fn new(out: &[u8], service_gone: bool) -> Option<Self> {
        let Ok(Value::Array(entries)) = serde_json::from_slice::<Value>(out) else {
            return None;
        };
        let mut roster = Self::default();
        for e in &entries {
            let named = field(e, "sessionId").filter(|id| !id.is_empty());
            let runs = match (field(e, "kind"), field(e, "state")) {
                (Some("background"), Some("done" | "stopped")) => {
                    named.is_some() && !service_gone && alive(e)
                }
                (Some("background"), Some("working")) => true,
                (Some("background"), _) => !service_gone,
                _ => true,
            };
            match named {
                _ if !runs => {}
                Some(id) => {
                    let pid = e.get("pid").and_then(Value::as_u64);
                    roster
                        .in_use
                        .entry(id.to_ascii_lowercase())
                        .or_default()
                        .push(pid.and_then(|p| u32::try_from(p).ok()));
                }
                None => roster.unnamed = true,
            }
        }
        Some(roster)
    }

    /// Adds what the session records (`records`) say of conversations `uuids`: a process of
    /// the desktop app that holds nothing isn't counted, and who has each of the others.
    /// `ours`: the daemon's own processes. May read transcripts: call it off the engine lock.
    pub fn with_records(
        mut self,
        records: Option<&[Live]>,
        uuids: &HashSet<String>,
        ours: &[u32],
    ) -> Self {
        let idle = idle_apps(records.unwrap_or_default(), uuids);
        for pids in self.in_use.values_mut() {
            pids.retain(|p| p.is_none_or(|p| !idle.contains(&p)));
        }
        self.in_use.retain(|_, pids| !pids.is_empty());
        for id in uuids {
            if let Seen::Held(h) = held_in(records, id, ours) {
                self.holds.insert(id.to_ascii_lowercase(), h);
            }
        }
        self
    }

    /// As if the session records said that `hold` has conversation `uuid`.
    #[cfg(test)]
    pub fn held(mut self, uuid: &str, hold: MacHold) -> Self {
        self.holds.insert(uuid.to_owned(), hold);
        self
    }

    /// Whether something of conversation `uuid` may run, or is there. One not listed runs
    /// nothing.
    pub fn in_use(&self, uuid: &str) -> bool {
        let id = uuid.to_ascii_lowercase();
        self.unnamed || self.in_use.contains_key(&id) || self.holds.contains_key(&id)
    }

    /// Whether process `pid` is all that has conversation `uuid`.
    pub fn only(&self, uuid: &str, pid: u32) -> bool {
        let listed = self.in_use.get(&uuid.to_ascii_lowercase());
        !self.unnamed && listed.is_none_or(|pids| pids.iter().all(|p| *p == Some(pid)))
    }

    /// Who has conversation `uuid` at the Mac, as far as the session records say.
    pub fn hold(&self, uuid: &str) -> Option<MacHold> {
        self.holds.get(&uuid.to_ascii_lowercase()).cloned()
    }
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

    fn in_use(out: &[u8], uuid: &str, service_gone: bool) -> Option<bool> {
        Roster::new(out, service_gone).map(|r| r.in_use(uuid))
    }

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
                in_use(out.as_bytes(), UUID, gone),
                Some(runs),
                "{out} {gone}"
            );
        }
        // An entry that names no session may be any.
        let unnamed = br#"[{"kind":"interactive","status":"busy"}]"#;
        assert_eq!(in_use(unnamed, UUID, true), Some(true));
        assert_eq!(in_use(b"oops", UUID, true), None);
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

    /// The Claude desktop app shows a conversation: `claude agents` lists its process as it
    /// does a terminal's.
    #[test]
    fn an_idle_desktop_app_doesnt_count_but_a_terminal_does() {
        const OTHER: &str = "0b1f6c2e-1111-4222-8333-444455556666";
        let me = std::process::id();
        let out = format!(
            r#"[{{"pid":{me},"kind":"interactive","sessionId":"{UUID}","status":"idle"}},
                {{"pid":1,"kind":"interactive","sessionId":"{OTHER}","status":"idle"}}]"#
        );
        let live = |pid: u32, id: &str, entrypoint: &str, status: &str| Live {
            pid,
            conversation: Some(id.into()),
            kind: Some("interactive".into()),
            entrypoint: Some(entrypoint.into()),
            status: Some(status.into()),
            ..Live::default()
        };
        let ids: HashSet<String> = [UUID.to_owned(), OTHER.to_owned()].into();
        let read = |records: Option<&[Live]>, ours: &[u32]| {
            Roster::new(out.as_bytes(), false)
                .unwrap()
                .with_records(records, &ids, ours)
        };
        let terminal = live(1, OTHER, "cli", "idle");
        let idle = [live(me, UUID, "claude-desktop", "idle"), terminal.clone()];
        let r = read(Some(&idle), &[]);
        assert!(!r.in_use(UUID) && r.hold(UUID).is_none());
        assert!(r.in_use(OTHER) && r.hold(OTHER) == Some(MacHold::TERMINAL));
        let busy = [live(me, UUID, "claude-desktop", "busy"), terminal];
        let r = read(Some(&busy), &[]);
        assert!(r.in_use(UUID) && r.hold(UUID) == Some(MacHold::APP));
        // Its records unread, every process listed counts.
        let r = read(None, &[]);
        assert!(r.in_use(UUID) && r.hold(UUID).is_none());
    }
}
