//! The driver against a fake Claude Code: a process made of pipes the test reads and
//! writes as `claude -p --input-format stream-json --output-format stream-json` would.

use super::*;
use crate::config::Config;
use crate::engine::Engine;
use crate::store::Store;
use denrei_proto::{Command, CommandOp, CommandResult, Decision, EventBody, TurnState};
use std::os::unix::process::CommandExt;
use std::sync::Mutex;
use tokio::io::{DuplexStream, ReadHalf, WriteHalf};

#[path = "tests/side.rs"]
mod side_chats;

const UUID: &str = "b3372839-fda9-47d8-b7f2-3e6aa5b5761c";
const SID: &str = "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c";
const WAIT: Duration = Duration::from_secs(30);

/// A process the fake spawner started: what the driver writes to it, and its output.
struct Fake {
    spec: Spawn,
    input: tokio::io::Lines<BufReader<ReadHalf<DuplexStream>>>,
    output: WriteHalf<DuplexStream>,
    exit: Option<oneshot::Sender<Option<Text>>>,
}

impl Fake {
    /// The next message the driver wrote (`None`: its input closed).
    async fn read(&mut self) -> Option<Value> {
        let line = tokio::time::timeout(WAIT, self.input.next_line())
            .await
            .expect("the driver wrote nothing")
            .ok()
            .flatten()?;
        Some(serde_json::from_str(&line).unwrap())
    }

    async fn write(&mut self, v: Value) {
        let mut line = v.to_string();
        line.push('\n');
        self.output.write_all(line.as_bytes()).await.unwrap();
        self.output.flush().await.unwrap();
    }

    fn exit(&mut self, why: Option<Text>) {
        if let Some(tx) = self.exit.take() {
            let _ = tx.send(why);
        }
    }
}

struct FakeSpawner {
    tx: mpsc::UnboundedSender<Fake>,
    fail: Mutex<Option<Text>>,
}

impl Spawner for FakeSpawner {
    fn spawn(&self, spec: &Spawn) -> Result<Proc, Text> {
        if let Some(why) = self.fail.lock().unwrap().take() {
            return Err(why);
        }
        let (driver_in, fake_in) = tokio::io::duplex(1 << 16);
        let (fake_out, driver_out) = tokio::io::duplex(1 << 16);
        let (tx, rx) = oneshot::channel();
        let (fake_in_r, _fake_in_w) = tokio::io::split(fake_in);
        let (_fake_out_r, fake_out_w) = tokio::io::split(fake_out);
        let (_, driver_in_w) = tokio::io::split(driver_in);
        let (driver_out_r, _) = tokio::io::split(driver_out);
        let _ = self.tx.send(Fake {
            spec: spec.clone(),
            input: BufReader::new(fake_in_r).lines(),
            output: fake_out_w,
            exit: Some(tx),
        });
        Ok(Proc {
            stdin: Box::pin(driver_in_w),
            stdout: Box::pin(driver_out_r),
            pid: Some(4242),
            start: None,
            group: None,
            exit: rx,
        })
    }
}

/// No Codex app-server: these are Claude Code's runs.
struct NoCodex;

impl codex::Connector for NoCodex {
    fn connect(
        &self,
        _: String,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<codex::Conn, Text>> + Send>>
    {
        Box::pin(async { Err(Text::plain("no Codex here")) })
    }
}

struct Rig {
    _dir: tempfile::TempDir,
    repo: String,
    engine: SharedEngine,
    procs: mpsc::UnboundedReceiver<Fake>,
    spawner: Arc<FakeSpawner>,
    driver: tokio::task::JoinHandle<()>,
}

fn cmd(op: CommandOp) -> Command {
    Command {
        id: None,
        command_id: uuid::Uuid::now_v7().to_string(),
        sent_at: crate::util::now_ms(),
        op,
    }
}

impl Rig {
    fn new(release_after: Duration) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let history = root.join("claude/projects/p0/0.jsonl");
        std::fs::create_dir_all(history.parent().unwrap()).unwrap();
        std::fs::write(
            &history,
            format!("{}\n", json!({"type": "user", "cwd": repo})),
        )
        .unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        let mut e = Engine::new(Config::default(), Store::open_in_memory().unwrap()).unwrap();
        e.set_launch_locations(crate::launch::Locations {
            home: root.join("home"),
            claude: root.join("claude"),
            codex: root.join("codex"),
        });
        let engine: SharedEngine = Arc::new(std::sync::Mutex::new(e));
        let (tx, rx) = mpsc::unbounded_channel();
        let (ptx, procs) = mpsc::unbounded_channel();
        let spawner = Arc::new(FakeSpawner {
            tx: ptx,
            fail: Mutex::new(None),
        });
        let (sides_tx, sides_rx) = mpsc::unbounded_channel();
        let driver = tokio::spawn(run(
            engine.clone(),
            rx,
            spawner.clone(),
            Arc::new(NoCodex),
            release_after,
            Some(root.join("claude/sessions")),
            sides_rx,
        ));
        lock(&engine).set_owned_driver(tx);
        let (side_tx, side_rx) = mpsc::unbounded_channel();
        let bins = crate::launch::Bins {
            claude: Some(dir.path().join("bin/claude")),
            codex: None,
            home: root.join("home"),
            claude_config: root.join("claude"),
        };
        tokio::spawn(side::run(
            engine.clone(),
            side_rx,
            bins,
            sides_tx,
            Arc::new(NoCodex),
        ));
        lock(&engine).set_side_runner(side_tx);
        Rig {
            _dir: dir,
            repo: repo.to_str().unwrap().to_owned(),
            engine,
            procs,
            spawner,
            driver,
        }
    }

    fn command(&self, op: CommandOp) -> CommandResult {
        let c = cmd(op);
        let mut e = lock(&self.engine);
        let reads = Engine::launch_reads_wanted(&c)
            .map(|(agent, path)| crate::launch::read(agent, path.as_deref(), &e.locations()));
        e.set_launch_reads(reads);
        e.command("phone", &c)
    }

    fn launch(&self, prompt: &str) {
        self.launch_in(prompt, None);
    }

    fn launch_in(&self, prompt: &str, mode: Option<&str>) {
        crate::engine::set_next_conversation(UUID);
        let r = self.command(CommandOp::LaunchStart {
            agent: Agent::Claude,
            path: self.repo.clone(),
            worktree: false,
            prompt: Some(prompt.into()),
            attachments: vec![],
            model: None,
            effort: None,
            mode: mode.map(str::to_owned),
            resume: None,
            take_over: None,
            copy: false,
            read: false,
        });
        assert!(r.ok, "{r:?}");
    }

    fn send(&self, text: &str) -> CommandResult {
        self.command(CommandOp::PromptSend {
            s: SID.into(),
            text: text.into(),
            attachments: vec![],
            epoch: None,
            after_seq: None,
            command: None,
        })
    }

    /// The next process started, once it answered `initialize` as Claude Code 2.1.354 in
    /// the default mode.
    async fn proc(&mut self) -> Fake {
        let mut p = self.proc_raw().await;
        let m = p.read().await.unwrap();
        assert_eq!(m["request"]["subtype"], "initialize", "{m}");
        assert_eq!(
            m["request"]["hooks"]["PreToolUse"][0]["hookCallbackIds"][0],
            PRE_TOOL_HOOK
        );
        assert_eq!(
            m["request"]["hooks"]["Stop"][0]["hookCallbackIds"][0],
            STOP_HOOK
        );
        p.write(initialized(&m, "2.1.354", "default")).await;
        // Set up to start in `default` at a terminal too.
        let m = p.read().await.unwrap();
        assert_eq!(m["request"]["subtype"], "get_settings", "{m}");
        p.write(set_up(&m, json!({"defaultMode": "default"}))).await;
        p
    }

    /// The next process started, before anything is answered.
    async fn proc_raw(&mut self) -> Fake {
        tokio::time::timeout(WAIT, self.procs.recv())
            .await
            .expect("no process started")
            .unwrap()
    }

    fn turn(&self) -> TurnState {
        lock(&self.engine).session(SID).unwrap().turn
    }

    fn held(&self) -> Option<String> {
        lock(&self.engine)
            .session(SID)
            .unwrap()
            .launch
            .and_then(|l| l.held)
    }

    /// Waits until `f` holds of the engine.
    async fn until(&self, what: &str, f: impl Fn(&Engine) -> bool) {
        let end = Instant::now() + WAIT;
        while !f(&lock(&self.engine)) {
            assert!(Instant::now() < end, "never: {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn write_transcript(&self) {
        let path = lock(&self.engine).session_transcript(SID).unwrap();
        std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
        std::fs::write(&path, "").unwrap();
    }
}

/// Claude Code's answer to `initialize` request `m`.
fn initialized(m: &Value, version: &str, mode: &str) -> Value {
    json!({"type": "control_response", "response": {"subtype": "success",
        "request_id": m["request_id"], "response": {
            "claude_code_version": version, "current_permission_mode": mode, "pid": 4242}}})
}

/// Claude Code's answer to `get_settings` request `m`, with `permissions` in the user's settings.
fn set_up(m: &Value, permissions: Value) -> Value {
    json!({"type": "control_response", "response": {"subtype": "success",
        "request_id": m["request_id"], "response": {
            "effective": {"permissions": permissions},
            "sources": [{"source": "userSettings", "settings": {"permissions": permissions}}],
            "applied": {"model": "claude-opus-5-6", "effort": "medium"}}}})
}

impl Fake {
    /// Claude Code's `PreToolUse` callback for tool call `id`, as it is about to run: the
    /// daemon's answer.
    async fn pre_tool(&mut self, id: &str, name: &str, input: Value) -> Value {
        let hook = json!({"session_id": UUID, "hook_event_name": "PreToolUse",
            "permission_mode": "default", "tool_name": name, "tool_input": input,
            "tool_use_id": id});
        let rid = format!("hook-{id}");
        self.write(
            json!({"type": "control_request", "request_id": rid, "request": {
            "subtype": "hook_callback", "callback_id": PRE_TOOL_HOOK, "input": hook,
            "tool_use_id": id}}),
        )
        .await;
        let m = self.read().await.unwrap();
        assert_eq!(m["response"]["request_id"], rid.as_str());
        m["response"]["response"].clone()
    }
}

fn user_text(v: &Value) -> Option<&str> {
    (v["type"] == "user")
        .then(|| v.pointer("/message/content").and_then(Value::as_str))
        .flatten()
}

fn init(cwd: &str) -> Value {
    json!({"type": "system", "subtype": "init", "cwd": cwd, "session_id": UUID,
        "permissionMode": "default"})
}

fn result(text: &str) -> Value {
    json!({"type": "result", "subtype": "success", "result": text, "session_id": UUID})
}

#[tokio::test]
async fn an_instruction_runs_a_turn_with_an_approval() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let mut events = lock(&rig.engine).subscribe();
    rig.launch("build it");
    let mut p = rig.proc().await;
    assert_eq!(p.spec.conversation, UUID);
    let m = p.read().await.unwrap();
    assert_eq!(user_text(&m), Some("build it"));
    p.write(init(&rig.repo)).await;
    p.write(
        json!({"type": "assistant", "parent_tool_use_id": null, "message": {"content": [
        {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "make"}}]}}),
    )
    .await;
    p.pre_tool("toolu_1", "Bash", json!({"command": "make"}))
        .await;
    p.write(
        json!({"type": "control_request", "request_id": "r1", "request": {
        "subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "make"},
        "tool_use_id": "toolu_1", "permission_suggestions": [{"type": "addRules",
            "rules": [{"toolName": "Bash", "ruleContent": "make"}], "behavior": "allow",
            "destination": "localSettings"}]}}),
    )
    .await;
    rig.until("the approval is shown", |e| {
        e.session(SID).unwrap().turn == TurnState::AwaitingApproval
    })
    .await;
    let r = rig.command(CommandOp::ApprovalDecide {
        s: SID.into(),
        n: 1,
        decision: Decision::AllowSession,
        reason: None,
        digest: None,
    });
    assert!(r.ok, "{r:?}");
    let answer = p.read().await.unwrap();
    assert_eq!(answer["type"], "control_response");
    assert_eq!(answer["response"]["request_id"], "r1");
    let a = &answer["response"]["response"];
    assert_eq!(a["behavior"], "allow");
    assert_eq!(a["updatedInput"]["command"], "make");
    assert_eq!(a["updatedPermissions"][0]["destination"], "session");
    p.write(
        json!({"type": "user", "parent_tool_use_id": null, "message": {"content": [
        {"type": "tool_result", "tool_use_id": "toolu_1", "content": "ok"}]}}),
    )
    .await;
    p.write(result("built")).await;
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    let mut saw_tool = false;
    while let Ok(ev) = events.try_recv() {
        if let EventBody::ToolStarted { name, .. } = &ev.body {
            saw_tool |= name == "Bash";
        }
    }
    assert!(saw_tool);
    // The next instruction goes in as it is sent.
    assert!(rig.send("now test it").ok);
    assert_eq!(user_text(&p.read().await.unwrap()), Some("now test it"));
    assert_eq!(rig.turn(), TurnState::Running);
    rig.driver.abort();
}

#[tokio::test]
async fn a_denial_carries_its_reason_and_a_cancelled_request_closes() {
    let mut rig = Rig::new(Duration::from_secs(600));
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    for id in ["toolu_1", "toolu_2"] {
        p.write(json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": id, "name": "Bash", "input": {"command": id}}]}}))
            .await;
        p.write(
            json!({"type": "control_request", "request_id": id, "request": {
            "subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": id},
            "tool_use_id": id}}),
        )
        .await;
    }
    rig.until("both approvals are shown", |e| {
        e.session_approvals(SID) == 2
    })
    .await;
    let r = rig.command(CommandOp::ApprovalDecide {
        s: SID.into(),
        n: 1,
        decision: Decision::Deny,
        reason: Some("not now".into()),
        digest: None,
    });
    assert!(r.ok, "{r:?}");
    let answer = p.read().await.unwrap();
    assert_eq!(answer["response"]["response"]["behavior"], "deny");
    assert!(
        answer["response"]["response"]["message"]
            .as_str()
            .unwrap()
            .contains("not now")
    );
    // Claude Code took the second back (its turn was interrupted at the Mac, say).
    p.write(json!({"type": "control_cancel_request", "request_id": "toolu_2"}))
        .await;
    rig.until("the second approval closes", |e| {
        e.session_approvals(SID) == 0
    })
    .await;
    rig.driver.abort();
}

#[tokio::test]
async fn a_question_goes_to_devices_as_text_and_is_answered_in_the_chat() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let mut events = lock(&rig.engine).subscribe();
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    let input = json!({"questions": [{"question": "Which one?", "header": "Pick",
        "options": [{"label": "A", "description": "the first"}, {"label": "B"}],
        "multiSelect": false}]});
    p.write(json!({"type": "assistant", "message": {"content": [
        {"type": "tool_use", "id": "toolu_q", "name": "AskUserQuestion", "input": input}]}}))
        .await;
    p.write(
        json!({"type": "control_request", "request_id": "q1", "request": {
        "subtype": "can_use_tool", "tool_name": "AskUserQuestion", "input": input,
        "tool_use_id": "toolu_q"}}),
    )
    .await;
    let answer = p.read().await.unwrap();
    let a = &answer["response"]["response"];
    assert_eq!(a["behavior"], "allow");
    assert_eq!(
        a["updatedInput"]["annotations"]["Which one?"]["unanswered"],
        "replied_in_chat"
    );
    let mut text = String::new();
    while let Ok(ev) = events.try_recv() {
        if let EventBody::MessageAssistant { markdown: t, .. } = &ev.body {
            text.push_str(t);
        }
    }
    assert!(
        text.contains("Which one?") && text.contains("- A: the first"),
        "{text}"
    );
    rig.driver.abort();
}

#[tokio::test]
async fn stop_and_settings_are_control_requests() {
    let mut rig = Rig::new(Duration::from_secs(600));
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    rig.until("the turn runs", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    let r = rig.command(CommandOp::LaunchSettings {
        s: SID.into(),
        model: Some("opus".into()),
        effort: Some("high".into()),
        mode: Some("acceptEdits".into()),
        keep: vec![],
    });
    assert!(r.ok, "{r:?}");
    let mut subtypes = Vec::new();
    for _ in 0..3 {
        let m = p.read().await.unwrap();
        assert_eq!(m["type"], "control_request");
        subtypes.push(m["request"].clone());
        // Taken.
        p.write(
            json!({"type": "control_response", "response": {"subtype": "success",
            "request_id": m["request_id"], "response": {}}}),
        )
        .await;
    }
    assert_eq!(
        subtypes[0],
        json!({"subtype": "set_model", "model": "opus"})
    );
    assert_eq!(
        subtypes[1],
        json!({"subtype": "apply_flag_settings", "settings": {"effortLevel": "high"}})
    );
    assert_eq!(
        subtypes[2],
        json!({"subtype": "set_permission_mode", "mode": "acceptEdits"})
    );
    // Then what it runs with, which devices are told.
    let m = p.read().await.unwrap();
    assert_eq!(m["request"]["subtype"], "get_settings");
    p.write(set_up(&m, json!({}))).await;
    rig.until("the effort is known", |e| {
        let l = e.session(SID).unwrap().launch.unwrap();
        l.effort.as_deref() == Some("medium") && l.mode.as_deref() == Some("acceptEdits")
    })
    .await;
    let r = rig.command(CommandOp::TurnStop {
        s: SID.into(),
        generation: None,
    });
    assert!(r.ok, "{r:?}");
    let m = p.read().await.unwrap();
    assert_eq!(m["request"]["subtype"], "interrupt");
    p.write(result("")).await;
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    // A setting Claude Code refused: it goes back to the one the process runs with.
    let r = rig.command(CommandOp::LaunchSettings {
        s: SID.into(),
        model: Some("nope".into()),
        effort: Some("high".into()),
        mode: Some("acceptEdits".into()),
        keep: vec![],
    });
    assert!(r.ok, "{r:?}");
    let m = p.read().await.unwrap();
    let id = m["request_id"].clone();
    p.write(
        json!({"type": "control_response", "response": {"subtype": "error",
        "request_id": id, "error": "unknown model"}}),
    )
    .await;
    rig.until("the model goes back", |e| {
        e.session(SID)
            .unwrap()
            .launch
            .unwrap()
            .settings
            .model
            .as_deref()
            == Some("opus")
    })
    .await;
    // What it runs with is told again.
    let m = p.read().await.unwrap();
    assert_eq!(m["request"]["subtype"], "get_settings");
    p.write(set_up(&m, json!({}))).await;
    rig.until("the effort is known again", |e| {
        let l = e.session(SID).unwrap().launch.unwrap();
        l.effort.as_deref() == Some("medium")
    })
    .await;
    // Back to its default: it is asked which that is.
    let r = rig.command(CommandOp::LaunchSettings {
        s: SID.into(),
        model: None,
        effort: Some("high".into()),
        mode: Some("acceptEdits".into()),
        keep: vec![],
    });
    assert!(r.ok, "{r:?}");
    let m = p.read().await.unwrap();
    assert_eq!(m["request"]["model"], "default");
    p.write(
        json!({"type": "control_response", "response": {"subtype": "success",
        "request_id": m["request_id"], "response": {}}}),
    )
    .await;
    let m = p.read().await.unwrap();
    assert_eq!(m["request"]["subtype"], "get_settings");
    p.write(set_up(&m, json!({}))).await;
    rig.until("the model is known", |e| {
        let l = e.session(SID).unwrap().launch.unwrap();
        l.settings.model.is_none() && l.model.as_deref() == Some("claude-opus-5-6")
    })
    .await;
    rig.driver.abort();
}

#[tokio::test]
async fn an_idle_process_is_let_go_and_started_again_with_resume() {
    let mut rig = Rig::new(Duration::from_millis(300));
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    p.write(result("done")).await;
    rig.write_transcript();
    // Idle for `release_after`: its input closes.
    p.let_go().await;
    p.exit(None);
    rig.until("it is released", |e| {
        e.session(SID).unwrap().launch.unwrap().held.as_deref() == Some("released")
    })
    .await;
    assert!(lock(&rig.engine).session(SID).unwrap().rc);
    let r = rig.send("again");
    assert!(r.ok, "{r:?}");
    let mut p = rig.proc().await;
    assert!(p.spec.resume);
    assert_eq!(user_text(&p.read().await.unwrap()), Some("again"));
    assert_eq!(rig.held().as_deref(), Some("daemon"));
    rig.driver.abort();
}

impl Rig {
    /// Another checkout is put where `repo` was.
    fn replace_repo(&self) {
        replace(&self.repo);
    }

    /// The process `p`, idle, is let go of, and gone.
    async fn released(&self, p: &mut Fake) {
        p.let_go().await;
        p.exit(None);
        self.until("it is released", |e| {
            e.session(SID).unwrap().launch.unwrap().held.as_deref() == Some("released")
        })
        .await;
    }

    /// The next instruction starts nothing, and says why.
    async fn refused_for_its_directory(&mut self) {
        let mut events = lock(&self.engine).subscribe();
        assert!(self.send("go on").ok);
        let why = loop {
            let ev = tokio::time::timeout(WAIT, events.recv()).await.unwrap();
            if let EventBody::Notice { code, text, .. } = ev.unwrap().body
                && code == "session.exited"
            {
                break text;
            }
        };
        assert!(why.contains("isn't the one it ran in"), "{why}");
        assert!(self.procs.try_recv().is_err());
        assert_eq!(lock(&self.engine).session(SID).unwrap().queue, 0);
    }
}

fn replace(dir: &str) {
    std::fs::rename(dir, format!("{dir}-moved")).unwrap();
    std::fs::create_dir_all(format!("{dir}/.git")).unwrap();
}

#[tokio::test]
async fn a_conversation_isnt_resumed_in_another_checkout_at_its_path() {
    let mut rig = Rig::new(Duration::from_millis(300));
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    p.write(result("done")).await;
    rig.write_transcript();
    rig.released(&mut p).await;
    rig.replace_repo();
    rig.refused_for_its_directory().await;
    // The one it ran in is back: it goes on.
    std::fs::remove_dir_all(&rig.repo).unwrap();
    std::fs::rename(format!("{}-moved", rig.repo), &rig.repo).unwrap();
    assert!(rig.send("again").ok);
    let mut p = rig.proc().await;
    assert_eq!(user_text(&p.read().await.unwrap()), Some("again"));
    rig.driver.abort();
}

#[tokio::test]
async fn a_worktree_claude_code_made_is_the_one_it_goes_on_in() {
    let mut rig = Rig::new(Duration::from_millis(300));
    crate::engine::set_next_conversation(UUID);
    let r = rig.command(CommandOp::LaunchStart {
        agent: Agent::Claude,
        path: rig.repo.clone(),
        worktree: true,
        prompt: Some("go".into()),
        attachments: vec![],
        model: None,
        effort: None,
        mode: None,
        resume: None,
        take_over: None,
        copy: false,
        read: false,
    });
    assert!(r.ok, "{r:?}");
    let mut p = rig.proc().await;
    assert!(p.spec.worktree);
    p.read().await.unwrap();
    let tree = format!("{}/.claude/worktrees/one", rig.repo);
    std::fs::create_dir_all(&tree).unwrap();
    p.write(init(&tree)).await;
    p.write(result("done")).await;
    rig.released(&mut p).await;
    rig.write_transcript();
    assert!(rig.send("again").ok);
    let mut p = rig.proc().await;
    assert_eq!(
        (p.spec.cwd.as_str(), p.spec.worktree),
        (tree.as_str(), false)
    );
    p.read().await.unwrap();
    p.write(init(&tree)).await;
    p.write(result("done")).await;
    rig.released(&mut p).await;
    replace(&tree);
    rig.refused_for_its_directory().await;
    rig.driver.abort();
}

#[tokio::test]
async fn a_conversation_whose_directory_isnt_known_yet_goes_on_and_keeps_it() {
    let mut rig = Rig::new(Duration::from_millis(300));
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    p.write(result("done")).await;
    rig.write_transcript();
    rig.released(&mut p).await;
    // As a launch an earlier version stored.
    lock(&rig.engine).forget_dir(SID);
    assert!(rig.send("again").ok);
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    rig.until("it is known", |e| e.runs_in(SID).is_some()).await;
    p.write(init(&rig.repo)).await;
    p.write(result("done")).await;
    rig.released(&mut p).await;
    rig.replace_repo();
    rig.refused_for_its_directory().await;
    rig.driver.abort();
}

impl Fake {
    /// The turn's end, with what Claude Code's `Stop` hook lists as scheduled.
    async fn stop(&mut self, crons: Value) {
        self.write(
            json!({"type": "control_request", "request_id": "stop", "request": {
            "subtype": "hook_callback", "callback_id": STOP_HOOK,
            "input": {"hook_event_name": "Stop", "background_tasks": [], "session_crons": crons}}}),
        )
        .await;
        let answer = self.read().await.unwrap();
        assert_eq!(answer["response"]["request_id"], "stop", "{answer}");
        assert_eq!(answer["response"]["response"], json!({}));
        self.write(result("done")).await;
    }

    async fn tasks(&mut self, tasks: Value, waiting: Value) {
        self.write(
            json!({"type": "system", "subtype": "background_tasks_changed",
            "tasks": tasks, "waiting_task_ids": waiting}),
        )
        .await;
    }

    /// The driver asks what is under way in the idle process, with its hooks as at the start.
    async fn asked(&mut self) -> Value {
        let m = self.read().await.expect("it was let go of unasked");
        assert_eq!(m["request"]["subtype"], "initialize", "{m}");
        let hooks = &m["request"]["hooks"];
        assert_eq!(hooks["PreToolUse"][0]["hookCallbackIds"][0], PRE_TOOL_HOOK);
        assert_eq!(hooks["PreToolUse"][0]["onFailure"], "block");
        assert_eq!(hooks["Stop"][0]["hookCallbackIds"][0], STOP_HOOK);
        m
    }

    /// The answer to it: `tasks` background tasks, and `crons`.
    async fn says(&mut self, m: &Value, tasks: u64, crons: Value) {
        let mut answer = initialized(m, "2.1.354", "default");
        let count = crons.as_array().unwrap().len();
        answer["response"]["response"]["work_in_flight"] = json!({"background_tasks": tasks,
            "session_crons": count, "session_cron_list": crons, "busy": false});
        self.write(answer).await;
        if tasks == 0 {
            // As Claude Code does after each `initialize`: the list, though nothing changed.
            self.tasks(json!([]), Value::Null).await;
        }
    }

    /// Asked, with nothing under way: it is let go of.
    async fn let_go(&mut self) {
        let m = self.asked().await;
        self.says(&m, 0, json!([])).await;
        assert!(self.read().await.is_none());
    }

    /// Whether nothing is asked of it for a while longer than `release_after`.
    async fn kept(&mut self) -> bool {
        tokio::time::timeout(Duration::from_millis(400), self.input.next_line())
            .await
            .is_err()
    }
}

fn cron(id: &str, recurring: bool, prompt: &str) -> Value {
    json!({"id": id, "schedule": "*/5 * * * *", "recurring": recurring, "prompt": prompt,
        "next_fire_at": 1798017848983.034})
}

/// What devices are shown besides the turn: each one's kind, id and description.
fn shown(rig: &Rig) -> Vec<(String, String, String)> {
    let s = lock(&rig.engine).session(SID).unwrap();
    s.background
        .into_iter()
        .map(|t| (t.kind, t.id, t.description))
        .collect()
}

fn entry(kind: &str, id: &str, description: &str) -> (String, String, String) {
    (kind.into(), id.into(), description.into())
}

/// A rig whose processes are asked once idle for 100 ms, and the first turn of one, begun.
async fn begun() -> (Rig, Fake) {
    let mut rig = Rig::new(Duration::from_millis(100));
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    (rig, p)
}

#[tokio::test]
async fn a_process_with_something_scheduled_is_kept() {
    let (rig, mut p) = begun().await;
    let check = cron("c1", true, "Check the build");
    p.stop(json!([check])).await;
    // Asked each time it has been idle, and kept while it says so.
    for _ in 0..2 {
        let m = p.asked().await;
        assert_eq!(shown(&rig), [entry("schedule", "c1", "Check the build")]);
        p.says(&m, 0, json!([check])).await;
    }
    // Its turn, which Claude Code starts by itself, ends in an error: no `Stop`. It has
    // expired since, which the process says as it is asked.
    p.write(init(&rig.repo)).await;
    p.write(result("")).await;
    p.let_go().await;
    assert!(shown(&rig).is_empty());
    rig.driver.abort();
}

#[tokio::test]
async fn a_resumed_conversations_schedules_are_known_before_its_first_turn_ends() {
    let mut rig = Rig::new(Duration::from_millis(100));
    rig.launch("go");
    let mut p = rig.proc_raw().await;
    let m = p.asked().await;
    let once = cron("w1", false, "Go on");
    p.says(&m, 0, json!([once])).await;
    let m = p.read().await.unwrap();
    p.write(set_up(&m, json!({"defaultMode": "default"}))).await;
    p.read().await.unwrap();
    assert_eq!(shown(&rig), [entry("schedule", "w1", "Go on")]);
    // The turn is interrupted: no `Stop` says what is scheduled.
    p.write(init(&rig.repo)).await;
    p.write(result("")).await;
    let m = p.asked().await;
    p.says(&m, 0, json!([once])).await;
    // An instruction meanwhile is taken: the answer that comes during its turn, that nothing
    // is under way, ends nothing.
    let m = p.asked().await;
    assert!(rig.send("more").ok);
    assert_eq!(user_text(&p.read().await.unwrap()), Some("more"));
    p.says(&m, 0, json!([])).await;
    assert!(p.kept().await);
    p.write(result("done")).await;
    p.let_go().await;
    rig.driver.abort();
}

#[tokio::test]
async fn a_process_that_never_says_what_is_under_way_isnt_kept_for_good() {
    let (rig, mut p) = begun().await;
    let mut later = cron("w1", false, "Go on");
    later["next_fire_at"] = json!(crate::util::now_ms() as f64 + 3_600_000.5);
    p.stop(json!([later])).await;
    // What it listed last is still to come: kept, however often it says nothing.
    for _ in 0..MAX_UNSAID + 1 {
        let m = p.asked().await;
        p.write(initialized(&m, "2.1.354", "default")).await;
    }
    // Then one long overdue, as of the turn's end.
    let m = p.asked().await;
    p.says(&m, 0, json!([cron("w2", false, "Go on")])).await;
    // An answer without it, an error, and again none of it.
    let m = p.asked().await;
    p.write(initialized(&m, "2.1.354", "default")).await;
    let m = p.asked().await;
    p.write(
        json!({"type": "control_response", "response": {"subtype": "error",
        "request_id": m["request_id"], "error": "busy"}}),
    )
    .await;
    let m = p.asked().await;
    p.write(initialized(&m, "2.1.354", "default")).await;
    assert!(p.read().await.is_none());
    rig.driver.abort();
}

#[test]
fn what_was_listed_counts_until_after_its_time_or_for_a_day() {
    let due = |v: &Value, now: i64| still_due(&Schedule::all(std::slice::from_ref(v)), 1000, now);
    let at = 1798017848983;
    let once = cron("a", false, "x");
    assert!(due(&once, at + SCHEDULE_GRACE_MS - 1));
    assert!(!due(&once, at + SCHEDULE_GRACE_MS));
    // Again and again: until its next time as well, if that is later than a day on.
    let weekly = cron("b", true, "x");
    assert!(due(&weekly, at) && !due(&weekly, at + SCHEDULE_GRACE_MS));
    let mut often = weekly.clone();
    often["next_fire_at"] = json!(2000);
    assert!(due(&often, 1000 + RECURRING_MS - 1) && !due(&often, 1000 + RECURRING_MS));
    // Without a time.
    let mut unknown = once.clone();
    unknown["next_fire_at"] = Value::Null;
    assert!(due(&unknown, 1000 + RECURRING_MS - 1) && !due(&unknown, 1000 + RECURRING_MS));
    assert!(!still_due(&[], 1000, 1000));
}

/// A turn of its own begins with the command that starts it, before `init` says so.
#[tokio::test]
async fn a_command_started_as_an_idle_process_is_let_go_of_keeps_it() {
    let (rig, mut p) = begun().await;
    p.stop(json!([])).await;
    let command = |id: &str, state: &str| {
        json!({"type": "command_lifecycle", "command_uuid": id, "state": state,
            "wakeup_source": "loop_wakeup"})
    };
    let m = p.asked().await;
    p.says(&m, 0, json!([])).await;
    p.write(command("c1", "started")).await;
    // Neither goes nor is asked, however long its turn takes to begin.
    assert!(p.kept().await);
    p.write(init(&rig.repo)).await;
    p.stop(json!([])).await;
    // The turn's end was the command's too: what is said of it later changes nothing.
    p.write(command("c1", "completed")).await;
    // One that ends without a turn: idle again from then on.
    let m = p.asked().await;
    p.says(&m, 0, json!([])).await;
    p.write(command("c2", "started")).await;
    assert!(p.kept().await);
    p.write(command("c2", "cancelled")).await;
    // One only queued, or ended without having started here, keeps nothing.
    let m = p.asked().await;
    p.write(command("c3", "queued")).await;
    p.write(command("c4", "completed")).await;
    p.says(&m, 0, json!([])).await;
    assert!(p.read().await.is_none());
    rig.driver.abort();
}

/// A turn a schedule begins shows as running from its start, with nothing but text in it, so
/// the conversation opened at the Mac meanwhile doesn't cut it off.
#[tokio::test]
async fn a_scheduled_turn_of_text_alone_ends_before_the_mac_gets_the_conversation() {
    let (rig, mut p) = begun().await;
    let check = cron("c1", true, "Check the build");
    p.stop(json!([check])).await;
    let m = p.asked().await;
    p.says(&m, 0, json!([check])).await;
    assert_eq!(rig.turn(), TurnState::Idle);
    p.write(json!({"type": "command_lifecycle", "command_uuid": "c1", "state": "started"}))
        .await;
    p.write(init(&rig.repo)).await;
    rig.until("the scheduled turn runs", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    let mut events = lock(&rig.engine).subscribe();
    lock(&rig.engine).owned_mac(SID, Some(mac::MacHold::TERMINAL));
    assert_eq!(rig.held().as_deref(), Some("daemon"));
    assert!(p.kept().await);
    p.write(result("The build is green.")).await;
    let reply = tokio::time::timeout(WAIT, async {
        loop {
            if let EventBody::MessageAssistant {
                is_final, markdown, ..
            } = events.recv().await.unwrap().body
            {
                return (is_final, markdown);
            }
        }
    })
    .await
    .expect("no reply shown");
    assert_eq!(reply, (true, "The build is green.".to_owned()));
    rig.driver.abort();
}

#[tokio::test]
async fn what_begins_as_an_idle_process_is_let_go_of_keeps_it() {
    let (rig, mut p) = begun().await;
    p.stop(json!([])).await;
    // It says that nothing is under way, and then starts a turn of its own.
    let m = p.asked().await;
    p.says(&m, 0, json!([])).await;
    p.write(init(&rig.repo)).await;
    assert!(p.kept().await);
    assert_eq!(rig.held().as_deref(), Some("daemon"));
    p.stop(json!([])).await;
    // A task moved to the background.
    let m = p.asked().await;
    p.says(&m, 0, json!([])).await;
    let task = json!({"task_id": "b1", "task_type": "local_bash", "description": "sleep"});
    p.tasks(json!([task]), Value::Null).await;
    assert!(p.kept().await);
    p.tasks(json!([]), Value::Null).await;
    // An instruction: this process gets it, and its turn's end waits for the next as usual.
    let m = p.asked().await;
    p.says(&m, 0, json!([])).await;
    assert!(rig.send("more").ok);
    assert_eq!(user_text(&p.read().await.unwrap()), Some("more"));
    p.write(init(&rig.repo)).await;
    p.stop(json!([])).await;
    assert_eq!(rig.held().as_deref(), Some("daemon"));
    assert!(rig.send("and more").ok);
    assert_eq!(user_text(&p.read().await.unwrap()), Some("and more"));
    p.write(result("done")).await;
    p.let_go().await;
    // Gone: the next one starts a process.
    assert_eq!(rig.held().as_deref(), Some("releasing"));
    rig.driver.abort();
}

#[tokio::test]
async fn a_task_moved_to_the_background_later_keeps_the_process() {
    let (rig, mut p) = begun().await;
    let agent = json!({"task_id": "a1", "task_type": "local_agent", "subagent_type": "Explore",
        "description": "Look around"});
    let mut started = agent.clone();
    started["type"] = json!("system");
    started["subtype"] = json!("task_started");
    started["tool_use_id"] = json!("t1");
    started["is_backgrounded"] = json!(false);
    p.write(started).await;
    p.tasks(json!([agent]), Value::Null).await;
    p.stop(json!([])).await;
    assert!(p.kept().await);
    let agent = entry("subagent", "a1", "Look around");
    assert_eq!(shown(&rig), std::slice::from_ref(&agent));
    // Between turns: it ended its turn, and goes on once the command it left running ends.
    // Devices are shown each change as it comes.
    p.tasks(
        json!([{"task_id": "b1", "task_type": "local_bash", "description": "sleep"}]),
        json!(["a1"]),
    )
    .await;
    assert!(p.kept().await);
    assert_eq!(shown(&rig), [agent.clone(), entry("shell", "b1", "sleep")]);
    p.tasks(json!([]), json!(["a1"])).await;
    assert!(p.kept().await);
    assert_eq!(shown(&rig), [agent]);
    // What runs elsewhere doesn't need the process, which goes with no other turn.
    p.tasks(
        json!([{"task_id": "r1", "task_type": "remote_agent", "off_host": true}]),
        Value::Null,
    )
    .await;
    let m = p.asked().await;
    assert!(shown(&rig).is_empty());
    p.says(&m, 1, json!([])).await;
    assert!(p.read().await.is_none());
    rig.driver.abort();
}

#[tokio::test]
async fn a_conversation_open_at_the_mac_is_followed_there_and_takes_what_waited_once_closed() {
    let mut rig = Rig::new(Duration::from_secs(600));
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    p.write(result("done")).await;
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    // Another process has the conversation open: this test's own pid stands for it.
    let dir = rig._dir.path().join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    let me = std::process::id();
    std::fs::write(
        dir.join(format!("{me}.json")),
        json!({"pid": me, "sessionId": UUID, "cwd": rig.repo, "kind": "interactive"}).to_string(),
    )
    .unwrap();
    let watcher = tokio::spawn(watch_mac(rig.engine.clone(), dir.clone()));
    let tails = tokio::spawn(crate::control::follow_transcripts(rig.engine.clone()));
    assert!(p.read().await.is_none());
    p.exit(None);
    rig.until("it is at the Mac", |e| {
        e.session(SID).unwrap().launch.unwrap().held.as_deref() == Some("mac")
    })
    .await;
    // What is said there is shown as it is said, a turn of the PC, with the tools it calls.
    let mut events = lock(&rig.engine).subscribe();
    let mut all = lock(&rig.engine).subscribe();
    rig.append_transcript(&[
        json!({"type": "user", "sessionId": UUID, "message": {"content": "at the Mac"}}),
        json!({"type": "assistant", "message": {"content": [
            {"type": "text", "text": "On it."}, {"type": "tool_use", "id": "t1", "name": "Edit",
                "input": {"file_path": "/r/a", "old_string": "a", "new_string": "b"}}],
            "stop_reason": "tool_use"}}),
        json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]}}),
        // What was sent to the API repeats it.
        json!({"type": "api-request-blob", "message": {"content": [
            {"type": "tool_use", "id": "t1", "name": "Edit"}]}}),
        json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "t2", "name": "Bash", "input": {"command": "ls"}}],
            "stop_reason": "tool_use"}}),
        json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "Here."}],
            "stop_reason": "end_turn"}}),
    ]);
    assert_eq!(
        heard(&mut events, "final: Here.").await,
        ["pc: at the Mac", "text: On it.", "final: Here."]
    );
    let tools: Vec<_> = std::iter::from_fn(|| all.try_recv().ok())
        .filter_map(|e| match e.body {
            EventBody::ToolStarted { summary, diff, .. } => Some((summary, diff.is_some(), None)),
            EventBody::ToolFinished { ok, excerpt, .. } => {
                Some((excerpt.unwrap_or_default(), false, Some(ok)))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        tools,
        [
            ("Edit /r/a".to_owned(), true, None),
            ("ok".to_owned(), false, Some(true)),
            ("Bash: ls".to_owned(), false, None),
            // The turn was interrupted, with no result of it.
            (String::new(), false, Some(false)),
        ]
    );
    assert_eq!(
        lock(&rig.engine).session(SID).unwrap().turn,
        TurnState::Idle
    );
    // An instruction meanwhile waits until it is closed there.
    let r = rig.send("hi");
    assert_eq!(
        (r.ok, r.message.as_deref()),
        (
            true,
            Some("queued; it will be delivered once the conversation is closed at the Mac")
        ),
        "{r:?}"
    );
    assert!(rig.procs.try_recv().is_err());
    // Closed there: the daemon takes it up and delivers it, showing nothing twice.
    std::fs::remove_file(dir.join(format!("{me}.json"))).unwrap();
    let mut p = rig.proc().await;
    assert!(p.spec.resume);
    assert_eq!(user_text(&p.read().await.unwrap()), Some("hi"));
    assert_eq!(timeline(&mut events, "hi").await, ["device: hi"]);
    tails.abort();
    watcher.abort();
    rig.driver.abort();
}

#[tokio::test]
async fn a_process_that_fails_to_start_or_exits_says_so() {
    let mut rig = Rig::new(Duration::from_secs(600));
    *rig.spawner.fail.lock().unwrap() = Some(Text::command_not_found("claude"));
    rig.launch("go");
    rig.until("the instruction is dropped", |e| {
        e.session(SID).unwrap().queue == 0
    })
    .await;
    assert_eq!(rig.held().as_deref(), Some("released"));
    assert!(rig.send("again").ok);
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    // It dies mid-turn.
    p.exit(Some(Text::plain("killed")));
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    assert_eq!(rig.held().as_deref(), Some("released"));
    rig.driver.abort();
}

#[tokio::test]
async fn the_driver_lets_every_process_go_when_the_daemon_stops() {
    let mut rig = Rig::new(Duration::from_secs(600));
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    lock(&rig.engine).stop_owned_driver();
    // Its group is signalled (none here) and its input closes, at once.
    assert!(p.read().await.is_none());
    p.exit(None);
    tokio::time::timeout(WAIT, rig.driver)
        .await
        .unwrap()
        .unwrap();
}

#[test]
fn the_arguments_name_the_conversation_and_settings() {
    let spec = Spawn {
        sid: SID.into(),
        run: 1,
        agent: Agent::Claude,
        launch: "abcdefgh".into(),
        copy_of: None,
        check_idle: false,
        dir: None,
        ran: false,
        known: false,
        sent: None,
        work: vec![],
        turn: None,
        ending: false,
        conversation: UUID.into(),
        cwd: "/tmp".into(),
        worktree: true,
        resume: false,
        name: Some("fix it".into()),
        settings: LaunchSettings {
            model: Some("opus".into()),
            effort: Some("high".into()),
            mode: Some("plan".into()),
        },
        allow_unsafe: false,
    };
    let args = claude_args(&spec);
    let has = |a: &str, b: &str| args.windows(2).any(|w| w == [a, b]);
    assert!(has("--session-id", UUID) && has("--name", "fix it"));
    assert!(has("--input-format", "stream-json") && has("--output-format", "stream-json"));
    assert!(has("--permission-prompt-tool", "stdio"));
    assert!(args.iter().any(|a| a == "--worktree"));
    assert!(has("--model", "opus") && has("--permission-mode", "plan"));
    let args = claude_args(&Spawn {
        resume: true,
        worktree: false,
        ..spec.clone()
    });
    assert!(args.windows(2).any(|w| w == ["--resume", UUID]));
    assert!(
        !args
            .iter()
            .any(|a| a == "--session-id" || a == "--name" || a == "--fork-session")
    );
    // The mode is always named; denrei's `manual` is Claude Code's `default`.
    let mut manual = spec.clone();
    manual.settings.mode = Some("manual".into());
    assert!(
        claude_args(&manual)
            .windows(2)
            .any(|w| w == ["--permission-mode", "default"])
    );
    assert!(inherited_from_claude("CLAUDECODE") && inherited_from_claude("CLAUDE_CODE_ENTRYPOINT"));
    assert!(!inherited_from_claude("CLAUDE_CONFIG_DIR"));
}

#[tokio::test]
async fn nothing_is_given_to_an_old_or_unsafe_claude_code() {
    for (version, mode) in [("2.1.300", "default"), ("2.1.354", "bypassPermissions")] {
        let mut rig = Rig::new(Duration::from_secs(600));
        rig.launch("go");
        let mut p = rig.proc_raw().await;
        let m = p.read().await.unwrap();
        assert_eq!(m["request"]["subtype"], "initialize");
        p.write(initialized(&m, version, mode)).await;
        // Its input closes without the instruction; its end says why.
        assert!(p.read().await.is_none(), "{version} {mode}");
        p.exit(None);
        rig.until("the instruction is dropped", |e| {
            e.session(SID).unwrap().queue == 0
        })
        .await;
        assert_eq!(rig.held().as_deref(), Some("released"));
        rig.driver.abort();
    }
}

#[tokio::test]
async fn a_mode_the_daemon_doesnt_allow_reported_in_a_status_ends_the_process_at_once() {
    let mut rig = Rig::new(Duration::from_secs(600));
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    p.write(
        json!({"type": "system", "subtype": "status", "permissionMode": "bypassPermissions",
        "session_id": UUID}),
    )
    .await;
    // Its input closes: the daemon ends it.
    assert!(p.read().await.is_none());
    p.exit(None);
    rig.driver.abort();
}

#[tokio::test]
async fn every_tool_call_goes_through_the_daemons_hook() {
    let mut rig = Rig::new(Duration::from_secs(600));
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    // A Read Claude Code's own rules allow: the hook is asked all the same.
    let input = json!({"session_id": UUID, "hook_event_name": "PreToolUse",
        "permission_mode": "default", "tool_name": "Read",
        "tool_input": {"file_path": format!("{}/a.txt", rig.repo)}, "tool_use_id": "t1"});
    p.write(
        json!({"type": "control_request", "request_id": "h1", "request": {
        "subtype": "hook_callback", "callback_id": PRE_TOOL_HOOK, "input": input,
        "tool_use_id": "t1"}}),
    )
    .await;
    let m = p.read().await.unwrap();
    assert_eq!(m["response"]["request_id"], "h1");
    assert_eq!(m["response"]["subtype"], "success");
    // In bypassPermissions, which the daemon doesn't allow: denied, and the process ends.
    let mut input = input.clone();
    input["permission_mode"] = json!("bypassPermissions");
    input["tool_use_id"] = json!("t2");
    p.write(
        json!({"type": "control_request", "request_id": "h2", "request": {
        "subtype": "hook_callback", "callback_id": PRE_TOOL_HOOK, "input": input,
        "tool_use_id": "t2"}}),
    )
    .await;
    let m = p.read().await.unwrap();
    assert_eq!(
        m["response"]["response"]["hookSpecificOutput"]["permissionDecision"],
        "deny"
    );
    assert!(p.read().await.is_none());
    p.exit(None);
    rig.until("it is let go", |e| {
        e.session(SID).unwrap().launch.unwrap().held.as_deref() == Some("released")
    })
    .await;
    rig.driver.abort();
}

/// An image in a tool's result (as MCP tools give it) reaches devices with the tool's end,
/// as a copy of its own: from what the model is given, or from what the tool reports beside
/// it (`tool_use_result`), which may have only metadata.
#[tokio::test]
async fn an_image_in_a_tools_result_is_shown() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let dir = crate::attach::ensure_dir(&rig._dir.path().join("attachments")).unwrap();
    lock(&rig.engine).set_attachments_dir(dir.clone());
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    let png = |w| data_encoding::BASE64.encode(&crate::attach::tests::png(w, 20, false));
    let block = |w| {
        json!({"type": "image", "source": {"type": "base64", "media_type": "image/png",
            "data": png(w)}})
    };
    let taken = json!({"type": "text", "text": "taken"});
    let tool = "mcp__browser__screenshot";
    for (id, content, structured, width) in [
        ("t1", json!([taken, block(40)]), Value::Null, Some(40)),
        (
            "t2",
            json!([taken, block(41)]),
            json!({"title": "Home", "ms": 12}),
            Some(41),
        ),
        (
            "t3",
            json!([taken]),
            json!({"file": {"type": "image", "source": {"data": png(42)}}}),
            Some(42),
        ),
        ("t4", json!([block(43)]), json!([block(43)]), Some(43)),
        ("t5", json!("taken"), json!({"title": "Home"}), None),
        // From a list, when the model is given a text in its place.
        ("t6", json!("saved"), json!([taken, block(44)]), Some(44)),
        // With an image in both, it is the one the model is given.
        (
            "t7",
            json!([taken, block(45)]),
            json!([block(46)]),
            Some(45),
        ),
    ] {
        p.write(
            json!({"type": "assistant", "message": {"role": "assistant", "content": [
            {"type": "tool_use", "id": id, "name": tool, "input": {}}]}}),
        )
        .await;
        p.pre_tool(id, tool, json!({})).await;
        let mut events = lock(&rig.engine).subscribe();
        let mut msg = json!({"type": "user", "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": id, "content": content}]}});
        if !structured.is_null() {
            msg["tool_use_result"] = structured;
        }
        p.write(msg).await;
        let image = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let EventBody::ToolFinished { image, .. } = events.recv().await.unwrap().body {
                    return image;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(image.as_ref().map(|i| i.width), width, "{id}");
        if let Some(i) = image {
            assert!(dir.join(format!("{}.jpg", i.id)).exists(), "{id}");
        }
    }
    rig.driver.abort();
}

#[tokio::test]
async fn a_stop_interrupts_only_its_own_turn_and_a_refused_one_goes_on() {
    let mut rig = Rig::new(Duration::from_secs(600));
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    rig.until("the turn runs", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    let r = rig.command(CommandOp::TurnStop {
        s: SID.into(),
        generation: None,
    });
    assert!(r.ok, "{r:?}");
    let m = p.read().await.unwrap();
    assert_eq!(m["request"]["subtype"], "interrupt");
    // Claude Code refuses it: the turn goes on.
    p.write(
        json!({"type": "control_response", "response": {"subtype": "error",
        "request_id": m["request_id"], "error": "no turn"}}),
    )
    .await;
    rig.until("the turn runs again", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    rig.driver.abort();
}

#[tokio::test]
async fn a_start_waits_while_the_conversation_is_open_elsewhere() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let dir = rig
        ._dir
        .path()
        .canonicalize()
        .unwrap()
        .join("claude/sessions");
    std::fs::create_dir_all(&dir).unwrap();
    let me = std::process::id();
    std::fs::write(
        dir.join(format!("{me}.json")),
        json!({"pid": me, "sessionId": UUID}).to_string(),
    )
    .unwrap();
    rig.launch("go");
    rig.until("it is the Mac's", |e| {
        e.session(SID).unwrap().launch.unwrap().held.as_deref() == Some("mac")
    })
    .await;
    assert_eq!(lock(&rig.engine).session(SID).unwrap().queue, 1);
    assert!(rig.procs.try_recv().is_err());
    // Closed there: it starts, with the instruction.
    std::fs::remove_file(dir.join(format!("{me}.json"))).unwrap();
    lock(&rig.engine).owned_mac(SID, None);
    let mut p = rig.proc().await;
    assert_eq!(user_text(&p.read().await.unwrap()), Some("go"));
    rig.driver.abort();
}

#[test]
fn records_are_read_only_from_regular_files_of_their_size() {
    let dir = tempfile::tempdir().unwrap();
    let me = std::process::id();
    let real = dir.path().join("real.txt");
    std::fs::write(&real, json!({"pid": me, "sessionId": UUID}).to_string()).unwrap();
    std::os::unix::fs::symlink(&real, dir.path().join(format!("{me}.json"))).unwrap();
    // A link isn't followed: the live pid is listed with no conversation.
    let listed = live_records(dir.path()).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!((listed[0].pid, &listed[0].conversation), (me, &None));
    assert_eq!(live_records(&dir.path().join("none")), Some(vec![]));
    // Its conversation can't be told: maybe the Mac's, unless the process is the daemon's.
    assert_eq!(held_elsewhere(dir.path(), UUID, &[]), Seen::Unreadable);
    assert_eq!(held_elsewhere(dir.path(), UUID, &[me]), Seen::Free);
    // Nor can that of a record naming no process.
    std::fs::write(dir.path().join("x.json"), "{").unwrap();
    assert_eq!(live_records(dir.path()), None);
    assert_eq!(held_elsewhere(dir.path(), UUID, &[me]), Seen::Unreadable);
}

#[test]
fn versions_are_compared_by_number() {
    assert!(version_ok("2.1.354"));
    assert!(version_ok("2.1.354 (Claude Code)"));
    assert!(version_ok("2.2.0") && version_ok("10.0.1"));
    assert!(!version_ok("2.1.353") && !version_ok("") && !version_ok("x"));
}

#[tokio::test]
async fn long_lines_are_skipped_and_bad_utf8_is_read() {
    let mut data = vec![b'a'; LINE_MAX + 10];
    data.push(b'\n');
    data.extend_from_slice(b"ok \xff\n");
    data.extend_from_slice(b"last");
    let r: Pin<Box<dyn AsyncRead + Send + Sync>> = Box::pin(std::io::Cursor::new(data));
    let mut lines = Lines::new(r);
    assert_eq!(lines.next_line().await.as_deref(), Some("ok \u{fffd}"));
    assert_eq!(lines.next_line().await.as_deref(), Some("last"));
    assert_eq!(lines.next_line().await, None);
}

#[tokio::test]
async fn settings_changed_while_a_process_ends_go_to_the_next_one() {
    let mut rig = Rig::new(Duration::from_millis(300));
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    p.write(result("done")).await;
    rig.write_transcript();
    // Its input closes, but it hasn't exited yet.
    p.let_go().await;
    assert_eq!(rig.held().as_deref(), Some("releasing"));
    let r = rig.send("again");
    assert!(r.ok, "{r:?}");
    let r = rig.command(CommandOp::LaunchSettings {
        s: SID.into(),
        model: Some("opus".into()),
        effort: None,
        mode: Some("acceptEdits".into()),
        keep: vec![],
    });
    assert!(r.ok, "{r:?}");
    // The driver has heard of them before the exit: otherwise the next process starts without, and
    // is told of them at once.
    tokio::time::sleep(Duration::from_millis(20)).await;
    p.exit(None);
    let mut p = rig.proc().await;
    assert!(p.spec.resume);
    assert_eq!(p.spec.settings.model.as_deref(), Some("opus"));
    assert_eq!(p.spec.settings.mode.as_deref(), Some("acceptEdits"));
    assert_eq!(user_text(&p.read().await.unwrap()), Some("again"));
    // Started with them, so nothing of them waits for an answer: a mode it changes itself
    // shows.
    p.write(
        json!({"type": "system", "subtype": "status", "permissionMode": "plan",
        "session_id": UUID}),
    )
    .await;
    let mode = || {
        lock(&rig.engine)
            .session(SID)
            .unwrap()
            .launch
            .unwrap()
            .settings
            .mode
    };
    for _ in 0..100 {
        if mode().as_deref() == Some("plan") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(mode().as_deref(), Some("plan"));
    rig.driver.abort();
}

#[tokio::test]
async fn a_start_let_go_of_before_it_began_ends_the_release() {
    let mut rig = Rig::new(Duration::from_secs(600));
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    p.write(result("done")).await;
    rig.write_transcript();
    let release = || CommandOp::SessionRelease {
        s: SID.into(),
        interrupt: false,
    };
    assert!(rig.command(release()).ok);
    // Its input closes, but it hasn't exited yet; an instruction asks for the next process,
    // and a second release lets that one go before it started.
    assert!(p.read().await.is_none());
    assert!(rig.send("again").ok);
    assert_eq!(rig.held().as_deref(), Some("daemon"));
    let r = rig.command(release());
    assert!(r.ok, "{r:?}");
    assert_eq!(
        r.detail.as_ref().and_then(|d| d["code"].as_str()),
        Some("releasing")
    );
    p.exit(None);
    // No process starts, and the conversation is free.
    rig.until("it is released", |e| {
        e.session(SID).unwrap().launch.unwrap().held.as_deref() == Some("released")
    })
    .await;
    rig.driver.abort();
}

fn alive(pid: u32) -> bool {
    (unsafe { libc::kill(pid as libc::pid_t, 0) }) == 0
}

async fn until_gone(pid: u32) -> bool {
    for _ in 0..100 {
        if !alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test]
async fn a_group_ends_before_its_leader_is_reaped_and_isnt_signalled_after() {
    // The leader leaves a process in its group and exits.
    let mut child = tokio::process::Command::new("/bin/sh")
        .args(["-c", "sleep 30 & echo $!; exit 0"])
        .stdout(std::process::Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = child.id().unwrap();
    let mut out = String::new();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    stdout.read_line(&mut out).await.unwrap();
    let left: u32 = out.trim().parse().unwrap();
    let group = Group::new(pid);
    tokio::time::timeout(WAIT, exited(pid)).await.unwrap();
    // Exited, not reaped: its pid is still its own.
    assert!(crate::launch::proc_start(pid).is_some() || alive(pid));
    let status = group.end(|| child.try_wait()).unwrap().unwrap();
    assert!(status.success());
    // Gone before the leader was reaped.
    #[cfg(target_os = "macos")]
    assert!(!alive(left));
    assert!(until_gone(left).await, "what it left in its group ended");
    assert!(*group.reaped.lock().unwrap());
}

#[tokio::test]
async fn a_leftover_is_signalled_only_while_its_start_time_matches() {
    let child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = child.id();
    let start = crate::launch::proc_start(pid).unwrap();
    // Reaped as it ends (it is the test's child, not a daemon's that was killed).
    let reaper = std::thread::spawn(move || {
        let mut child = child;
        child.wait()
    });
    // Another process's start time: the pid is another process's, left alone.
    assert!(end_leftover("l", pid, "1.000000").await);
    assert!(alive(pid));
    assert!(end_leftover("l", pid, &start).await);
    reaper.join().unwrap().unwrap();
    assert!(!alive(pid));
}

#[tokio::test]
async fn only_the_leftover_itself_is_ended_not_what_it_left_in_its_group() {
    use std::io::BufRead;
    // It exits on SIGTERM; what it started ignores SIGTERM and stays in its group.
    let mut child = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            "trap 'exit 0' TERM; (trap '' TERM; exec sleep 30) & echo $!; wait",
        ])
        .process_group(0)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let mut line = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let left: u32 = line.trim().parse().unwrap();
    let start = crate::launch::proc_start(pid).unwrap();
    let reaper = std::thread::spawn(move || child.wait());
    assert!(end_leftover("l", pid, &start).await);
    reaper.join().unwrap().unwrap();
    assert_eq!(left_of(pid, &start), Left::Gone);
    // Its group isn't the daemon's to signal: what it started is left alone.
    assert!(alive(left));
    unsafe { libc::kill(left as libc::pid_t, libc::SIGKILL) };
    assert!(until_gone(left).await);
}

#[tokio::test]
async fn an_instruction_or_a_decision_is_delivered_once_it_is_written() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let mut events = lock(&rig.engine).subscribe();
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    // Taken by the process (written to its input), then delivered.
    let mut states = Vec::new();
    for _ in 0..50 {
        while let Ok(ev) = events.try_recv() {
            if let EventBody::PromptState { state, .. } = ev.body {
                states.push(state);
            }
        }
        if states.contains(&denrei_proto::PromptState::Delivered) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let sent = states
        .iter()
        .position(|s| *s == denrei_proto::PromptState::Sent);
    let delivered = states
        .iter()
        .position(|s| *s == denrei_proto::PromptState::Delivered);
    assert!(sent.is_some() && sent < delivered, "{states:?}");
    p.write(init(&rig.repo)).await;
    p.write(
        json!({"type": "control_request", "request_id": "r1", "request": {
        "subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "make"},
        "tool_use_id": "toolu_1"}}),
    )
    .await;
    rig.until("the approval is shown", |e| e.session_approvals(SID) == 1)
        .await;
    // The process stops reading its input: the decision can't be written.
    let (gone, _) = tokio::io::duplex(1);
    drop(std::mem::replace(
        &mut p.input,
        BufReader::new(tokio::io::split(gone).0).lines(),
    ));
    let r = rig.command(CommandOp::ApprovalDecide {
        s: SID.into(),
        n: 1,
        decision: Decision::Allow,
        reason: None,
        digest: None,
    });
    assert!(r.ok, "{r:?}");
    let mut resolved = None;
    for _ in 0..100 {
        while let Ok(ev) = events.try_recv() {
            if let EventBody::ApprovalResolved { decision, .. } = ev.body {
                resolved = Some(decision);
            }
        }
        if resolved == Some(denrei_proto::ApprovalResolution::Expired) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Shown as decided first, then corrected: it never reached the tool.
    assert_eq!(resolved, Some(denrei_proto::ApprovalResolution::Expired));
    rig.driver.abort();
}

impl Rig {
    /// Appends `lines` to the session's transcript.
    fn append_transcript(&self, lines: &[Value]) {
        use std::io::Write;
        let path = lock(&self.engine).session_transcript(SID).unwrap();
        std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
    }
}

fn said(role: &str, text: &str) -> Value {
    json!({"type": role, "message": {"content": [{"type": "text", "text": text}]}})
}

/// What devices are told of messages until device instruction `until` shows, in order: the
/// PC's prompts as `pc: ...`, the device's as `device: ...`, replies as `final: ...` or
/// `text: ...`, and notices by their text.
async fn timeline(
    events: &mut tokio::sync::broadcast::Receiver<denrei_proto::Event>,
    until: &str,
) -> Vec<String> {
    heard(events, &format!("device: {until}")).await
}

/// As [`timeline`], until line `until`.
async fn heard(
    events: &mut tokio::sync::broadcast::Receiver<denrei_proto::Event>,
    until: &str,
) -> Vec<String> {
    let mut out = Vec::new();
    let end = Instant::now() + WAIT;
    loop {
        match tokio::time::timeout_at(end.into(), events.recv()).await {
            Ok(Ok(ev)) => {
                let line = match ev.body {
                    EventBody::MessageUser { origin, text, .. } => {
                        let who = if origin == denrei_proto::Origin::Pc {
                            "pc"
                        } else {
                            "device"
                        };
                        format!("{who}: {text}")
                    }
                    EventBody::MessageAssistant {
                        is_final, markdown, ..
                    } => {
                        format!("{}: {markdown}", if is_final { "final" } else { "text" })
                    }
                    EventBody::Notice { code, text, .. } if code == "session.caught_up" => text,
                    _ => continue,
                };
                let done = line == until;
                out.push(line);
                if done {
                    return out;
                }
            }
            _ => panic!("never: {until}: {out:?}"),
        }
    }
}

#[tokio::test]
async fn what_was_said_at_the_mac_is_caught_up_once_before_the_next_instruction() {
    let mut rig = Rig::new(Duration::from_millis(300));
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    // The daemon's own turn, mirrored as it ran.
    rig.append_transcript(&[
        json!({"type": "user", "sessionId": UUID, "message": {"content": "go"}}),
        said("assistant", "done"),
    ]);
    p.write(result("done")).await;
    p.let_go().await;
    p.exit(None);
    rig.until("it is released", |e| {
        e.session(SID).unwrap().launch.unwrap().held.as_deref() == Some("released")
    })
    .await;
    // Then at the Mac, with no hooks: a turn with a tool call, an interruption, and what
    // Claude Code adds to a prompt.
    rig.append_transcript(&[
        json!({"type": "user", "message": {"content": "fix the tests"}}),
        json!({"type": "assistant", "message": {"content": [
            {"type": "text", "text": "Looking."}, {"type": "tool_use", "id": "t1", "name": "Bash"}]}}),
        json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]}}),
        said("assistant", "Fixed them."),
        json!({"type": "user", "isMeta": true, "message": {"content": "Caveat: …"}}),
        json!({"type": "user", "message": {"content": "<command-name>/clear</command-name>"}}),
        json!({"type": "user", "message": {"content": [{"type": "text", "text": "and the docs?"}]}}),
        said("assistant", "They are fine."),
        said("user", "[Request interrupted by user]"),
    ]);
    let mut events = lock(&rig.engine).subscribe();
    assert!(rig.send("again").ok);
    let mut p = rig.proc().await;
    assert_eq!(user_text(&p.read().await.unwrap()), Some("again"));
    assert_eq!(
        timeline(&mut events, "again").await,
        [
            "pc: fix the tests",
            "text: Looking.",
            "final: Fixed them.",
            "pc: and the docs?",
            "final: They are fine.",
            "device: again",
        ]
    );
    // Read once: the next start has nothing to catch up.
    p.write(result("ok")).await;
    p.let_go().await;
    p.exit(None);
    rig.until("it is released again", |e| {
        e.session(SID).unwrap().launch.unwrap().held.as_deref() == Some("released")
    })
    .await;
    assert!(rig.send("once more").ok);
    let mut p = rig.proc().await;
    assert_eq!(user_text(&p.read().await.unwrap()), Some("once more"));
    let shown = timeline(&mut events, "once more").await;
    assert!(shown.iter().all(|l| !l.starts_with("pc: ")), "{shown:?}");
    rig.driver.abort();
}

#[test]
fn a_process_is_known_to_run_under_the_one_that_asked_for_a_hand_off() {
    let me = std::process::id();
    let start = crate::launch::proc_start(me).unwrap();
    // A child of this process, as a wrapper's Claude Code would be.
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("5")
        .spawn()
        .unwrap();
    assert!(descends_from(child.id(), me, &start));
    assert!(descends_from(me, me, &start));
    // Another start time: another process with that pid.
    assert!(!descends_from(child.id(), me, "1.000000"));
    // A process this one doesn't run.
    let parent = crate::launch::proc_parent(me).unwrap();
    let parent_start = crate::launch::proc_start(parent).unwrap();
    assert!(!descends_from(parent, me, &start));
    assert!(descends_from(me, parent, &parent_start));
    child.kill().unwrap();
    child.wait().unwrap();
}

/// A session record of this test's own process, standing for one at the Mac that has the
/// conversation.
fn at_mac(rig: &Rig, entrypoint: &str, status: &str) -> PathBuf {
    let dir = rig._dir.path().canonicalize().unwrap();
    let dir = dir.join("claude/sessions");
    std::fs::create_dir_all(&dir).unwrap();
    let me = std::process::id();
    // What such a process has under way is remembered by its pid, start and conversation, which
    // the tests that run beside this one share, but for the start.
    let started = std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(&dir).unwrap());
    let path = dir.join(format!("{me}.json"));
    let body = json!({"pid": me, "sessionId": UUID, "kind": "interactive",
        "entrypoint": entrypoint, "status": status, "startedAt": started});
    std::fs::write(&path, body.to_string()).unwrap();
    path
}

/// A transcript's record of something said, after `parent`.
fn record(by: &str, id: &str, parent: &str, kind: &str, text: &str) -> Value {
    json!({"type": kind, "uuid": id, "parentUuid": parent, "isSidechain": false,
        "entrypoint": by, "sessionId": UUID, "message": {"role": kind, "stop_reason": "end_turn",
            "content": [{"type": "text", "text": text}]}})
}

/// A process whose first turn has ended, with its transcript.
async fn after_a_turn(rig: &mut Rig) -> Fake {
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    rig.write_transcript();
    p.write(init(&rig.repo)).await;
    rig.append_transcript(&[
        record("sdk-cli", "u1", "", "user", "go"),
        record("sdk-cli", "a1", "u1", "assistant", "went"),
    ]);
    p.write(result("went")).await;
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    p
}

#[tokio::test]
async fn an_idle_desktop_app_keeps_nothing_from_the_phone() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let mut p = after_a_turn(&mut rig).await;
    // The app shows the conversation: its process is there, idle.
    let file = at_mac(&rig, "claude-desktop", "idle");
    assert!(rig.send("two").ok);
    assert_eq!(user_text(&p.read().await.unwrap()), Some("two"));
    rig.append_transcript(&[
        record("sdk-cli", "u2", "a1", "user", "two"),
        record("sdk-cli", "a2", "u2", "assistant", "did two"),
    ]);
    p.write(result("did two")).await;
    rig.until("the second turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    assert_eq!(rig.held().as_deref(), Some("daemon"));
    // The app answers: seen right before the write, not at the watcher's next look.
    at_mac(&rig, "claude-desktop", "busy");
    let mut events = lock(&rig.engine).subscribe();
    assert!(rig.send("three").ok);
    assert!(p.read().await.is_none());
    p.exit(None);
    rig.until("the Mac has it", |e| {
        let launch = e.session(SID).unwrap().launch.unwrap();
        launch.held.as_deref() == Some("mac")
            && launch
                .mac
                .is_some_and(|m| m.place == "claude_app" && m.state == "busy")
    })
    .await;
    let mut told = false;
    while let Ok(ev) = events.try_recv() {
        if let EventBody::PromptState { reason, .. } = &ev.body {
            told |= reason.as_deref() == Some(Text::queued_for_claude_app().english());
        }
    }
    assert!(told);
    // Done there: what waited goes, in a process that knows what was said.
    rig.append_transcript(&[
        record("claude-desktop", "u3", "a2", "user", "from the app"),
        record("claude-desktop", "a3", "u3", "assistant", "to the app"),
    ]);
    at_mac(&rig, "claude-desktop", "idle");
    let dir = file.parent().unwrap().to_owned();
    let watcher = tokio::spawn(watch_mac(rig.engine.clone(), dir));
    let mut p = rig.proc().await;
    assert!(p.spec.resume);
    assert_eq!(user_text(&p.read().await.unwrap()), Some("three"));
    let mut from_mac = Vec::new();
    while let Ok(ev) = events.try_recv() {
        if let EventBody::MessageUser { text, origin, .. } = ev.body {
            from_mac.extend((origin == denrei_proto::Origin::Pc).then_some(text));
        }
    }
    assert_eq!(from_mac, ["from the app"]);
    watcher.abort();
    rig.driver.abort();
}

#[tokio::test]
async fn a_process_that_missed_what_was_said_at_the_mac_takes_no_instruction() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let mut p = after_a_turn(&mut rig).await;
    // A turn in the app, begun and ended between two looks of the watcher.
    rig.append_transcript(&[
        record("claude-desktop", "u2", "a1", "user", "from the app"),
        record("claude-desktop", "a2", "u2", "assistant", "to the app"),
    ]);
    let mut events = lock(&rig.engine).subscribe();
    assert!(rig.send("next").ok);
    assert!(p.read().await.is_none());
    p.exit(None);
    let mut p = rig.proc().await;
    assert!(p.spec.resume);
    assert_eq!(user_text(&p.read().await.unwrap()), Some("next"));
    let (mut users, mut twice) = (Vec::new(), 0);
    while let Ok(ev) = events.try_recv() {
        match ev.body {
            EventBody::MessageUser { text, .. } => users.push(text),
            EventBody::Notice { code, .. } if code == "session.answered_twice" => twice += 1,
            _ => {}
        }
    }
    // What was said there comes first. Nothing split: one followed the other.
    assert_eq!(
        (users, twice),
        (vec!["from the app".into(), "next".into()], 0)
    );
    rig.driver.abort();
}

#[tokio::test]
async fn answers_given_on_both_sides_at_once_are_told() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let mut p = after_a_turn(&mut rig).await;
    let mut events = lock(&rig.engine).subscribe();
    assert!(rig.send("from the phone").ok);
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    rig.append_transcript(&[
        record("sdk-cli", "u2", "a1", "user", "from the phone"),
        record("claude-desktop", "u3", "a1", "user", "from the app"),
        record("claude-desktop", "a3", "u3", "assistant", "to the app"),
        record("sdk-cli", "a2", "u2", "assistant", "to the phone"),
    ]);
    p.write(result("to the phone")).await;
    let mut heard = Vec::new();
    while !heard.iter().any(|h| h == "session.answered_twice") {
        let ev = tokio::time::timeout(WAIT, events.recv()).await.unwrap();
        match ev.unwrap().body {
            EventBody::MessageUser { text, .. } => heard.push(text),
            EventBody::MessageAssistant { markdown, .. } => heard.push(markdown),
            EventBody::Notice { code, .. } => heard.push(code),
            _ => {}
        }
    }
    // Each side's words are its own.
    assert_eq!(
        heard,
        [
            "from the phone",
            "to the phone",
            "from the app",
            "to the app",
            "session.answered_twice"
        ]
    );
    // The process knows only its side: the next instruction goes to a new one. What the app
    // says until it is gone splits nothing anew.
    assert!(rig.send("next").ok);
    assert!(p.read().await.is_none());
    rig.append_transcript(&[record(
        "claude-desktop",
        "a4",
        "a3",
        "assistant",
        "and more",
    )]);
    p.exit(None);
    let mut p = rig.proc().await;
    assert_eq!(user_text(&p.read().await.unwrap()), Some("next"));
    while let Ok(ev) = events.try_recv() {
        assert!(!matches!(ev.body, EventBody::Notice { .. }), "{ev:?}");
    }
    rig.driver.abort();
}

#[tokio::test]
async fn a_terminal_opened_during_a_turn_and_used_after_it_is_told_to_have_split_it() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let mut p = after_a_turn(&mut rig).await;
    assert!(rig.send("from the phone").ok);
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    rig.append_transcript(&[record("sdk-cli", "u2", "a1", "user", "from the phone")]);
    // A terminal opens it as it was before this turn.
    let file = at_mac(&rig, "cli", "idle");
    let watcher = tokio::spawn(watch_mac(
        rig.engine.clone(),
        file.parent().unwrap().to_owned(),
    ));
    let tails = tokio::spawn(crate::control::follow_transcripts(rig.engine.clone()));
    rig.until("it is seen", |e| !e.mac_unseen(SID)).await;
    rig.append_transcript(&[record("sdk-cli", "a2", "u2", "assistant", "to the phone")]);
    p.write(result("to the phone")).await;
    assert!(p.read().await.is_none());
    p.exit(None);
    rig.until("it is the Mac's", |e| {
        e.session(SID).unwrap().launch.unwrap().held.as_deref() == Some("mac")
    })
    .await;
    // Nothing was said there yet: nothing is told.
    let mut events = lock(&rig.engine).subscribe();
    tokio::time::sleep(Duration::from_millis(1800)).await;
    assert!(events.try_recv().is_err());
    // It goes on without what the phone was told.
    rig.append_transcript(&[
        record("cli", "u3", "a1", "user", "typed there"),
        record("cli", "a3", "u3", "assistant", "said there"),
    ]);
    let mut heard = Vec::new();
    while !heard.iter().any(|h| h == "session.answered_twice") {
        let ev = tokio::time::timeout(WAIT, events.recv()).await.unwrap();
        match ev.unwrap().body {
            EventBody::MessageUser { text, .. } => heard.push(text),
            EventBody::MessageAssistant { markdown, .. } => heard.push(markdown),
            EventBody::Notice { code, .. } => heard.push(code),
            _ => {}
        }
    }
    assert_eq!(
        heard,
        ["typed there", "said there", "session.answered_twice"]
    );
    // Told once.
    rig.append_transcript(&[record("cli", "u4", "a3", "user", "and on")]);
    let ev = tokio::time::timeout(WAIT, events.recv()).await.unwrap();
    assert!(matches!(ev.unwrap().body, EventBody::MessageUser { .. }));
    tokio::time::sleep(Duration::from_millis(1800)).await;
    while let Ok(ev) = events.try_recv() {
        assert!(!matches!(ev.body, EventBody::Notice { .. }), "{ev:?}");
    }
    watcher.abort();
    tails.abort();
    rig.driver.abort();
}

#[tokio::test]
async fn a_terminal_that_knows_of_the_phones_turn_splits_nothing() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let mut p = after_a_turn(&mut rig).await;
    let file = at_mac(&rig, "cli", "idle");
    let watcher = tokio::spawn(watch_mac(
        rig.engine.clone(),
        file.parent().unwrap().to_owned(),
    ));
    let tails = tokio::spawn(crate::control::follow_transcripts(rig.engine.clone()));
    assert!(p.read().await.is_none());
    p.exit(None);
    rig.until("it is the Mac's", |e| {
        e.session(SID).unwrap().launch.unwrap().held.as_deref() == Some("mac")
    })
    .await;
    let mut events = lock(&rig.engine).subscribe();
    rig.append_transcript(&[record("cli", "u2", "a1", "user", "typed there")]);
    let ev = tokio::time::timeout(WAIT, events.recv()).await.unwrap();
    assert!(matches!(ev.unwrap().body, EventBody::MessageUser { .. }));
    rig.append_transcript(&[record("cli", "a2", "u2", "assistant", "said there")]);
    tokio::time::sleep(Duration::from_millis(3500)).await;
    while let Ok(ev) = events.try_recv() {
        assert!(!matches!(ev.body, EventBody::Notice { .. }), "{ev:?}");
    }
    watcher.abort();
    tails.abort();
    rig.driver.abort();
}

#[tokio::test]
async fn another_programs_turn_is_told_from_the_processs_own() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let mut p = after_a_turn(&mut rig).await;
    // Claude Code names its records as it says them, and takes the name of an instruction.
    assert!(rig.send("two").ok);
    let given = p.read().await.unwrap();
    let id = given["uuid"].as_str().unwrap();
    p.write(init(&rig.repo)).await;
    let said = json!({"type": "assistant", "uuid": "a2", "parent_tool_use_id": null,
        "message": {"content": [{"type": "text", "text": "did two"}]}});
    p.write(said).await;
    rig.append_transcript(&[
        record("sdk-cli", id, "a1", "user", "two"),
        record("sdk-cli", "a2", id, "assistant", "did two"),
    ]);
    p.write(result("did two")).await;
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    // Its own are its own: the next instruction goes to the same process.
    assert!(rig.send("three").ok);
    let given = p.read().await.unwrap();
    assert_eq!(user_text(&given), Some("three"));
    let id = given["uuid"].as_str().unwrap();
    rig.append_transcript(&[record("sdk-cli", id, "a2", "user", "three")]);
    p.write(result("did three")).await;
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    // A script's `claude -p --resume`, started as the daemon starts its own.
    rig.append_transcript(&[
        record("sdk-cli", "x1", id, "user", "from a script"),
        record("sdk-cli", "x2", "x1", "assistant", "to the script"),
    ]);
    assert!(rig.send("four").ok);
    assert!(p.read().await.is_none());
    p.exit(None);
    let mut p = rig.proc().await;
    assert_eq!(user_text(&p.read().await.unwrap()), Some("four"));
    rig.driver.abort();
}

mod tasks;

#[test]
fn the_terminals_mode_is_the_last_one_its_settings_name() {
    let of = |files: &[(&str, &str)]| {
        let sources: Vec<Value> = files
            .iter()
            .map(|(s, m)| json!({"source": s, "settings": {"permissions": {"defaultMode": m}}}))
            .collect();
        terminal_mode(&json!({ "sources": sources }))
    };
    // Claude Code's own default at a terminal.
    assert_eq!(of(&[]), "auto");
    assert_eq!(
        terminal_mode(&json!({"sources": [{"source": "userSettings", "settings": {}}]})),
        "auto"
    );
    assert_eq!(of(&[("userSettings", "default")]), "manual");
    assert_eq!(of(&[("userSettings", "manual")]), "manual");
    assert_eq!(
        of(&[("userSettings", "plan"), ("projectSettings", "acceptEdits")]),
        "acceptEdits"
    );
    // A project can't have its sessions ask less.
    assert_eq!(
        of(&[("userSettings", "plan"), ("projectSettings", "auto")]),
        "plan"
    );
    assert_eq!(of(&[("localSettings", "bypassPermissions")]), "manual");
    // Not one a device can choose, or not known.
    assert_eq!(of(&[("userSettings", "bypassPermissions")]), "manual");
    assert_eq!(of(&[("policySettings", "newer")]), "manual");
    assert_eq!(terminal_mode(&json!({})), "manual");
}

#[tokio::test]
async fn with_no_mode_chosen_it_starts_in_the_terminals() {
    for refused in [false, true] {
        let mut rig = Rig::new(Duration::from_secs(600));
        rig.launch("go");
        let mut p = rig.proc_raw().await;
        let m = p.read().await.unwrap();
        p.write(initialized(&m, "2.1.354", "default")).await;
        let m = p.read().await.unwrap();
        assert_eq!(m["request"]["subtype"], "get_settings");
        p.write(set_up(&m, json!({}))).await;
        // Before the first instruction.
        let m = p.read().await.unwrap();
        assert_eq!(
            m["request"],
            json!({"subtype": "set_permission_mode", "mode": "auto"})
        );
        let (kind, runs_in) = match refused {
            true => ("error", "manual"),
            false => ("success", "auto"),
        };
        p.write(
            json!({"type": "control_response", "response": {"subtype": kind,
            "request_id": m["request_id"], "error": "auto mode disabled by settings"}}),
        )
        .await;
        assert_eq!(user_text(&p.read().await.unwrap()), Some("go"));
        let launch = lock(&rig.engine).session(SID).unwrap().launch.unwrap();
        assert_eq!(launch.settings.mode.as_deref(), Some(runs_in));
        // What it runs is known before it replies.
        assert_eq!(launch.model.as_deref(), Some("claude-opus-5-6"));
        // Another one, then none again: the terminal's.
        for (mode, asked, shown) in [
            (Some("plan"), "plan", "plan"),
            (
                None,
                if refused { "default" } else { "auto" },
                if refused { "manual" } else { "auto" },
            ),
        ] {
            let r = rig.command(CommandOp::LaunchSettings {
                s: SID.into(),
                model: None,
                effort: None,
                mode: mode.map(str::to_owned),
                keep: vec![],
            });
            assert!(r.ok, "{r:?}");
            let m = p.read().await.unwrap();
            assert_eq!(m["request"]["mode"], asked);
            p.write(
                json!({"type": "control_response", "response": {"subtype": "success",
                "request_id": m["request_id"], "response": {}}}),
            )
            .await;
            rig.until("the mode is shown", |e| {
                let s = e.session(SID).unwrap().launch.unwrap().settings;
                s.mode.as_deref() == Some(shown)
            })
            .await;
        }
        rig.driver.abort();
    }
}

/// Claude Code's answer to control request `m`: taken, or refused.
fn taken(m: &Value, ok: bool) -> Value {
    json!({"type": "control_response", "response": {
        "subtype": if ok { "success" } else { "error" },
        "request_id": m["request_id"], "response": {}, "error": "no"}})
}

impl Rig {
    fn set(&self, model: Option<&str>, mode: Option<&str>) {
        let r = self.command(CommandOp::LaunchSettings {
            s: SID.into(),
            model: model.map(str::to_owned),
            effort: None,
            mode: mode.map(str::to_owned),
            keep: vec![],
        });
        assert!(r.ok, "{r:?}");
    }

    fn launch_ref(&self) -> denrei_proto::LaunchRef {
        lock(&self.engine).session(SID).unwrap().launch.unwrap()
    }
}

#[tokio::test]
async fn a_mode_chosen_while_it_starts_is_taken_before_the_first_instruction() {
    for ok in [true, false] {
        let mut rig = Rig::new(Duration::from_secs(600));
        rig.launch("go");
        let mut p = rig.proc_raw().await;
        let first = p.read().await.unwrap();
        rig.set(None, Some("plan"));
        let plan = p.read().await.unwrap();
        assert_eq!(plan["request"]["mode"], "plan");
        p.write(initialized(&first, "2.1.354", "default")).await;
        let m = p.read().await.unwrap();
        p.write(set_up(&m, json!({}))).await;
        // Not before Claude Code took it.
        assert!(
            tokio::time::timeout(Duration::from_millis(200), p.input.next_line())
                .await
                .is_err()
        );
        p.write(taken(&plan, ok)).await;
        assert_eq!(user_text(&p.read().await.unwrap()), Some("go"));
        let runs_in = if ok { "plan" } else { "manual" };
        assert_eq!(rig.launch_ref().settings.mode.as_deref(), Some(runs_in));
        rig.driver.abort();
    }
}

#[tokio::test]
async fn a_mode_left_out_again_while_it_starts_is_the_terminals() {
    let mut rig = Rig::new(Duration::from_secs(600));
    rig.launch("go");
    let mut p = rig.proc_raw().await;
    let first = p.read().await.unwrap();
    rig.set(None, Some("plan"));
    let plan = p.read().await.unwrap();
    p.write(initialized(&first, "2.1.354", "default")).await;
    let m = p.read().await.unwrap();
    assert_eq!(m["request"]["subtype"], "get_settings");
    rig.set(None, None);
    // The driver hears of it before the answer.
    tokio::time::sleep(Duration::from_millis(50)).await;
    p.write(taken(&plan, true)).await;
    // A terminal starts in `default`: no longer in `plan`, it is set back.
    p.write(set_up(&m, json!({"defaultMode": "default"}))).await;
    let m = p.read().await.unwrap();
    assert_eq!(m["request"]["mode"], "default");
    p.write(taken(&m, true)).await;
    assert_eq!(user_text(&p.read().await.unwrap()), Some("go"));
    assert_eq!(rig.launch_ref().settings.mode.as_deref(), Some("manual"));
    // Nothing of it waits for an answer: a mode it changes itself shows.
    p.write(
        json!({"type": "system", "subtype": "status", "permissionMode": "acceptEdits",
        "session_id": UUID}),
    )
    .await;
    rig.until("the mode shows", |e| {
        let s = e.session(SID).unwrap().launch.unwrap().settings;
        s.mode.as_deref() == Some("acceptEdits")
    })
    .await;
    rig.driver.abort();
}

#[tokio::test]
async fn a_model_set_while_it_starts_isnt_named_the_one_before() {
    for taken_first in [false, true] {
        let mut rig = Rig::new(Duration::from_secs(600));
        rig.launch("go");
        let mut p = rig.proc_raw().await;
        let m = p.read().await.unwrap();
        p.write(initialized(&m, "2.1.354", "default")).await;
        let asked = p.read().await.unwrap();
        rig.set(Some("claude-sonnet-5-6"), None);
        let set = p.read().await.unwrap();
        assert_eq!(set["request"]["model"], "claude-sonnet-5-6");
        if taken_first {
            p.write(taken(&set, true)).await;
        }
        p.write(set_up(&asked, json!({"defaultMode": "default"})))
            .await;
        if !taken_first {
            p.write(taken(&set, true)).await;
        }
        // (it is asked again once it took the other)
        while user_text(&p.read().await.unwrap()) != Some("go") {}
        let l = rig.launch_ref();
        assert_eq!(l.settings.model.as_deref(), Some("claude-sonnet-5-6"));
        assert_eq!(l.model, None);
        rig.driver.abort();
    }
}

#[tokio::test]
async fn a_mode_the_driver_hasnt_heard_of_yet_holds_the_first_instruction() {
    let mut rig = Rig::new(Duration::from_secs(600));
    rig.launch("go");
    let mut p = rig.proc_raw().await;
    let m = p.read().await.unwrap();
    p.write(initialized(&m, "2.1.354", "default")).await;
    let m = p.read().await.unwrap();
    p.write(set_up(&m, json!({}))).await;
    let auto = p.read().await.unwrap();
    assert_eq!(auto["request"]["mode"], "auto");
    // As if the change were still on its way as the answer comes.
    lock(&rig.engine).mode_on_its_way(SID);
    p.write(taken(&auto, true)).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(200), p.input.next_line())
            .await
            .is_err()
    );
    // It comes.
    rig.set(None, Some("plan"));
    let plan = p.read().await.unwrap();
    assert_eq!(plan["request"]["mode"], "plan");
    p.write(taken(&plan, true)).await;
    assert_eq!(user_text(&p.read().await.unwrap()), Some("go"));
    assert_eq!(rig.launch_ref().settings.mode.as_deref(), Some("plan"));
    rig.driver.abort();
}

#[tokio::test]
async fn default_chosen_while_it_starts_in_another_mode_takes_it_out_of_that() {
    for ok in [true, false] {
        let mut rig = Rig::new(Duration::from_secs(600));
        rig.launch_in("go", Some("acceptEdits"));
        let mut p = rig.proc_raw().await;
        assert_eq!(p.spec.settings.mode.as_deref(), Some("acceptEdits"));
        let m = p.read().await.unwrap();
        rig.set(None, None);
        // The driver hears of it before the answer.
        tokio::time::sleep(Duration::from_millis(50)).await;
        p.write(initialized(&m, "2.1.354", "acceptEdits")).await;
        let m = p.read().await.unwrap();
        p.write(set_up(&m, json!({"defaultMode": "default"}))).await;
        let m = p.read().await.unwrap();
        assert_eq!(m["request"]["mode"], "default");
        p.write(taken(&m, ok)).await;
        let next = p.read().await;
        if ok {
            assert_eq!(user_text(&next.unwrap()), Some("go"));
            assert_eq!(rig.launch_ref().settings.mode.as_deref(), Some("manual"));
        } else {
            // It is still in the other: nothing is given to it.
            assert!(next.is_none());
        }
        rig.driver.abort();
    }
}

#[tokio::test]
async fn how_a_turn_ends_says_why_the_user_is_needed() {
    use denrei_proto::notify::Reason;
    let mut rig = Rig::new(Duration::from_secs(600));
    let mut told = crate::notify::tests::listen(&rig.engine);
    rig.launch("go");
    let mut p = rig.proc().await;
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    p.write(result("done")).await;
    assert_eq!(crate::notify::tests::next(&mut told).await, Reason::Done);

    // The agent asked something: the next instruction answers it.
    assert!(rig.send("plan it").ok);
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    let input = json!({"questions": [{"question": "Which one?", "header": "Pick",
        "options": [{"label": "A"}, {"label": "B"}], "multiSelect": false}]});
    p.write(
        json!({"type": "control_request", "request_id": "q1", "request": {
        "subtype": "can_use_tool", "tool_name": "AskUserQuestion", "input": input,
        "tool_use_id": "toolu_q"}}),
    )
    .await;
    p.read().await.unwrap();
    p.write(result("Pick one.")).await;
    assert_eq!(
        crate::notify::tests::next(&mut told).await,
        Reason::Question
    );

    // A limit, or the network.
    assert!(rig.send("A").ok);
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    let mut failed = result("You've hit your limit");
    failed["is_error"] = json!(true);
    p.write(failed).await;
    assert_eq!(crate::notify::tests::next(&mut told).await, Reason::Failed);

    // The process goes, mid-turn.
    assert!(rig.send("go on").ok);
    p.read().await.unwrap();
    p.write(init(&rig.repo)).await;
    p.exit(Some(Text::plain("killed")));
    assert_eq!(crate::notify::tests::next(&mut told).await, Reason::Failed);
    assert!(told.try_recv().is_err());
    rig.driver.abort();
}

#[tokio::test]
async fn a_process_that_doesnt_start_leaves_its_instruction_undelivered() {
    use denrei_proto::notify::Reason;
    let rig = Rig::new(Duration::from_secs(600));
    let mut told = crate::notify::tests::listen(&rig.engine);
    *rig.spawner.fail.lock().unwrap() = Some(Text::command_not_found("claude"));
    rig.launch("go");
    assert_eq!(
        crate::notify::tests::next(&mut told).await,
        Reason::Undelivered
    );
    assert!(told.try_recv().is_err());
    rig.driver.abort();
}
