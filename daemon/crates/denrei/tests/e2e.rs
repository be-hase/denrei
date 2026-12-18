//! End to end over the real control socket: `denrei daemon`, `denrei hook` processes and a
//! client. The tests with a development client need the `dev-client` feature
//! (`cargo test -p denrei --features dev-client`).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
#[cfg(feature = "dev-client")]
use std::time::{SystemTime, UNIX_EPOCH};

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

fn input(extra: Value) -> Value {
    let mut v = json!({"session_id": "e2e", "cwd": "/tmp", "prompt_id": "p0", "permission_mode": "default", "hook_event_name": "x"});
    for (k, x) in extra.as_object().unwrap() {
        v[k] = x.clone();
    }
    v
}

fn spawn_hook(home: &Path, event: &str, extra: Value) -> Child {
    let mut child = Command::new(BIN)
        .args(["hook", event])
        .env("DENREI_HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input(extra).to_string().as_bytes())
        .unwrap();
    child
}

fn output(child: Child) -> Option<Value> {
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    (!text.trim().is_empty()).then(|| serde_json::from_str(text.trim()).unwrap())
}

fn run_hook(home: &Path, event: &str, extra: Value) -> Option<Value> {
    output(spawn_hook(home, event, extra))
}

#[cfg(feature = "dev-client")]
struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

#[cfg(feature = "dev-client")]
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

#[cfg(feature = "dev-client")]
impl Client {
    fn connect(home: &Path) -> Self {
        let s = UnixStream::connect(home.join("control.sock")).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut c = Self {
            reader: BufReader::new(s.try_clone().unwrap()),
            writer: s,
        };
        c.send(json!({"type": "client", "device": "test-device"}));
        c.send(json!({"t": "hello", "app": {"version": "test"}, "clock": now()}));
        let w = c.recv();
        assert_eq!(w["t"], "welcome");
        c
    }

    fn send(&mut self, v: Value) {
        self.writer.write_all(format!("{v}\n").as_bytes()).unwrap();
    }

    fn recv(&mut self) -> Value {
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    /// Reads messages until one matches.
    fn until(&mut self, f: impl Fn(&Value) -> bool) -> Value {
        loop {
            let v = self.recv();
            if f(&v) {
                return v;
            }
        }
    }

    fn cmd(&mut self, op: Value) -> Value {
        let id = format!("c{}", now());
        let mut v = json!({"t": "cmd", "id": id, "command_id": format!("{id}-{}", rand()), "sent_at": now()});
        for (k, x) in op.as_object().unwrap() {
            v[k] = x.clone();
        }
        self.send(v);
        self.until(|m| m["t"] == "result" && m["id"] == id)
    }
}

#[cfg(feature = "dev-client")]
fn rand() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

#[cfg(feature = "dev-client")]
fn kind(k: &'static str) -> impl Fn(&Value) -> bool {
    move |m| m["t"] == "event" && m["kind"] == k
}

#[cfg(feature = "dev-client")]
#[test]
fn rc_on_instruct_approve_stop() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let _d = start(home);
    let mut client = Client::connect(home);

    // rc on at the PC.
    let out = run_hook(
        home,
        "UserPromptExpansion",
        json!({"command_name": "denrei:on", "prompt": "/denrei:on"}),
    )
    .unwrap();
    assert!(
        out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("1 device is connected")
    );
    client.until(kind("session.connected"));

    // The one-line turn ends; the Stop hook waits for the device.
    let stop = spawn_hook(
        home,
        "Stop",
        json!({"last_assistant_message": "Remote control is on."}),
    );
    client.until(|m| kind("turn.updated")(m) && m["state"] == "idle");
    std::thread::sleep(Duration::from_millis(200));
    let r = client.cmd(json!({"op": "prompt.send", "s": "claude:e2e", "text": "list the files"}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(
        output(stop).unwrap(),
        json!({"decision": "block", "reason": "[denrei] list the files"})
    );
    client.until(|m| kind("prompt.state")(m) && m["state"] == "delivered");

    // A tool call needs approval; the device allows it.
    let tool =
        json!({"tool_name": "Bash", "tool_input": {"command": "ls -la"}, "tool_use_id": "t1"});
    assert_eq!(run_hook(home, "PreToolUse", tool.clone()), None);
    client.until(kind("tool.started"));
    let perm = spawn_hook(
        home,
        "PermissionRequest",
        json!({"tool_name": "Bash", "tool_input": {"command": "ls -la"}}),
    );
    let req = client.until(kind("approval.requested"));
    assert_eq!(req["command"], "ls -la");
    let r = client.cmd(
        json!({"op": "approval.decide", "s": "claude:e2e", "n": req["n"], "decision": "allow"}),
    );
    assert_eq!(r["ok"], true, "{r}");
    let out = output(perm).unwrap();
    assert_eq!(out["hookSpecificOutput"]["decision"]["behavior"], "allow");

    // Stop from the device: later tools are denied until the turn ends.
    let r = client.cmd(json!({"op": "turn.stop", "s": "claude:e2e"}));
    assert_eq!(r["ok"], true);
    let out = run_hook(
        home,
        "PreToolUse",
        json!({"tool_name": "Read", "tool_input": {"file_path": "/x"}, "tool_use_id": "t2"}),
    )
    .unwrap();
    assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");
    let stop = spawn_hook(home, "Stop", json!({"last_assistant_message": "Stopped."}));
    client.until(|m| kind("notice")(m) && m["code"] == "turn.stopped");

    // rc off from the device ends the new wait without output.
    let r = client.cmd(json!({"op": "session.rc_off", "s": "claude:e2e"}));
    assert_eq!(r["ok"], true);
    assert_eq!(output(stop), None);

    // denrei status still works.
    let st = Command::new(BIN)
        .arg("status")
        .env("DENREI_HOME", home)
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&st.stdout).contains("claude:e2e"));
}

#[cfg(feature = "dev-client")]
#[test]
fn esc_during_wait_keeps_the_instruction() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let _d = start(home);
    let mut client = Client::connect(home);
    run_hook(
        home,
        "UserPromptExpansion",
        json!({"command_name": "denrei:on", "prompt": "/denrei:on"}),
    );
    let mut stop = spawn_hook(home, "Stop", json!({}));
    client.until(|m| kind("turn.updated")(m) && m["state"] == "idle");
    // Esc at the PC kills the hook.
    stop.kill().unwrap();
    let _ = stop.wait();
    std::thread::sleep(Duration::from_millis(200));
    let r = client.cmd(json!({"op": "prompt.send", "s": "claude:e2e", "text": "later"}));
    assert_eq!(r["ok"], true);
    assert_eq!(r["data"]["position"], 1);
    // The next Stop hook delivers it.
    let out = run_hook(home, "Stop", json!({})).unwrap();
    assert_eq!(out["reason"], "[denrei] later");
}

#[test]
fn daemon_down_is_silent_except_for_denrei_commands() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    assert_eq!(
        run_hook(home, "PreToolUse", json!({"tool_name": "Bash"})),
        None
    );
    let out = run_hook(home, "UserPromptSubmit", json!({"prompt": "/denrei:on"})).unwrap();
    assert_eq!(out["decision"], "block");
    assert!(out["reason"].as_str().unwrap().contains("not running"));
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
