//! End to end over the real control socket: `denrei daemon` and the CLI, and the hooks of
//! the agents' plugins, which do nothing whether or not a daemon runs. Sessions are covered by
//! scripts/launch-e2e.py.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_denrei");

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(home: &Path) -> Daemon {
    let child = Command::new(BIN)
        .arg("daemon")
        .env("DENREI_HOME", home)
        .env("DENREI_LOG", "warn")
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let sock = home.join("control.sock");
    let start = Instant::now();
    while UnixStream::connect(&sock).is_err() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "daemon did not start"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    Daemon(child)
}

/// A `denrei hook` process given `args` and `stdin`: its output. It exits with 0, says
/// nothing on standard error, and is quick.
fn hook(mut cmd: Command, args: &[&str], stdin: &[u8]) -> String {
    let started = Instant::now();
    let mut child = cmd
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // It reads all of its input, however much: this would fail on a closed pipe.
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{args:?}");
    assert_eq!(String::from_utf8_lossy(&out.stderr), "", "{args:?}");
    assert!(started.elapsed() < Duration::from_secs(10), "{args:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// The hook launcher of denrei's last plugin for `agent` (`tests/plugins/`: the parts of it
/// that an installed one still runs), as the agent runs it, with `denrei` found by
/// `DENREI_BIN`.
fn launcher(home: &Path, agent: &str) -> Command {
    let plugin = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/plugins")
        .join(agent);
    let mut cmd = Command::new(plugin.join("bin/denrei-hook"));
    cmd.env("DENREI_BIN", BIN)
        .env("DENREI_HOME", home)
        .env("PLUGIN_ROOT", plugin);
    cmd
}

/// The events that plugin registers.
fn events(agent: &str) -> Vec<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/plugins")
        .join(agent)
        .join("hooks/hooks.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    v["hooks"].as_object().unwrap().keys().cloned().collect()
}

/// Every hook an installed plugin runs prints nothing and exits with 0.
fn hooks_do_nothing(home: &Path) {
    for agent in ["claude", "codex"] {
        let events = events(agent);
        assert!(events.len() >= 7, "{agent}: {events:?}");
        for event in &events {
            let input = json!({
                "session_id": "e2e", "cwd": "/tmp", "hook_event_name": event, "prompt_id": "p",
                "turn_id": "t", "permission_mode": "default", "prompt": "list the files",
                "transcript_path": "/tmp/none.jsonl", "tool_name": "Bash", "tool_use_id": "t1",
                "tool_input": {"command": "ls"}, "tool_response": {"stdout": "x"},
                "last_assistant_message": "done",
            });
            let out = hook(
                launcher(home, agent),
                &[event],
                input.to_string().as_bytes(),
            );
            assert_eq!(out, "", "{agent} {event}");
        }
        // denrei's other commands are the plugin's own text, which says that nothing
        // handled them.
        for prompt in ["/denrei:off", "$denrei:status", "/denrei:on now"] {
            let input = json!({"session_id": "e2e", "prompt": prompt}).to_string();
            let out = hook(
                launcher(home, agent),
                &["UserPromptSubmit"],
                input.as_bytes(),
            );
            assert_eq!(out, "", "{agent} {prompt}");
        }
    }
    // Whatever else it is called with, too.
    let large = vec![b'{'; 5 * 1024 * 1024];
    for args in [
        &["hook"][..],
        &["hook", "--agent"],
        &["hook", "--agent", "gemini", "Stop"],
        &["hook", "--agent", "codex", "NoSuchEvent"],
        &["hook", "Stop", "--unknown", "extra"],
        &["hook", "--help"],
        &["hook", "UserPromptSubmit"],
    ] {
        for stdin in [&b""[..], b"not json", b"\xff\xfe", b"[1]", &large] {
            let mut cmd = Command::new(BIN);
            cmd.env("DENREI_HOME", home);
            assert_eq!(hook(cmd, args, stdin), "", "{args:?}");
        }
    }
    // Its own `on` command is blocked, with how to go on.
    let skill = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/plugins/codex/skills/on/SKILL.md")
        .canonicalize()
        .unwrap();
    for (agent, event, input) in [
        (
            "claude",
            "UserPromptExpansion",
            json!({"command_name": "denrei:on", "command_args": "", "prompt": "/denrei:on"}),
        ),
        (
            "claude",
            "UserPromptSubmit",
            json!({"prompt": "/denrei:on"}),
        ),
        ("codex", "UserPromptSubmit", json!({"prompt": "$denrei:on"})),
        (
            "codex",
            "UserPromptSubmit",
            json!({"prompt": format!("[$denrei:on]({})", skill.display())}),
        ),
    ] {
        let out = hook(
            launcher(home, agent),
            &[event],
            input.to_string().as_bytes(),
        );
        let out: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(out["decision"], "block", "{agent} {event}");
        assert_eq!(out.as_object().unwrap().len(), 2, "{out}");
        let reason = out["reason"].as_str().unwrap();
        assert!(reason.contains("resume it in the Denrei app"), "{reason}");
    }
}

#[test]
fn an_installed_plugins_hooks_do_nothing_without_a_daemon() {
    let home = tempfile::tempdir().unwrap();
    hooks_do_nothing(home.path());
    // Not even denrei's own directory.
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
}

#[test]
fn an_installed_plugins_hooks_do_nothing_with_a_daemon() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let _d = start(home);
    hooks_do_nothing(home);
    let status = request(home, json!({"type": "cli", "cmd": "status"})).unwrap();
    assert_eq!(status["output"]["sessions"], json!([]), "{status}");
}

/// A caller that keeps the pipe open doesn't hold the hook, nor what waits for it: it ends
/// within its deadline, with nothing said.
#[test]
fn a_hook_whose_input_never_ends_ends_by_itself() {
    let home = tempfile::tempdir().unwrap();
    let on = json!({"prompt": "$denrei:on"}).to_string();
    let started = Instant::now();
    let children: Vec<Child> = [&b""[..], b"{\"prompt\":", on.as_bytes()]
        .into_iter()
        .map(|written| {
            let mut child = launcher(home.path(), "codex")
                .arg("UserPromptSubmit")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            // Kept open, in the child, until it has ended.
            child.stdin.as_mut().unwrap().write_all(written).unwrap();
            child
        })
        .collect();
    for mut child in children {
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            assert!(started.elapsed() < Duration::from_secs(10), "still waiting");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(status.code(), Some(0));
        let (mut out, mut err) = (String::new(), String::new());
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut out)
            .unwrap();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut err)
            .unwrap();
        assert_eq!((out.as_str(), err.as_str()), ("", ""));
    }
}

/// `denrei off` of denrei up to 0.1.4 without a session doesn't say that it means every one:
/// it ends nothing and shows what to use. Only `all` said so ends them all.
#[test]
fn ending_every_session_has_to_be_said() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let _d = start(home);
    let end = |args: &[&str]| {
        Command::new(BIN)
            .args(args)
            .env("DENREI_HOME", home)
            .output()
            .unwrap()
    };
    let off = request(
        home,
        json!({"type": "cli", "cmd": "off", "args": {"session": null}}),
    );
    let message = off.unwrap()["message"].as_str().unwrap().to_owned();
    assert!(message.contains("denrei end --all"), "{message}");
    let all = end(&["end", "--all"]);
    assert_eq!(all.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&all.stdout), "no session is open\n");
    assert_eq!(end(&["end", "claude:none"]).status.code(), Some(1));
    // An empty one, as a script's unset variable gives, is none.
    let empty = end(&["end", ""]);
    assert_eq!(empty.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&empty.stderr).contains("nothing was ended"));
}

/// A `denrei hook` up to 0.1.4 asks the daemon, and prints what a result's `output` holds:
/// it gets none.
#[test]
fn an_older_hook_client_gets_no_output() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let _d = start(home);
    for (agent, event) in [("claude", "Stop"), ("codex", "PermissionRequest")] {
        let reply = request(
            home,
            json!({"type": "hook", "agent": agent, "event": event, "plugin": "0.2.0",
                   "input": {"session_id": "e2e", "tool_name": "Bash"}}),
        );
        assert_eq!(reply, Some(json!({"type": "result"})), "{agent} {event}");
    }
}

#[test]
fn second_daemon_refuses_to_start() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let _d = start(home);
    let out = Command::new(BIN)
        .arg("daemon")
        .env("DENREI_HOME", home)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("already running"));
}

/// One request on the control socket, and the first line of its answer (`None` when the
/// daemon closes the connection without one).
fn request(home: &Path, req: Value) -> Option<Value> {
    let s = UnixStream::connect(home.join("control.sock")).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    (&s).write_all(format!("{req}\n").as_bytes()).unwrap();
    let mut line = String::new();
    BufReader::new(&s).read_line(&mut line).unwrap();
    (!line.trim().is_empty()).then(|| serde_json::from_str(line.trim()).unwrap())
}

/// Without the `dev-client` feature, no process can stand in for a device over the control
/// socket: the request is refused, and no device events reach it.
#[cfg(not(feature = "dev-client"))]
#[test]
fn a_client_request_is_refused_without_the_feature() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let _d = start(home);
    let reply = request(home, json!({"type": "client", "device": "attacker"})).unwrap();
    assert_eq!(reply["type"], "result");
    assert!(
        reply["message"]
            .as_str()
            .unwrap()
            .starts_with("bad request"),
        "{reply}"
    );
    // The command is not there either.
    let out = Command::new(BIN)
        .args(["dev-client", "--history", "0"])
        .env("DENREI_HOME", home)
        .output()
        .unwrap();
    assert!(!out.status.success());
}

/// An unsigned daemon (any cargo build) checks no peer: the CLI pairs and the app's requests
/// pass, and `denrei doctor` says that peers are not checked.
#[test]
fn an_unsigned_daemon_says_it_checks_no_peer() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let _d = start(home);
    let ping = request(home, json!({"type": "cli", "cmd": "ping"})).unwrap();
    assert_eq!(ping["output"]["peers"]["check"], "off", "{ping}");
    let status = request(home, json!({"type": "app", "cmd": "status"})).unwrap();
    assert!(status["output"]["version"].is_string(), "{status}");
    let out = Command::new(BIN)
        .arg("doctor")
        .env("DENREI_HOME", home)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("WARN  control socket: control socket peers are not checked"),
        "{text}"
    );
}
