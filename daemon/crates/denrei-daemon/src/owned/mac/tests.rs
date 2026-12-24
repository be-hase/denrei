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
        ("claude-desktop", "", None),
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
            Some((place, doing)) => Seen::Held(MacHold {
                place,
                doing,
                since: Some(1_798_036_503_000),
                remote: false,
                scheduled: false,
                process: None,
            }),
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
    // Processes that are there: this test's, what runs it, and the first of all.
    let me = std::process::id();
    let above = crate::launch::proc_parent(me).unwrap();
    let app = live(1, "claude-desktop", "busy");
    let terminal = live(above, "cli", "idle");
    let sdk = live(me, "sdk-cli", "idle");
    let place = |records: &[Live], ours: &[u32]| match held_in(Some(records), ID, ours) {
        Seen::Held(h) => Some(h.place),
        _ => None,
    };
    let all = [terminal, sdk, app];
    assert_eq!(place(&all, &[]), Some(Place::Other));
    assert_eq!(place(&all, &[me]), Some(Place::Terminal));
    assert_eq!(place(&all, &[me, above]), Some(Place::ClaudeApp));
    assert_eq!(place(&all, &[me, above, 1]), None);
    // What runs under one of the daemon's own (a wrapper of the command) is its own.
    assert_eq!(place(&all[1..2], &[above]), None);
    // Another conversation's says nothing of it; one that can't be read may be its.
    assert_eq!(held_in(Some(&all), "other", &[]), Seen::Free);
    let unread = [Live {
        pid: me,
        ..Live::default()
    }];
    assert_eq!(held_in(Some(&unread), ID, &[]), Seen::Unreadable);
    assert_eq!(held_in(Some(&unread), ID, &[me]), Seen::Free);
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
        since: Some(1_798_036_503_000),
        remote: false,
        scheduled: false,
        process: None,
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

#[test]
fn a_time_as_ps_writes_it_is_read_as_utc() {
    assert_eq!(utc_seconds("Wed Dec 23 14:35:02 2026"), Some(1_798_036_502));
    assert_eq!(utc_seconds("Fri Jan  1 00:00:00 2027"), Some(1_798_761_600));
    assert_eq!(utc_seconds("水 12月 23 14:35:02 2026"), None);
    assert_eq!(utc_seconds(""), None);
}

/// Closing a terminal's Claude Code, with processes of this test's own in its place.
#[cfg(target_os = "macos")]
mod closing {
    use super::*;
    use std::process::Command;

    /// Builds the stand-in for Claude Code in a terminal as program `path`.
    fn build(path: &Path) {
        static SOURCE: &str = include_str!("../../../../../../scripts/fake_terminal.c");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let source = path.with_extension("c");
        std::fs::write(&source, SOURCE).unwrap();
        let made = Command::new("/usr/bin/cc")
            .arg("-o")
            .arg(path)
            .arg(&source)
            .status();
        assert!(made.unwrap().success());
    }

    /// A process with a session record that says it is Claude Code in a terminal. It isn't this
    /// test's child: one the daemon runs is never closed.
    struct Terminal<'a> {
        mac: &'a Mac,
        pid: u32,
        start: String,
    }

    impl<'a> Terminal<'a> {
        /// Claude Code in a terminal; `how` as `fake_terminal.c` takes it.
        fn open(mac: &'a Mac, how: &[&str]) -> Self {
            let program = mac.dir.path().join("bin/claude");
            if !program.exists() {
                build(&program);
            }
            Self::run(mac, &program, how)
        }

        fn run(mac: &'a Mac, program: &Path, how: &[&str]) -> Self {
            // From a shell that is gone at once, so that it doesn't run under this test.
            let mut shell = Command::new("/bin/sh")
                .args(["-c", "\"$0\" \"$@\" &"])
                .arg(program)
                .arg(mac.dir.path().join("sessions"))
                .args(how)
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            use std::io::{BufRead, BufReader};
            let mut line = String::new();
            BufReader::new(shell.stdout.take().unwrap())
                .read_line(&mut line)
                .unwrap();
            let pid: u32 = line.trim().parse().unwrap();
            shell.wait().unwrap();
            let end = Instant::now() + Duration::from_secs(5);
            while runs_under(pid, std::process::id()) && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
            }
            let start = crate::launch::proc_start(pid).unwrap();
            let t = Self { mac, pid, start };
            t.record(json!({}));
            t
        }

        /// The start time as Claude Code records it, `by` seconds off.
        fn started(&self, by: i64) -> String {
            let at: i64 = self.start.split_once('.').unwrap().0.parse().unwrap();
            let out = Command::new("/bin/date")
                .args(["-u", "-r", &(at + by).to_string(), "+%a %b %e %T %Y"])
                .env("LC_ALL", "C")
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        }

        fn record(&self, extra: Value) {
            let pid = self.pid;
            let mut r = json!({"pid": pid, "sessionId": ID, "kind": "interactive",
                "entrypoint": "cli", "status": "idle", "procStart": self.started(0),
                "version": "2.1.357"});
            for (k, v) in extra.as_object().unwrap() {
                r[k] = v.clone();
            }
            let dir = self.mac.dir.path();
            std::fs::write(dir.join(format!("sessions/{pid}.json")), r.to_string()).unwrap();
        }

        fn hold(&self) -> Option<String> {
            match self.mac.seen() {
                Seen::Held(h) => h.name(),
                _ => None,
            }
        }

        async fn close(&self, hold: &str, interrupt: bool) -> Closing {
            let dir = self.mac.dir.path().join("sessions");
            close_terminal(dir, ID.into(), hold.into(), interrupt, Vec::new, || true).await
        }

        fn lives(&self) -> bool {
            matches!(look(self.pid), Look::Found(l) if l.start == self.start)
        }
    }

    impl Drop for Terminal<'_> {
        fn drop(&mut self) {
            if self.lives() {
                unsafe { libc::kill(self.pid as libc::pid_t, libc::SIGKILL) };
            }
        }
    }

    /// Without this test's own record.
    fn mac() -> Mac {
        let mac = Mac::new(json!({}));
        let me = std::process::id();
        std::fs::remove_file(mac.dir.path().join(format!("sessions/{me}.json"))).unwrap();
        mac
    }

    #[tokio::test]
    async fn an_idle_terminal_is_closed_and_one_that_works_only_when_asked() {
        let mac = mac();
        let t = Terminal::open(&mac, &[]);
        let hold = t.hold().unwrap();
        for status in ["busy", "waiting", "shell", "new"] {
            t.record(json!({"status": status}));
            assert!(matches!(t.close(&hold, false).await, Closing::Kept(h) if h.process.is_some()));
            assert!(t.lives());
        }
        assert_eq!(t.close(&hold, true).await, Closing::Closed);
        assert!(!t.lives());
        // Nothing has it now.
        assert_eq!(t.close(&hold, true).await, Closing::Free);
        let t = Terminal::open(&mac, &[]);
        let next = t.hold().unwrap();
        // The next one isn't the one the device saw.
        assert_ne!(next, hold);
        assert!(matches!(t.close(&hold, true).await, Closing::Kept(_)));
        assert_eq!(t.close(&next, false).await, Closing::Closed);
    }

    #[tokio::test]
    async fn one_no_longer_to_be_closed_isnt_signalled() {
        let mac = mac();
        let t = Terminal::open(&mac, &[]);
        let dir = mac.dir.path().join("sessions");
        let hold = t.hold().unwrap();
        let how = close_terminal(dir, ID.into(), hold, true, Vec::new, || false).await;
        assert_eq!(how, Closing::Withdrawn);
        assert!(t.lives());
    }

    #[tokio::test]
    async fn what_isnt_surely_that_process_isnt_signalled() {
        let mac = mac();
        let t = Terminal::open(&mac, &[]);
        let hold = t.hold().unwrap();
        for record in [
            // A record that outlived its process, whose pid another one has.
            json!({"procStart": t.started(-1)}),
            json!({"procStart": t.started(1)}),
            json!({"procStart": null}),
            json!({"procStart": "yesterday"}),
            // Not a terminal's.
            json!({"entrypoint": "claude-desktop", "status": "busy"}),
            json!({"entrypoint": "sdk-cli"}),
            json!({"entrypoint": null}),
            json!({"kind": "background"}),
        ] {
            t.record(record.clone());
            assert_eq!(t.hold(), None, "{record}");
            assert!(
                matches!(t.close(&hold, true).await, Closing::Kept(_)),
                "{record}"
            );
            assert!(t.lives(), "{record}");
        }
        // Another conversation's by now (`/clear`).
        t.record(json!({"sessionId": "6957dcd3-a1a2-45c8-8a1a-d00a968439f3"}));
        assert_eq!(t.close(&hold, true).await, Closing::Free);
        assert!(t.lives());
        // Two of them: closing one leaves the other.
        t.record(json!({}));
        assert!(t.hold().is_some());
        let second = Terminal::open(&mac, &[]);
        assert_eq!(t.hold(), None);
        assert!(matches!(t.close(&hold, true).await, Closing::Kept(_)));
        assert!(t.lives() && second.lives());
        // The daemon itself, what runs it, and what it runs, whatever a record says: this
        // test's own process, and its child.
        let me = std::process::id();
        let mut child = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        for pid in [me, crate::launch::proc_parent(me).unwrap(), child.id()] {
            let start = crate::launch::proc_start(pid).unwrap_or_default();
            assert!(!signal(&Process {
                pid,
                start,
                version: None
            }));
        }
        assert!(child.try_wait().unwrap().is_none());
        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[tokio::test]
    async fn a_suspended_one_isnt_signalled() {
        let mac = mac();
        let t = Terminal::open(&mac, &[]);
        let hold = t.hold().unwrap();
        let pid = t.pid as libc::pid_t;
        unsafe { libc::kill(pid, libc::SIGSTOP) };
        let end = Instant::now() + Duration::from_secs(5);
        while t.hold().is_some() && Instant::now() < end {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let kept = t.close(&hold, true).await;
        assert!(matches!(kept, Closing::Kept(h) if h.doing == Doing::Suspended));
        unsafe { libc::kill(pid, libc::SIGCONT) };
        assert!(t.lives());
    }

    #[tokio::test]
    async fn one_that_doesnt_go_is_left_there() {
        let mac = mac();
        let t = Terminal::open(&mac, &["stubborn"]);
        let hold = t.hold().unwrap();
        assert_eq!(t.close(&hold, false).await, Closing::NotEnded);
        assert!(t.lives());
    }

    /// The second its record says, and the user, may be another program's too.
    #[tokio::test]
    async fn only_claude_code_in_a_terminal_is_signalled() {
        let mac = mac();
        let bin = mac.dir.path().join("bin");
        // Another program that has the pid.
        let other = bin.join("editor");
        build(&other);
        // Claude Code with no terminal: one that a script runs, say.
        let claude = bin.join("claude");
        build(&claude);
        for (program, how) in [(&other, &[][..]), (&claude, &["no-terminal"][..])] {
            let t = Terminal::run(&mac, program, how);
            assert_eq!(t.hold(), None, "{program:?} {how:?}");
            // Nor if it was Claude Code when the device was shown it.
            let p = Process {
                pid: t.pid,
                start: t.start.clone(),
                version: Some("2.1.357".into()),
            };
            assert!(matches!(t.close(&p.name(), true).await, Closing::Kept(_)));
            assert!(!signal(&p) && t.lives());
            std::fs::remove_file(mac.dir.path().join(format!("sessions/{}.json", t.pid))).unwrap();
        }
        // One its installer keeps by version.
        let kept = mac.dir.path().join("share/claude/versions/2.1.357");
        build(&kept);
        let t = Terminal::run(&mac, &kept, &[]);
        let hold = t.hold().unwrap();
        t.record(json!({"version": "2.1.356"}));
        assert_eq!(t.hold(), None);
        t.record(json!({}));
        assert_eq!(t.close(&hold, false).await, Closing::Closed);
    }

    #[test]
    fn claude_code_is_told_by_its_path() {
        let is = |path: &str| claudes(Path::new(path), Some("2.1.357"));
        assert!(is("/Users/u/.local/share/claude/versions/2.1.357"));
        assert!(is("/opt/homebrew/Caskroom/claude-code/2.1.357/claude"));
        assert!(is(
            "/Users/u/.local/share/claude/versions/bundles/2.1.357@aa.32/claude.app/Contents/MacOS/claude"
        ));
        assert!(!is("/Users/u/.local/share/claude/versions/2.1.356"));
        assert!(!is("/Users/u/.local/share/other/versions/2.1.357"));
        assert!(!is("/opt/homebrew/bin/node") && !is("/bin/zsh") && !is("/usr/bin/vim"));
        assert!(!claudes(
            Path::new("/Users/u/claude/versions/2.1.357"),
            None
        ));
    }
}

#[test]
fn an_idle_terminal_says_what_is_scheduled_in_it() {
    let started = crate::util::now_ms() - 60_000;
    let mac = Mac::new(json!({"entrypoint": "cli", "status": "idle", "startedAt": started}));
    let scheduled = || match mac.seen() {
        Seen::Held(h) => (h.doing, h.scheduled),
        other => panic!("{other:?}"),
    };
    assert_eq!(scheduled(), (Doing::Idle, false));
    let cron = json!({"id": "c1", "recurring": true, "nextFireAt": started as f64 + 0.1973, "maxAgeMs": 3_600_000});
    mac.write(&[result("cli", started + 1000, cron)]);
    assert_eq!(scheduled(), (Doing::Idle, true));
    mac.write(&[result("cli", started + 2000, json!({"id": "c1"}))]);
    assert_eq!(scheduled(), (Doing::Idle, false));
}
