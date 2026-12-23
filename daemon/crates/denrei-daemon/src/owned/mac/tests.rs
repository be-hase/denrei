use super::*;
use serde_json::json;

const ID: &str = "b3372839-fda9-47d8-b7f2-3e6aa5b5761c";
/// When the processes of these tests started: a different one for each test that has an idle
/// desktop process looked into, since what was read is kept by it.
const STARTED: i64 = 1_798_036_503_000;

/// Claude Code's directory, with one session record of this test's own process.
struct Mac {
    dir: tempfile::TempDir,
}

impl Mac {
    fn new(record: Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("sessions")).unwrap();
        std::fs::create_dir_all(dir.path().join("projects/p")).unwrap();
        let mac = Self { dir };
        mac.record(record);
        mac
    }

    fn record(&self, extra: Value) {
        let me = std::process::id();
        let mut record = json!({"pid": me, "sessionId": ID, "kind": "interactive",
            "startedAt": STARTED, "statusUpdatedAt": STARTED});
        for (k, v) in extra.as_object().unwrap() {
            record[k] = v.clone();
        }
        let path = self.dir.path().join(format!("sessions/{me}.json"));
        std::fs::write(path, record.to_string()).unwrap();
    }

    fn write(&self, lines: &[Value]) {
        use std::io::Write;
        let path = self.dir.path().join(format!("projects/p/{ID}.jsonl"));
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
    }

    fn live(&self) -> Live {
        let mut all = live_records(&self.dir.path().join("sessions")).unwrap();
        assert_eq!(all.len(), 1);
        all.remove(0)
    }

    fn seen(&self) -> Seen {
        held_elsewhere(&self.dir.path().join("sessions"), ID, &[])
    }

    /// What its transcript has under way at `now`, read from its start.
    fn under_way(&self, now: i64) -> bool {
        let mut work = Work::default();
        assert!(work.read(&self.live(), Instant::now() + Duration::from_secs(5)));
        work.under_way(self.live().status_at, now)
    }
}

fn time(ms: i64) -> String {
    let at = std::time::UNIX_EPOCH + Duration::from_millis(ms as u64);
    humantime::format_rfc3339_millis(at).to_string()
}

/// A tool's result as Claude Code records it.
fn result(entrypoint: &str, at: i64, r: Value) -> Value {
    json!({"type": "user", "entrypoint": entrypoint, "timestamp": time(at), "toolUseResult": r,
        "sessionId": ID, "message": {"role": "user", "content": [{"type": "tool_result"}]}})
}

#[test]
fn who_has_a_conversation_is_told_from_the_entrypoint_and_the_status() {
    use Place::*;
    for (entrypoint, status, hold) in [
        ("claude-desktop", "idle", None),
        ("claude-desktop", "busy", Some((ClaudeApp, Doing::Busy))),
        (
            "claude-desktop",
            "waiting",
            Some((ClaudeApp, Doing::Waiting)),
        ),
        ("claude-desktop", "new", Some((ClaudeApp, Doing::Unknown))),
        ("cli", "idle", Some((Terminal, Doing::Idle))),
        ("cli", "shell", Some((Terminal, Doing::Background))),
        ("cli", "busy", Some((Terminal, Doing::Busy))),
        ("cli", "waiting", Some((Terminal, Doing::Waiting))),
        ("cli", "", Some((Terminal, Doing::Unknown))),
        ("sdk-cli", "idle", Some((Other, Doing::Idle))),
        ("claude-vscode", "busy", Some((Other, Doing::Busy))),
        ("", "idle", Some((Place::Unknown, Doing::Idle))),
    ] {
        let or_none = |s: &str| if s.is_empty() { json!(null) } else { json!(s) };
        let mac = Mac::new(json!({"entrypoint": or_none(entrypoint), "status": or_none(status)}));
        let want = match hold {
            Some((place, doing)) => Seen::Held(MacHold { place, doing }),
            None => Seen::Free,
        };
        assert_eq!(mac.seen(), want, "{entrypoint} {status}");
    }
    // A background session has no terminal of its own.
    let bg = Mac::new(json!({"entrypoint": "cli", "status": "idle", "kind": "background"}));
    assert_eq!(bg.live().place(), Other);
}

#[test]
fn of_several_the_hardest_to_get_past_counts() {
    let live = |pid: u32, entrypoint: &str, status: &str| Live {
        pid,
        conversation: Some(ID.into()),
        kind: Some("interactive".into()),
        entrypoint: Some(entrypoint.into()),
        status: Some(status.into()),
        ..Live::default()
    };
    let app = live(11, "claude-desktop", "busy");
    let terminal = live(12, "cli", "idle");
    let sdk = live(13, "sdk-cli", "idle");
    let place = |records: &[Live], ours: &[u32]| match held_in(Some(records), ID, ours) {
        Seen::Held(h) => Some(h.place),
        _ => None,
    };
    let all = [terminal, sdk, app];
    assert_eq!(place(&all, &[]), Some(Place::Other));
    assert_eq!(place(&all, &[13]), Some(Place::Terminal));
    assert_eq!(place(&all, &[13, 12]), Some(Place::ClaudeApp));
    assert_eq!(place(&all, &[13, 12, 11]), None);
    // Another conversation's says nothing of it; one that can't be read may be its.
    assert_eq!(held_in(Some(&all), "other", &[]), Seen::Free);
    let unread = [Live {
        pid: 14,
        ..Live::default()
    }];
    assert_eq!(held_in(Some(&unread), ID, &[]), Seen::Unreadable);
    assert_eq!(held_in(Some(&unread), ID, &[14]), Seen::Free);
    assert_eq!(held_in(None, ID, &[]), Seen::Unreadable);
}

#[test]
fn an_idle_desktop_process_holds_while_a_command_of_its_runs() {
    let started = STARTED + 1000;
    let mac =
        Mac::new(json!({"entrypoint": "claude-desktop", "status": "idle", "startedAt": started}));
    let task = |id: &str| json!({"stdout": "", "backgroundTaskId": id});
    mac.write(&[
        // The process before this one took its command with it.
        result("claude-desktop", started - 5000, task("b0")),
        // The daemon's own process runs its own.
        result("sdk-cli", started + 5000, task("b1")),
    ]);
    assert_eq!(mac.seen(), Seen::Free);
    mac.write(&[result("claude-desktop", started + 6000, task("b2"))]);
    let holds = Seen::Held(MacHold {
        place: Place::ClaudeApp,
        doing: Doing::Background,
    });
    assert_eq!(mac.seen(), holds);
    // Another one's end, and a line of a monitor, end nothing of it.
    let told = |id: &str, more: &str| {
        json!({"type": "queue-operation", "operation": "enqueue",
            "content": format!("<task-notification>\n<task-id>{id}</task-id>\n{more}</task-notification>")})
    };
    mac.write(&[
        told("b1", "<status>completed</status>\n"),
        told("b2", "<event>a line</event>\n"),
    ]);
    assert_eq!(mac.seen(), holds);
    mac.write(&[told("b2", "<status>completed</status>\n")]);
    assert_eq!(mac.seen(), Seen::Free);
    // One the agent stopped.
    mac.write(&[result("claude-desktop", started + 10_000, task("b3"))]);
    assert_eq!(mac.seen(), holds);
    mac.write(&[result(
        "claude-desktop",
        started + 11_000,
        json!({"message": "Successfully stopped task: b3 (sleep 200)", "task_id": "b3",
            "task_type": "local_bash", "command": "sleep 200"}),
    )]);
    assert_eq!(mac.seen(), Seen::Free);
}

#[test]
fn an_idle_desktop_process_holds_while_something_is_scheduled_in_it() {
    const MIN: i64 = 60_000;
    let app = json!({"entrypoint": "claude-desktop", "status": "idle",
        "statusUpdatedAt": STARTED + MIN});
    let cron = |id: &str, once: bool, at: i64| {
        json!({"id": id, "humanSchedule": "a time", "recurring": !once, "durable": false,
            "nextFireAt": at, "maxAgeMs": 60 * MIN})
    };
    // One that comes again and again, made before the process started, which took it over:
    // until it is deleted, or lapses.
    let mac = Mac::new(app.clone());
    mac.write(&[result("sdk-cli", STARTED - MIN, cron("c1", false, STARTED))]);
    assert!(mac.under_way(STARTED + 50 * MIN));
    assert!(!mac.under_way(STARTED + 60 * MIN));
    // Deleted by the daemon's process, it is still this one's.
    mac.write(&[result("sdk-cli", STARTED + 1000, json!({"id": "c1"}))]);
    assert!(mac.under_way(STARTED + 2 * MIN));
    mac.write(&[result(
        "claude-desktop",
        STARTED + 2000,
        json!({"id": "c1"}),
    )]);
    assert!(!mac.under_way(STARTED + 2 * MIN));
    // Made by the daemon's process since: not known to this one.
    mac.write(&[result(
        "sdk-cli",
        STARTED + 3000,
        cron("c2", false, STARTED),
    )]);
    assert!(!mac.under_way(STARTED + 2 * MIN));
    // One that comes once, until it has come: a turn since, or a while after its time.
    mac.write(&[result(
        "claude-desktop",
        STARTED + 4000,
        cron("c3", true, STARTED + 10 * MIN),
    )]);
    assert!(mac.under_way(STARTED + 2 * MIN));
    assert!(mac.under_way(STARTED + 14 * MIN));
    assert!(!mac.under_way(STARTED + 15 * MIN));
    let mut since = app.clone();
    since["statusUpdatedAt"] = json!(STARTED + 11 * MIN);
    mac.record(since);
    assert!(!mac.under_way(STARTED + 12 * MIN));
    // A wakeup.
    let mac = Mac::new(app);
    mac.write(&[result(
        "claude-desktop",
        STARTED + 1000,
        json!({"scheduledFor": STARTED + 20 * MIN, "clampedDelaySeconds": 1200}),
    )]);
    assert!(mac.under_way(STARTED + 19 * MIN));
    assert!(!mac.under_way(STARTED + 25 * MIN));
    // A monitor, until its time is up.
    mac.write(&[result(
        "claude-desktop",
        STARTED + 30 * MIN,
        json!({"taskId": "m1", "timeoutMs": 2 * MIN, "persistent": false}),
    )]);
    assert!(mac.under_way(STARTED + 31 * MIN));
    assert!(!mac.under_way(STARTED + 37 * MIN));
}

#[test]
fn a_transcript_too_long_for_one_look_holds_until_it_is_read() {
    let mac = Mac::new(json!({"entrypoint": "claude-desktop", "status": "idle"}));
    mac.write(&[json!({"type": "user"}), json!({"type": "assistant"})]);
    let live = mac.live();
    let mut work = Work::default();
    // No time at all: a line at a time.
    assert!(!work.read(&live, Instant::now()));
    assert!(work.read(&live, Instant::now()));
    // A line still being written is read once it is whole.
    use std::io::Write;
    let path = mac.dir.path().join(format!("projects/p/{ID}.jsonl"));
    let task = json!({"backgroundTaskId": "b1"});
    let line = format!("{}\n", result("claude-desktop", STARTED + 3, task));
    let mut f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    f.write_all(&line.as_bytes()[..40]).unwrap();
    let soon = || Instant::now() + Duration::from_secs(5);
    assert!(work.read(&live, soon()) && !work.under_way(0, STARTED));
    f.write_all(&line.as_bytes()[40..]).unwrap();
    assert!(work.read(&live, soon()) && work.under_way(0, STARTED));
}
