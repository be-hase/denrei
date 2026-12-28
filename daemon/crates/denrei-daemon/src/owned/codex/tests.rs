//! The Codex driver against a fake app-server: a connection made of channels the test reads
//! and writes as Codex's app-server would.

use super::*;
use crate::config::Config;
use crate::engine::Engine;
use crate::store::Store;
use denrei_proto::{
    Command, CommandOp, CommandResult, Decision, EventBody, LaunchState, PromptState, TurnState,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[path = "tests/copy.rs"]
mod copies;
#[path = "tests/side.rs"]
mod side_chats;

const THREAD: &str = "019b2c4d-0000-7000-8000-00000000c0de";
const SID: &str = "codex:019b2c4d-0000-7000-8000-00000000c0de";
const WAIT: Duration = Duration::from_secs(5);

/// One connection to the fake app-server.
struct Server {
    rx: mpsc::UnboundedReceiver<String>,
    tx: mpsc::UnboundedSender<String>,
    /// What came before what a test waited for.
    skipped: Vec<Value>,
}

impl Server {
    async fn read(&mut self) -> Value {
        let text = tokio::time::timeout(WAIT, self.rx.recv())
            .await
            .expect("nothing sent to Codex")
            .expect("the connection closed");
        serde_json::from_str(&text).unwrap()
    }

    /// The next request `method` (its id and parameters), past whatever else is sent.
    async fn call(&mut self, method: &str) -> (Value, Value) {
        loop {
            let m = self.read().await;
            if m.get("id").is_some() && m["method"] == method {
                return (m["id"].clone(), m["params"].clone());
            }
            self.skipped.push(m);
        }
    }

    /// The driver's answer to request `id` of the server's.
    async fn answer(&mut self, id: i64) -> Value {
        loop {
            let m = self.read().await;
            if m.get("method").is_none() && m["id"] == id {
                return m["result"].clone();
            }
            self.skipped.push(m);
        }
    }

    /// Whether the driver has asked for `method` by now.
    fn asked(&mut self, method: &str) -> bool {
        while let Ok(text) = self.rx.try_recv() {
            self.skipped.push(serde_json::from_str(&text).unwrap());
        }
        self.skipped.iter().any(|m| m["method"] == method)
    }

    fn send(&self, v: Value) {
        let _ = self.tx.send(v.to_string());
    }

    fn reply(&self, id: &Value, result: Value) {
        self.send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    fn fail(&self, id: &Value, message: &str) {
        self.send(
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32600, "message": message}}),
        );
    }

    fn note(&self, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    fn ask(&self, id: i64, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
    }

    /// `initialize`, answered as Codex `version`.
    async fn hello(&mut self, version: &str) {
        let (id, p) = self.call("initialize").await;
        assert_eq!(p["capabilities"]["experimentalApi"], true);
        self.reply(
            &id,
            json!({"userAgent": format!("codex_cli_rs/{version} (Mac OS 26.1.0; arm64)")}),
        );
    }

    /// A new thread started: `thread/start`, answered with settings that ask for approval
    /// in a workspace sandbox. Its parameters.
    async fn started(&mut self, cwd: &str, rollout: &str) -> Value {
        let (id, p) = self.call("thread/start").await;
        self.reply(&id, thread_answer(cwd, rollout, "idle"));
        p
    }

    /// The read of the thread right before an instruction is sent: answered with the
    /// thread's `status`.
    async fn check(&mut self, status: &str) {
        let (id, p) = self.call("thread/read").await;
        assert_eq!(p["threadId"], THREAD);
        self.reply(
            &id,
            json!({"thread": {"id": THREAD, "status": {"type": status}}}),
        );
    }

    /// The read right before an instruction, answered with `thread` (idle).
    async fn check_thread(&mut self, mut thread: Value) {
        let (id, _) = self.call("thread/read").await;
        thread["id"] = json!(THREAD);
        thread["status"] = json!({"type": "idle"});
        self.reply(&id, json!({"thread": thread}));
    }

    /// The read of turn `turn`'s messages the driver makes to find the one that opened it:
    /// answered with its messages, by `clients` in order. It may have come already, among
    /// what was skipped.
    async fn opening(&mut self, turn: &str, clients: &[Value]) {
        let skipped = self
            .skipped
            .iter()
            .position(|m| m.get("id").is_some() && m["method"] == "thread/turns/list");
        let (id, p) = match skipped {
            Some(i) => {
                let m = self.skipped.remove(i);
                (m["id"].clone(), m["params"].clone())
            }
            None => self.call("thread/turns/list").await,
        };
        assert_eq!(p["threadId"], THREAD);
        let items: Vec<Value> = clients
            .iter()
            .enumerate()
            .map(|(i, c)| {
                json!({"type": "userMessage", "id": format!("m{i}"), "clientId": c,
                    "content": [{"type": "text", "text": "a message"}]})
            })
            .collect();
        self.reply(
            &id,
            json!({"data": [{"id": turn, "status": "inProgress", "items": items}], "nextCursor": null}),
        );
    }

    /// The driver's error answer to request `id` of the server's.
    async fn error(&mut self, id: i64) -> Value {
        loop {
            let m = self.read().await;
            if m.get("method").is_none() && m["id"] == id {
                assert!(m.get("result").is_none(), "{m}");
                return m["error"].clone();
            }
            self.skipped.push(m);
        }
    }

    /// Whether the driver sent anything for request `id` of the server's, of what it sent
    /// until now (and in the next moments).
    async fn answered(&mut self, id: i64) -> bool {
        while let Ok(Some(text)) =
            tokio::time::timeout(Duration::from_millis(200), self.rx.recv()).await
        {
            self.skipped.push(serde_json::from_str(&text).unwrap());
        }
        self.skipped
            .iter()
            .any(|m| m.get("method").is_none() && m["id"] == id)
    }

    /// A turn the driver starts: the check, then `turn/start`, answered. Its parameters.
    async fn turn(&mut self, turn: &str) -> Value {
        self.check("idle").await;
        let (id, p) = self.call("turn/start").await;
        self.reply(
            &id,
            json!({"turn": {"id": turn, "status": "inProgress", "items": []}}),
        );
        self.note(
            "turn/started",
            json!({"threadId": THREAD, "turn": {"id": turn, "status": "inProgress"}}),
        );
        p
    }

    fn reply_text(&self, turn: &str, text: &str) {
        self.note(
            "item/completed",
            json!({"threadId": THREAD, "turnId": turn, "item": {"type": "agentMessage", "id": "m1", "text": text}}),
        );
    }

    fn completed(&self, turn: &str) {
        self.note(
            "turn/completed",
            json!({"threadId": THREAD, "turn": {"id": turn, "status": "completed"}}),
        );
    }
}

/// The thread as a read right before `/compact` finds it: as the daemon set it.
fn verified(cwd: &str) -> Value {
    json!({"model": "gpt-test", "reasoningEffort": "medium", "cwd": cwd,
        "environments": [{"environmentId": "local", "cwd": cwd, "runtimeWorkspaceRoots": [cwd]}]})
}

fn thread_answer(cwd: &str, rollout: &str, status: &str) -> Value {
    json!({
        "thread": {"id": THREAD, "path": rollout, "status": {"type": status},
            "environments": [{"environmentId": "local", "cwd": cwd, "runtimeWorkspaceRoots": [cwd]}]},
        "model": "gpt-test", "cwd": cwd, "reasoningEffort": "medium",
        "approvalPolicy": "on-request",
        "sandbox": {"type": "workspaceWrite", "writableRoots": [], "networkAccess": false},
    })
}

/// What runs on the fake app-server, whichever connection asks: as Codex 0.179.0 and 0.180.0
/// were seen to behave (docs/open-questions.md). An interrupt ends a turn, and neither the
/// commands it started nor its subagents; `terminate` ends a command.
#[derive(Default)]
struct Work {
    /// The commands the thread has running: item, turn and command line.
    terminals: Vec<(String, String, String)>,
    /// Its subagents: thread, parent, the turn it runs, and its commands.
    kids: Vec<Kid>,
    /// The thread's turn, once the fake answers for it (`Work::answers`): its id, and the
    /// client that sent its first message (`None`: it has none).
    turn: Option<(String, Option<Value>)>,
    /// The turns before it, newest first.
    past: Vec<(String, Option<Value>)>,
    /// Which turn of the thread gave which subagent more to do, or started it.
    given: Vec<(String, String)>,
    /// What each subagent did and said, as `thread/items/list` has it, oldest first.
    items: HashMap<String, Vec<Value>>,
    /// Whether reads of the thread and interrupts of its turn are answered here; else they
    /// are the test's to answer.
    answers: bool,
    /// The permission profile the user's configuration starts conversations with.
    profile: Option<String>,
    /// Nothing asked here is answered.
    mute: bool,
    /// Interrupts are answered, and end nothing.
    stuck: bool,
    /// The latest turn of each subagent that was interrupted.
    over: HashMap<String, String>,
    /// The turn a subagent goes on with, and a command in it, once its turn is interrupted.
    next: Option<String>,
    /// What was asked to end: the turn, item or subagent, in order.
    ended: Vec<String>,
    /// Where each connection hears of what happens, while the test keeps it.
    heard: Vec<mpsc::WeakUnboundedSender<String>>,
}

#[derive(Clone)]
struct Kid {
    id: String,
    parent: String,
    turn: Option<String>,
    /// The turn of the thread whose work that turn came of.
    root: String,
    commands: usize,
}

impl Work {
    fn tell(&self, method: &str, params: Value) {
        for tx in self.heard.iter().filter_map(|tx| tx.upgrade()) {
            let _ =
                tx.send(json!({"jsonrpc": "2.0", "method": method, "params": params}).to_string());
        }
    }

    /// The answer to request `m`, if it is one the fake answers by itself: the notifications
    /// that go with it are sent. `Err(())`: it goes unanswered.
    fn answer(&mut self, m: &Value) -> Option<Result<Result<Value, &'static str>, ()>> {
        let method = m.get("method")?.as_str()?;
        m.get("id")?;
        let p = &m["params"];
        if method == "config/read" && p.get("includeLayers").is_none() {
            // The driver's, before it opens the thread again; a side chat's is the test's.
            let config = json!({"default_permissions": self.profile, "model": "gpt-test"});
            return Some(Ok(Ok(json!({"config": config}))));
        }
        let thread = p["threadId"].as_str().unwrap_or("").to_owned();
        let ours = thread == THREAD;
        if [side_chats::FORK, side_chats::KID, copies::ORIGINAL].contains(&thread.as_str()) {
            // A side chat's, or the original of a copy: the test's to answer.
            return None;
        }
        let mine = method.starts_with("thread/backgroundTerminals/")
            || matches!(method, "thread/list" | "thread/items/list")
            || (!ours && matches!(method, "thread/turns/list" | "turn/interrupt"))
            || (ours
                && self.answers
                && matches!(
                    method,
                    "thread/read" | "thread/turns/list" | "turn/interrupt"
                ));
        if !mine {
            return None;
        }
        if self.mute {
            return Some(Err(()));
        }
        let turns = |turn: Option<(String, Option<Value>)>| {
            let list: Vec<Value> = turn
                .into_iter()
                .map(|(id, client)| {
                    let items: Vec<Value> = client
                        .into_iter()
                        .map(|c| json!({"type": "userMessage", "id": "u", "clientId": c, "content": []}))
                        .collect();
                    json!({"id": id, "status": "inProgress", "items": items})
                })
                .collect();
            json!({"data": list, "nextCursor": null})
        };
        let kid = self.kids.iter().position(|k| k.id == thread);
        let r = match method {
            "thread/list" => {
                assert_eq!(p["ancestorThreadId"], THREAD);
                let data: Vec<Value> = self
                    .kids
                    .iter()
                    .map(|k| {
                        let status = if k.turn.is_some() { "active" } else { "idle" };
                        json!({"id": k.id, "parentThreadId": k.parent, "status": {"type": status},
                            "source": {"subAgent": {"thread_spawn": {
                                "agent_path": format!("/root/{}", k.id), "agent_role": null}}}})
                    })
                    .collect();
                json!({"data": data, "nextCursor": null})
            }
            "thread/read" => {
                let status = if self.turn.is_some() {
                    "active"
                } else {
                    "idle"
                };
                json!({"thread": {"id": THREAD, "status": {"type": status}}})
            }
            "thread/turns/list" if ours => {
                let mut r = turns(self.turn.clone());
                let past = self.past.iter().map(|t| {
                    let mut t = turns(Some(t.clone()))["data"][0].clone();
                    t["status"] = json!("completed");
                    t
                });
                r["data"].as_array_mut().unwrap().extend(past);
                r
            }
            "thread/items/list" if self.items.contains_key(&thread) => {
                assert_eq!(p["sortDirection"], "desc");
                let from: usize = p["cursor"].as_str().map_or(0, |c| c.parse().unwrap());
                let to = from + p["limit"].as_u64().unwrap() as usize;
                let all = &self.items[&thread];
                let page: Vec<&Value> = all.iter().rev().skip(from).take(to - from).collect();
                json!({"data": page, "nextCursor": (to < all.len()).then(|| to.to_string())})
            }
            "thread/items/list" => {
                let of = self.given.iter().filter(|(t, _)| p["turnId"] == json!(t));
                let data: Vec<Value> = of
                    .map(|(t, kid)| {
                        json!({"turnId": t, "item": {"type": "subAgentActivity", "id": "i",
                            "kind": "interacted", "agentThreadId": kid}})
                    })
                    .collect();
                json!({"data": data, "nextCursor": null})
            }
            "thread/turns/list" => {
                let mut r = turns(
                    kid.and_then(|k| self.kids[k].turn.clone())
                        .map(|t| (t, None)),
                );
                if let Some(t) = r.pointer_mut("/data/0") {
                    t["rootTurnId"] = json!(self.kids[kid.unwrap()].root);
                } else if let Some(over) = self.over.get(&thread) {
                    r["data"] = json!([{"id": over, "status": "interrupted", "items": []}]);
                }
                r
            }
            "turn/interrupt" => {
                let turn = p["turnId"].as_str().unwrap().to_owned();
                let runs = match kid {
                    Some(k) => self.kids[k].turn.clone(),
                    None => self.turn.as_ref().map(|t| t.0.clone()),
                };
                if runs.as_ref() != Some(&turn) {
                    return Some(Ok(Err("no active turn to interrupt")));
                }
                self.ended.push(turn.clone());
                if ours {
                    self.tell(
                        "thread/tokenUsage/updated",
                        json!({"threadId": thread, "turnId": turn}),
                    );
                }
                if !self.stuck {
                    match kid {
                        Some(k) => {
                            self.over.insert(thread.clone(), turn.clone());
                            self.kids[k].turn = self.next.take();
                            self.kids[k].commands += usize::from(self.kids[k].turn.is_some());
                        }
                        None => self.turn = None,
                    }
                    self.tell(
                        "turn/completed",
                        json!({"threadId": thread,
                        "turn": {"id": turn, "status": "interrupted"}}),
                    );
                }
                json!({})
            }
            "thread/backgroundTerminals/list" => {
                let data: Vec<Value> = match kid {
                    Some(k) => (0..self.kids[k].commands)
                        .map(|i| json!({"itemId": format!("{thread}-{i}"), "processId": i.to_string(),
                            "command": "make"}))
                        .collect(),
                    None => self
                        .terminals
                        .iter()
                        .map(|(item, _, command)| {
                            json!({"itemId": item, "processId": format!("p-{item}"), "command": command})
                        })
                        .collect(),
                };
                json!({"data": data, "nextCursor": null})
            }
            "thread/backgroundTerminals/terminate" if let Some(k) = kid => {
                assert!(self.kids[k].commands > 0);
                self.kids[k].commands -= 1;
                self.ended.push(thread);
                json!({"terminated": true})
            }
            "thread/backgroundTerminals/terminate" => {
                let process = p["processId"].as_str().unwrap();
                let at = self
                    .terminals
                    .iter()
                    .position(|(item, _, _)| process == format!("p-{item}"));
                if let Some(at) = at {
                    let (item, turn, command) = self.terminals.remove(at);
                    self.ended.push(item.clone());
                    self.finish(&item, &turn, &command, -1);
                }
                json!({"terminated": at.is_some()})
            }
            m => panic!("not answered here: {m}"),
        };
        Some(Ok(Ok(r)))
    }

    fn finish(&self, item: &str, turn: &str, command: &str, code: i64) {
        self.tell("item/completed", json!({"threadId": THREAD, "turnId": turn, "item": {
            "type": "commandExecution", "id": item, "command": command, "source": "unifiedExecStartup",
            "status": if code == 0 { "completed" } else { "failed" }, "exitCode": code}}));
    }
}

/// The fake app-server: each connection is handed to the test, or refused. What the fake
/// answers by itself (`Work`) never gets to the test.
struct Fake {
    conns: mpsc::UnboundedSender<Server>,
    refuse: Mutex<Option<String>>,
    work: Arc<Mutex<Work>>,
}

impl Connector for Fake {
    fn connect(&self, _cwd: String) -> Pin<Box<dyn Future<Output = Result<Conn, Text>> + Send>> {
        let refused = self.refuse.lock().unwrap().clone();
        let (to_server, mut sent) = mpsc::unbounded_channel::<String>();
        let (pass, rx) = mpsc::unbounded_channel();
        let (tx, from_server) = mpsc::unbounded_channel::<String>();
        if refused.is_none() {
            let work = self.work.clone();
            // Not kept by the task: the connection ends as the test drops its `Server`.
            let back = tx.downgrade();
            work.lock().unwrap().heard.push(tx.downgrade());
            tokio::spawn(async move {
                while let Some(text) = sent.recv().await {
                    let m: Value = serde_json::from_str(&text).unwrap();
                    let answer = work.lock().unwrap().answer(&m);
                    match answer {
                        None => {
                            if pass.send(text).is_err() {
                                break;
                            }
                        }
                        Some(Err(())) => {}
                        Some(Ok(r)) => {
                            let Some(back) = back.upgrade() else { break };
                            let _ = back.send(
                                match r {
                                    Ok(r) => json!({"jsonrpc": "2.0", "id": m["id"], "result": r}),
                                    Err(why) => json!({"jsonrpc": "2.0", "id": m["id"],
                                    "error": {"code": -32600, "message": why}}),
                                }
                                .to_string(),
                            );
                        }
                    }
                }
            });
            let _ = self.conns.send(Server {
                rx,
                tx,
                skipped: Vec::new(),
            });
        }
        Box::pin(async move {
            match refused {
                Some(why) => Err(Text::plain(why)),
                None => Ok(Conn {
                    tx: to_server,
                    rx: from_server,
                }),
            }
        })
    }
}

/// No Claude Code: these are Codex's threads.
struct NoClaude;

impl super::super::Spawner for NoClaude {
    fn spawn(&self, _: &super::super::Spawn) -> Result<super::super::Proc, Text> {
        Err(Text::plain("no Claude Code here"))
    }
}

struct Rig {
    _dir: tempfile::TempDir,
    repo: String,
    rollout: String,
    engine: SharedEngine,
    conns: mpsc::UnboundedReceiver<Server>,
    fake: Arc<Fake>,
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
        let history = root.join("codex/sessions/2026/12/15");
        std::fs::create_dir_all(&history).unwrap();
        // The thread's rollout, in the lab's repository.
        let rollout = history.join(format!("rollout-2026-12-15T00-00-00-{THREAD}.jsonl"));
        std::fs::write(
            &rollout,
            format!(
                "{}\n",
                json!({"type": "session_meta", "payload": {"id": THREAD, "cwd": repo}})
            ),
        )
        .unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        Self::with(dir, root, repo, rollout, release_after, None)
    }

    fn with(
        dir: tempfile::TempDir,
        root: std::path::PathBuf,
        repo: std::path::PathBuf,
        rollout: std::path::PathBuf,
        release_after: Duration,
        db: Option<&std::path::Path>,
    ) -> Rig {
        let store = match db {
            Some(db) => Store::open(db).unwrap(),
            None => Store::open_in_memory().unwrap(),
        };
        let mut e = Engine::new(Config::default(), store).unwrap();
        e.set_launch_locations(crate::launch::Locations {
            home: root.join("home"),
            claude: root.join("claude"),
            codex: root.join("codex"),
        });
        let engine: SharedEngine = Arc::new(std::sync::Mutex::new(e));
        let (tx, rx) = mpsc::unbounded_channel();
        let (ctx, conns) = mpsc::unbounded_channel();
        let fake = Arc::new(Fake {
            conns: ctx,
            refuse: Mutex::new(None),
            work: Default::default(),
        });
        let (sides_tx, sides_rx) = mpsc::unbounded_channel();
        let driver = tokio::spawn(super::super::run(
            engine.clone(),
            rx,
            Arc::new(NoClaude),
            fake.clone(),
            release_after,
            None,
            sides_rx,
        ));
        lock(&engine).set_owned_driver(tx);
        lock(&engine).set_codex(fake.clone());
        let (side_tx, side_rx) = mpsc::unbounded_channel();
        let bins = crate::launch::Bins {
            claude: None,
            codex: None,
            home: root.join("home"),
            claude_config: root.join("claude"),
        };
        tokio::spawn(crate::side::run(
            engine.clone(),
            side_rx,
            bins,
            sides_tx,
            fake.clone(),
        ));
        lock(&engine).set_side_runner(side_tx);
        Rig {
            _dir: dir,
            repo: repo.to_str().unwrap().to_owned(),
            rollout: rollout.to_str().unwrap().to_owned(),
            engine,
            conns,
            fake,
            driver,
        }
    }

    fn command(&self, op: CommandOp) -> CommandResult {
        let c = cmd(op);
        let mut e = lock(&self.engine);
        let (resume, history) = Engine::launch_history_wanted(&c);
        let loc = e.locations();
        let reads = Engine::launch_reads_wanted(&c).map(|(agent, path)| {
            crate::launch::read(agent, path.as_deref(), &loc).with_history(
                resume.as_deref(),
                history.as_ref().map(|c| c.as_deref()),
                &loc,
                std::time::Instant::now() + Duration::from_secs(60),
            )
        });
        e.set_launch_reads(reads);
        e.command("phone", &c)
    }

    /// A launch in a worktree, with instruction `prompt`; `between` runs after the command's
    /// reads and before the engine takes it. Its id.
    fn launch_worktree(&self, prompt: &str, between: impl FnOnce()) -> String {
        let c = cmd(CommandOp::LaunchStart {
            agent: Agent::Codex,
            path: self.repo.clone(),
            worktree: true,
            prompt: Some(prompt.to_owned()),
            attachments: vec![],
            model: None,
            effort: None,
            mode: None,
            resume: None,
            take_over: None,
            copy: false,
            read: false,
        });
        let loc = lock(&self.engine).locations();
        let reads = Engine::launch_reads_wanted(&c)
            .map(|(agent, path)| crate::launch::read(agent, path.as_deref(), &loc));
        between();
        let mut e = lock(&self.engine);
        e.set_launch_reads(reads);
        let r = e.command("phone", &c);
        assert!(r.ok, "{r:?}");
        r.data.unwrap()["launch"].as_str().unwrap().to_owned()
    }

    fn launch_with(&self, prompt: &str, mode: Option<&str>, resume: bool) -> String {
        let r = self.command(CommandOp::LaunchStart {
            agent: Agent::Codex,
            path: self.repo.clone(),
            worktree: false,
            prompt: (!prompt.is_empty()).then(|| prompt.to_owned()),
            attachments: vec![],
            model: None,
            effort: None,
            mode: mode.map(str::to_owned),
            resume: resume.then(|| THREAD.to_owned()),
            take_over: None,
            copy: false,
            read: false,
        });
        assert!(r.ok, "{r:?}");
        r.data.unwrap()["launch"].as_str().unwrap().to_owned()
    }

    fn launch(&self, prompt: &str) -> String {
        self.launch_with(prompt, None, false)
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

    async fn conn(&mut self) -> Server {
        tokio::time::timeout(WAIT, self.conns.recv())
            .await
            .expect("no connection to Codex")
            .unwrap()
    }

    /// A new launch with instruction `prompt`, on a connection: Codex starts the thread and
    /// the turn (`turn`) of the instruction. The turn's parameters.
    async fn running(&mut self, prompt: &str, turn: &str) -> (Server, Value) {
        self.launch(prompt);
        let mut c = self.conn().await;
        c.hello("0.179.0").await;
        let repo = self.repo.clone();
        let rollout = self.rollout.clone();
        c.started(&repo, &rollout).await;
        let p = c.turn(turn).await;
        self.until("the turn runs", |e| {
            e.session(SID).is_some_and(|s| s.turn == TurnState::Running)
        })
        .await;
        (c, p)
    }

    /// Turn `turn` runs in the thread on the fake app-server, opened by a message of
    /// `client`; from now on the fake answers reads of it, and its interrupt.
    fn runs(&self, turn: &str, client: Value) {
        let mut w = self.work();
        w.answers = true;
        w.turn = Some((turn.to_owned(), Some(client)));
    }

    /// Command `item` started in turn `turn`, and runs on until something ends it.
    fn command_runs(&self, turn: &str, item: &str) {
        let mut w = self.work();
        w.terminals
            .push((item.into(), turn.into(), format!("run {item}")));
        w.tell(
            "item/started",
            json!({"threadId": THREAD, "turnId": turn, "item": {"type": "commandExecution",
                "id": item, "command": format!("run {item}"), "source": "unifiedExecStartup",
                "status": "inProgress"}}),
        );
    }

    /// Subagent `id` started in turn `turn` of the thread, and runs a turn and a command.
    fn subagent_runs(&self, turn: &str, id: &str) {
        let mut w = self.work();
        w.kids.push(Kid {
            id: id.into(),
            parent: THREAD.into(),
            turn: Some(format!("{id}-turn")),
            root: turn.into(),
            commands: 1,
        });
        w.tell(
            "item/started",
            json!({"threadId": THREAD, "turnId": turn, "item": {"type": "subAgentActivity",
                "id": format!("a-{id}"), "kind": "started", "agentThreadId": id}}),
        );
    }

    /// A turn of the Mac's begins, opened by a message of its terminal.
    fn mac_turn_runs(&self, turn: &str) {
        let mut w = self.work();
        w.answers = true;
        w.turn = Some((turn.into(), Some(json!("tui"))));
        w.tell(
            "turn/started",
            json!({"threadId": THREAD, "turn": {"id": turn, "status": "inProgress"}}),
        );
        w.tell(
            "item/completed",
            json!({"threadId": THREAD, "turnId": turn, "item": {"type": "userMessage",
                "id": format!("m-{turn}"), "clientId": "tui",
                "content": [{"type": "text", "text": "at the Mac"}]}}),
        );
    }

    /// Waits for the notice of an End that left something, and returns it.
    async fn until_left(
        &self,
        rx: &mut tokio::sync::broadcast::Receiver<denrei_proto::Event>,
    ) -> String {
        let end_at = Instant::now() + WAIT;
        loop {
            if let Some(text) = notices(&drain(rx), "launch.stop_failed").pop() {
                return text;
            }
            assert!(Instant::now() < end_at, "never told");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn until_ended(&self) {
        self.until("the session is off", |e| !e.session(SID).unwrap().rc)
            .await;
    }

    async fn until_background(&self, n: usize) {
        self.until("what runs is shown", |e| {
            e.session(SID).unwrap().background.len() == n
        })
        .await;
    }

    /// What runs on the fake app-server.
    fn work(&self) -> std::sync::MutexGuard<'_, Work> {
        self.fake.work.lock().unwrap()
    }

    fn turn(&self) -> TurnState {
        lock(&self.engine).session(SID).unwrap().turn
    }

    fn launch_state(&self, id: &str) -> LaunchState {
        lock(&self.engine).launch_info(id).unwrap().state
    }

    /// Waits until `f` holds of the engine.
    async fn until(&self, what: &str, f: impl Fn(&Engine) -> bool) {
        let end = Instant::now() + WAIT;
        while !f(&lock(&self.engine)) {
            if Instant::now() >= end {
                let e = lock(&self.engine);
                panic!(
                    "never: {what}: {:?}",
                    e.session(SID).map(|s| (s.turn, s.launch))
                );
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

fn drain(rx: &mut tokio::sync::broadcast::Receiver<denrei_proto::Event>) -> Vec<EventBody> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        out.push(ev.body);
    }
    out
}

fn notices(evs: &[EventBody], code: &str) -> Vec<String> {
    evs.iter()
        .filter_map(|b| match b {
            EventBody::Notice { code: c, text, .. } if c == code => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_launch_starts_a_thread_and_its_turn_with_the_instruction() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let id = rig.launch("Fix the login bug\nand test it");
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (sid, p) = c.call("thread/start").await;
    assert_eq!(
        (p["cwd"].as_str(), p["serviceName"].as_str()),
        (Some(rig.repo.as_str()), Some("denrei"))
    );
    // Unbound until Codex has started the thread.
    assert_eq!(rig.launch_state(&id), LaunchState::Starting);
    c.reply(&sid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    let (_, name) = c.call("thread/name/set").await;
    assert_eq!(
        name,
        json!({"threadId": THREAD, "name": "Fix the login bug"})
    );
    c.check("idle").await;
    let (tid, p) = c.call("turn/start").await;
    assert_eq!(p["threadId"], THREAD);
    assert_eq!(p["input"][0]["text"], "Fix the login bug\nand test it");
    // The thread's own settings, checked, are named in the turn, with the device as the
    // reviewer.
    assert_eq!(p["approvalPolicy"], "on-request");
    assert_eq!(p["approvalsReviewer"], "user");
    assert_eq!(p["sandboxPolicy"]["type"], "workspaceWrite");
    assert_eq!(p["sandboxPolicy"]["writableRoots"], json!([]));
    assert_eq!(p["collaborationMode"]["mode"], "default");
    // It runs in the session's directory, whatever another client set.
    assert_eq!(p["cwd"], rig.repo.as_str());
    assert_eq!(p["runtimeWorkspaceRoots"], json!([rig.repo]));
    assert_eq!(
        p["environments"],
        json!([{"environmentId": "local", "cwd": rig.repo, "runtimeWorkspaceRoots": [rig.repo]}])
    );
    assert_eq!(p["model"], "gpt-test");
    assert_eq!(rig.launch_state(&id), LaunchState::Bound);
    c.reply(&tid, json!({"turn": {"id": "t1", "status": "inProgress"}}));
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "t1", "status": "inProgress"}}),
    );
    rig.until("the turn runs", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    let mut events = lock(&rig.engine).subscribe();
    // A command runs and ends; then the reply, and the turn's end.
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "t1", "item": {"type": "commandExecution", "id": "c1",
            "command": "make test", "cwd": rig.repo, "status": "inProgress"}}),
    );
    c.note(
        "item/completed",
        json!({"threadId": THREAD, "turnId": "t1", "item": {"type": "commandExecution", "id": "c1",
            "command": "make test", "status": "completed", "aggregatedOutput": "ok", "exitCode": 0}}),
    );
    c.reply_text("t1", "Fixed and tested.");
    c.completed("t1");
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    let evs = drain(&mut events);
    assert!(
        evs.iter()
            .any(|b| matches!(b, EventBody::ToolStarted { name, .. } if name == "Bash"))
    );
    assert!(evs.iter().any(|b| matches!(
        b,
        EventBody::MessageAssistant { markdown, .. } if markdown == "Fixed and tested."
    )));
    let s = lock(&rig.engine).session(SID).unwrap();
    assert_eq!(s.title.as_deref(), Some("Fix the login bug"));
    // The thread is shared with a terminal at the Mac, never held from it.
    let l = s.launch.unwrap();
    assert!(l.held.is_none());
    assert_eq!(
        l.attach_hint.as_deref(),
        Some(format!("codex resume {THREAD}").as_str())
    );
    rig.driver.abort();
}

#[tokio::test]
async fn instructions_during_a_turn_wait_for_it_and_follow_in_order() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    let r = rig.send("second");
    assert!(r.ok, "{r:?}");
    assert!(rig.send("third").ok);
    c.reply_text("t1", "one");
    c.completed("t1");
    let p = c.turn("t2").await;
    assert_eq!(p["input"][0]["text"], "second");
    c.completed("t2");
    let p = c.turn("t3").await;
    assert_eq!(p["input"][0]["text"], "third");
    c.completed("t3");
    rig.until("all ran", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    assert!(c.skipped.iter().all(|m| m["method"] != "turn/steer"));
    rig.driver.abort();
}

#[tokio::test]
async fn an_approval_is_answered_from_the_device() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("deploy", "t1").await;
    let mut c = c;
    c.ask(
        90,
        "item/commandExecution/requestApproval",
        json!({"threadId": THREAD, "turnId": "t1", "itemId": "c1", "command": "curl -sI https://example.com",
            "cwd": rig.repo, "reason": "network"}),
    );
    rig.until("the approval is shown", |e| {
        e.session(SID).unwrap().turn == TurnState::AwaitingApproval
    })
    .await;
    let r = rig.command(CommandOp::ApprovalDecide {
        s: SID.into(),
        n: 1,
        decision: Decision::Allow,
        reason: None,
        digest: None,
    });
    assert!(r.ok, "{r:?}");
    assert_eq!(c.answer(90).await, json!({"decision": "accept"}));
    c.note(
        "serverRequest/resolved",
        json!({"threadId": THREAD, "requestId": 90}),
    );
    rig.until("the turn runs on", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    // A denial declines.
    c.ask(
        91,
        "item/commandExecution/requestApproval",
        json!({"threadId": THREAD, "turnId": "t1", "itemId": "c2", "command": "rm -rf build"}),
    );
    rig.until("the approval is shown", |e| {
        e.session(SID).unwrap().turn == TurnState::AwaitingApproval
    })
    .await;
    let r = rig.command(CommandOp::ApprovalDecide {
        s: SID.into(),
        n: 2,
        decision: Decision::Deny,
        reason: None,
        digest: None,
    });
    assert!(r.ok, "{r:?}");
    assert_eq!(c.answer(91).await, json!({"decision": "decline"}));
    // A change whose diff isn't whole hunks.
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "t1", "item": {"type": "fileChange", "id": "p2",
            "status": "inProgress", "changes": [{"path": "a.txt", "kind": {"type": "update", "move_path": null},
            "diff": "@@ -1,2 +1,2 @@\n-a\n+b\n"}]}}),
    );
    c.ask(
        95,
        "item/fileChange/requestApproval",
        json!({"threadId": THREAD, "turnId": "t1", "itemId": "p2"}),
    );
    assert_eq!(c.answer(95).await, json!({"decision": "decline"}));
    rig.driver.abort();
}

/// The request as Codex 0.179.0 and 0.180.0 send it: `decline` isn't among the decisions they
/// list, and is taken all the same.
#[tokio::test]
async fn an_approval_as_codex_sends_it_reaches_the_device() {
    for (n, decision, answer) in [
        (1, Decision::Allow, "accept"),
        (2, Decision::Deny, "decline"),
    ] {
        let mut rig = Rig::new(Duration::from_secs(600));
        let (mut c, _) = rig.running("make a directory", "t1").await;
        let command = "/bin/zsh -lc 'mkdir -p ~/out'";
        let words = json!(["/bin/zsh", "-lc", "mkdir -p ~/out"]);
        c.note(
            "item/started",
            json!({"threadId": THREAD, "turnId": "t1", "item": {"type": "commandExecution",
                "id": "c1", "command": command, "source": "agent", "status": "inProgress"}}),
        );
        c.ask(
            0,
            "item/commandExecution/requestApproval",
            json!({"kind": "command", "threadId": THREAD, "turnId": "t1", "itemId": "c1",
                "startedAtMs": 1_798_032_696_831_i64, "environmentId": "local",
                "reason": "Do you want to allow this command outside the sandbox?",
                "command": command, "cwd": rig.repo,
                "commandActions": [{"type": "unknown", "command": "mkdir -p ~/out"}],
                "proposedExecpolicyAmendment": words,
                "availableDecisions": ["accept",
                    {"acceptWithExecpolicyAmendment": {"execpolicy_amendment": words}},
                    "cancel"]}),
        );
        rig.until("it reaches the device", |e| e.session_approvals(SID) == 1)
            .await;
        let r = decide(&rig, 1, decision);
        assert!(r.ok, "{n}: {r:?}");
        assert_eq!(c.answer(0).await, json!({"decision": answer}));
        rig.driver.abort();
    }
}

/// A subagent asks in a thread of its own: its request reaches the device as one of the turn
/// that started it, while that one runs. It ends with the subagent's own turn.
#[tokio::test]
async fn an_approval_a_subagent_asks_for_reaches_the_device() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("use a subagent", "t1").await;
    rig.subagent_runs("t1", "kid");
    subagent_asks(&c, 0, "kid");
    rig.until("it reaches the device", |e| e.session_approvals(SID) == 1)
        .await;
    let mut events = lock(&rig.engine).subscribe();
    assert!(decide(&rig, 1, Decision::Allow).ok);
    assert_eq!(c.answer(0).await, json!({"decision": "accept"}));
    c.note(
        "item/completed",
        json!({"threadId": "kid", "turnId": "kid-turn", "item": {"type": "commandExecution",
            "id": "x0", "command": "make", "status": "completed", "exitCode": 0}}),
    );
    // Answered at the Mac instead: closed on devices.
    subagent_asks(&c, 1, "kid");
    rig.until("the next reaches the device", |e| {
        e.session_approvals(SID) == 1
    })
    .await;
    c.note(
        "serverRequest/resolved",
        json!({"threadId": "kid", "requestId": 1}),
    );
    rig.until("it closes", |e| e.session_approvals(SID) == 0)
        .await;
    // Another turn of the subagent's ends nothing; its own does.
    subagent_asks(&c, 2, "kid");
    rig.until("one more reaches the device", |e| {
        e.session_approvals(SID) == 1
    })
    .await;
    let over =
        |turn: &str| json!({"threadId": "kid", "turn": {"id": turn, "status": "interrupted"}});
    c.note("turn/completed", over("kid-before"));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(lock(&rig.engine).session_approvals(SID), 1);
    c.note("turn/completed", over("kid-turn"));
    rig.until("it expires", |e| e.session_approvals(SID) == 0)
        .await;
    assert_eq!(rig.turn(), TurnState::Running);
    use denrei_proto::ApprovalResolution::{Allow, Expired, Pc};
    assert_eq!(resolutions(&drain(&mut events)), [Allow, Pc, Expired]);
    assert!(!c.answered(2).await);
    rig.driver.abort();
}

fn subagent_asks(c: &Server, id: i64, kid: &str) {
    c.ask(
        id,
        "item/commandExecution/requestApproval",
        json!({"kind": "command", "threadId": kid, "turnId": format!("{kid}-turn"),
            "itemId": format!("x{id}"), "command": "make", "availableDecisions": ["accept", "cancel"]}),
    );
}

/// A subagent's request is never shown as another turn's than the one that started it: once
/// that is over, the session's is declined, with a notice, and the Mac's left to the Mac, also
/// while a turn of the device's runs.
#[tokio::test]
async fn a_subagents_approval_isnt_shown_as_another_turns() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("use a subagent", "t1").await;
    rig.subagent_runs("t1", "kid");
    subagent_asks(&c, 0, "kid");
    rig.until("it reaches the device", |e| e.session_approvals(SID) == 1)
        .await;
    let mut events = lock(&rig.engine).subscribe();
    // The turn ends with the request open: the subagent, which goes on, waits on nobody.
    c.completed("t1");
    assert_eq!(c.answer(0).await, json!({"decision": "decline"}));
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle && e.session_approvals(SID) == 0
    })
    .await;
    subagent_asks(&c, 1, "kid");
    assert_eq!(c.answer(1).await, json!({"decision": "decline"}));
    rig.mac_turn_runs("t2");
    rig.subagent_runs("t2", "macs");
    rig.work().turn = None;
    c.completed("t2");
    rig.until_background(2).await;
    rig.work().answers = false;
    rig.send("second");
    c.turn("t3").await;
    rig.until("the device's turn runs", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    drain(&mut events);
    subagent_asks(&c, 2, "macs");
    assert!(!c.answered(2).await);
    subagent_asks(&c, 3, "kid");
    assert_eq!(c.answer(3).await, json!({"decision": "decline"}));
    assert_eq!(lock(&rig.engine).session_approvals(SID), 0);
    assert_eq!(rig.turn(), TurnState::Running);
    assert_eq!(notices(&drain(&mut events), "approval.unshown").len(), 2);
    rig.driver.abort();
}

#[tokio::test]
async fn an_approval_answered_at_the_mac_is_closed_on_devices() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("deploy", "t1").await;
    let mut events = lock(&rig.engine).subscribe();
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "t1", "item": {"type": "fileChange", "id": "p1",
            "status": "inProgress", "changes": [{"path": "notes.txt", "kind": {"type": "add"}, "diff": "hello"}]}}),
    );
    c.ask(
        90,
        "item/fileChange/requestApproval",
        json!({"threadId": THREAD, "turnId": "t1", "itemId": "p1"}),
    );
    rig.until("the approval is shown", |e| {
        e.session(SID).unwrap().turn == TurnState::AwaitingApproval
    })
    .await;
    // The terminal at the Mac answered first.
    c.note(
        "serverRequest/resolved",
        json!({"threadId": THREAD, "requestId": 90}),
    );
    rig.until("the approval is closed", |e| e.session_approvals(SID) == 0)
        .await;
    let evs = drain(&mut events);
    assert!(
        evs.iter()
            .any(|b| matches!(b, EventBody::ApprovalResolved { .. })),
        "{evs:?}"
    );
    // A decision after it is refused, and nothing reaches Codex.
    let r = rig.command(CommandOp::ApprovalDecide {
        s: SID.into(),
        n: 1,
        decision: Decision::Allow,
        reason: None,
        digest: None,
    });
    assert!(!r.ok, "{r:?}");
    rig.driver.abort();
}

#[tokio::test]
async fn a_call_of_the_apps_own_tool_is_the_apps_to_answer() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("go", "t1").await;
    let mut events = lock(&rig.engine).subscribe();
    let call = |c: &Server, id: i64, turn: &str, item: &str| {
        c.ask(
            id,
            "item/tool/call",
            json!({"threadId": THREAD, "turnId": turn, "callId": item, "tool": "app_tool",
                "arguments": {}}),
        );
    };
    let answered = |c: &Server, turn: &str, item: &str| {
        c.note(
            "item/completed",
            json!({"threadId": THREAD, "turnId": turn,
                "item": {"type": "dynamicToolCall", "id": item, "status": "completed"}}),
        );
    };
    // The app, which gave the thread the tool, answers: nothing of it is the daemon's, nor shown.
    call(&c, 81, "t1", "c1");
    assert!(!c.answered(81).await);
    answered(&c, "t1", "c1");
    tokio::time::sleep(TOOL_WAIT + Duration::from_millis(100)).await;
    assert!(!c.answered(81).await);
    // It isn't there: a turn of the daemon's doesn't wait on nobody.
    call(&c, 82, "t1", "c2");
    let e = c.error(82).await;
    assert!(e["message"].as_str().unwrap().contains("declined"), "{e}");
    c.completed("t1");
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    assert_eq!(notices(&drain(&mut events), "approval.unshown").len(), 1);
    // In a turn of the Mac's it is never answered for it.
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "m1", "status": "inProgress"}}),
    );
    call(&c, 83, "m1", "c3");
    tokio::time::sleep(TOOL_WAIT + Duration::from_millis(100)).await;
    assert!(!c.answered(83).await);
    assert!(notices(&drain(&mut events), "approval.unshown").is_empty());
    rig.driver.abort();
}

/// Once one call of the app's tools wasn't answered, the next don't wait as long: a turn that makes
/// several isn't held up for each. One that is answered has them wait again.
#[tokio::test]
async fn calls_of_the_apps_tools_wait_less_once_nobody_answered() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("go", "t1").await;
    let call = |c: &Server, id: i64, item: &str| {
        c.ask(
            id,
            "item/tool/call",
            json!({"threadId": THREAD, "turnId": "t1", "callId": item, "tool": "app_tool",
                "arguments": {}}),
        );
        Instant::now()
    };
    let first = call(&c, 81, "c1");
    c.error(81).await;
    assert!(first.elapsed() >= TOOL_WAIT);
    // (the fake answers the call as Codex does, once it is declined)
    let done = |c: &Server, item: &str| {
        c.note(
            "item/completed",
            json!({"threadId": THREAD, "turnId": "t1",
                "item": {"type": "dynamicToolCall", "id": item, "status": "failed"}}),
        );
    };
    done(&c, "c1");
    // (the shortest of a few: a busy machine only makes one longer)
    let mut waits = Vec::new();
    for n in 0..5 {
        let item = format!("again{n}");
        let next = call(&c, 90 + n, &item);
        c.error(90 + n).await;
        waits.push(next.elapsed());
        done(&c, &item);
    }
    assert!(waits.iter().min().unwrap() < &TOOL_WAIT, "{waits:?}");
    // The app is there after all, and answers this one.
    call(&c, 83, "c3");
    done(&c, "c3");
    tokio::time::sleep(TOOL_WAIT_AGAIN * 2).await;
    let again = call(&c, 84, "c4");
    c.error(84).await;
    assert!(again.elapsed() >= TOOL_WAIT, "{:?}", again.elapsed());
    rig.driver.abort();
}

#[tokio::test]
async fn a_request_denrei_doesnt_show_is_declined_in_its_turn_and_left_to_the_mac_in_one_of_the_macs()
 {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("go", "t1").await;
    let mut events = lock(&rig.engine).subscribe();
    c.ask(
        92,
        "item/permissions/requestApproval",
        json!({"threadId": THREAD, "turnId": "t1", "itemId": "x1"}),
    );
    // In the daemon's turn: declined, so the turn doesn't wait on nobody.
    let e = c.error(92).await;
    assert!(e["message"].as_str().unwrap().contains("declined"), "{e}");
    c.reply_text("t1", "done");
    c.completed("t1");
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    // In a turn of the Mac's: the Mac's to answer.
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "m1", "status": "inProgress"}}),
    );
    c.ask(
        93,
        "item/permissions/requestApproval",
        json!({"threadId": THREAD, "turnId": "m1", "itemId": "x2"}),
    );
    assert!(!c.answered(93).await);
    let evs = drain(&mut events);
    let said = notices(&evs, "approval.unshown");
    assert_eq!(said.len(), 2, "{evs:?}");
    assert!(said[0].contains("declined") && said[1].contains("answer it at the Mac"));
    rig.driver.abort();
}

#[tokio::test]
async fn an_approval_not_shown_in_full_isnt_offered() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("go", "t1").await;
    // A change whose item never came (no patch), one that asks for more places to write,
    // a command with permissions besides it, and one that can't be answered allow or deny.
    c.ask(
        90,
        "item/fileChange/requestApproval",
        json!({"threadId": THREAD, "turnId": "t1", "itemId": "p9"}),
    );
    assert_eq!(c.answer(90).await, json!({"decision": "decline"}));
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "t1", "item": {"type": "fileChange", "id": "p1",
            "status": "inProgress", "changes": [{"path": "a.txt", "kind": {"type": "add"}, "diff": "x"}]}}),
    );
    c.ask(
        91,
        "item/fileChange/requestApproval",
        json!({"threadId": THREAD, "turnId": "t1", "itemId": "p1", "grantRoot": "/"}),
    );
    assert_eq!(c.answer(91).await, json!({"decision": "decline"}));
    // A change whose diff isn't whole hunks.
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "t1", "item": {"type": "fileChange", "id": "p2",
            "status": "inProgress", "changes": [{"path": "a.txt", "kind": {"type": "update", "move_path": null},
            "diff": "@@ -1,2 +1,2 @@\n-a\n+b\n"}]}}),
    );
    c.ask(
        95,
        "item/fileChange/requestApproval",
        json!({"threadId": THREAD, "turnId": "t1", "itemId": "p2"}),
    );
    assert_eq!(c.answer(95).await, json!({"decision": "decline"}));
    c.ask(
        92,
        "item/commandExecution/requestApproval",
        json!({"threadId": THREAD, "turnId": "t1", "itemId": "c1", "command": "make",
            "additionalPermissions": {"fileSystem": {"write": ["/"]}}}),
    );
    assert_eq!(c.answer(92).await, json!({"decision": "decline"}));
    c.ask(
        93,
        "item/commandExecution/requestApproval",
        json!({"threadId": THREAD, "turnId": "t1", "itemId": "c2", "command": "make",
            "availableDecisions": ["acceptForSession", "decline"]}),
    );
    assert_eq!(c.answer(93).await, json!({"decision": "decline"}));
    c.ask(
        94,
        "item/commandExecution/requestApproval",
        json!({"threadId": THREAD, "turnId": "t1", "itemId": "c3"}),
    );
    assert_eq!(c.answer(94).await, json!({"decision": "decline"}));
    // None reached a device.
    assert_eq!(lock(&rig.engine).session_approvals(SID), 0);
    assert_eq!(rig.turn(), TurnState::Running);
    rig.driver.abort();
}

#[tokio::test]
async fn stop_interrupts_the_turn() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("long job", "t1").await;
    let r = rig.command(CommandOp::TurnStop {
        s: SID.into(),
        generation: None,
    });
    assert!(r.ok, "{r:?}");
    let (id, p) = c.call("turn/interrupt").await;
    assert_eq!(p, json!({"threadId": THREAD, "turnId": "t1"}));
    c.reply(&id, json!({}));
    c.note(
        "turn/completed",
        json!({"threadId": THREAD, "turn": {"id": "t1", "status": "interrupted"}}),
    );
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    rig.driver.abort();
}

#[tokio::test]
async fn settings_and_modes_go_with_the_next_turn() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    // Changed during the turn: taken, for the next one.
    let r = rig.command(CommandOp::LaunchSettings {
        s: SID.into(),
        model: Some("gpt-other".into()),
        effort: Some("high".into()),
        mode: Some("plan".into()),
        keep: vec![],
    });
    assert!(r.ok, "{r:?}");
    rig.until("the settings are the session's", |e| {
        e.session(SID)
            .unwrap()
            .launch
            .unwrap()
            .settings
            .mode
            .as_deref()
            == Some("plan")
    })
    .await;
    assert!(rig.send("plan it").ok);
    c.completed("t1");
    let p = c.turn("t2").await;
    assert_eq!(
        (p["model"].as_str(), p["effort"].as_str()),
        (Some("gpt-other"), Some("high"))
    );
    assert_eq!(p["approvalPolicy"], "on-request");
    assert_eq!(p["approvalsReviewer"], "user");
    assert_eq!(p["sandboxPolicy"]["type"], "workspaceWrite");
    assert_eq!(p["collaborationMode"]["mode"], "plan");
    assert_eq!(p["collaborationMode"]["settings"]["model"], "gpt-other");
    c.completed("t2");
    // Auto: Codex's reviewer answers, in the workspace sandbox.
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    let r = rig.command(CommandOp::LaunchSettings {
        s: SID.into(),
        model: Some("gpt-other".into()),
        effort: Some("high".into()),
        mode: Some("auto".into()),
        keep: vec![],
    });
    assert!(r.ok, "{r:?}");
    assert!(rig.send("do it").ok);
    let p = c.turn("t3").await;
    assert_eq!(p["approvalsReviewer"], "auto_review");
    assert_eq!(p["sandboxPolicy"]["type"], "workspaceWrite");
    assert_eq!(p["collaborationMode"]["mode"], "default");
    rig.driver.abort();
}

#[tokio::test]
async fn a_thread_that_never_asks_isnt_given_instructions() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let id = rig.launch("go");
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (sid, _) = c.call("thread/start").await;
    let mut a = thread_answer(&rig.repo, &rig.rollout, "idle");
    a["approvalPolicy"] = json!("never");
    c.reply(&sid, a);
    rig.until("the launch fails", |e| {
        e.launch_info(&id).unwrap().state == LaunchState::Failed
    })
    .await;
    let reason = lock(&rig.engine).launch_info(&id).unwrap().reason.unwrap();
    assert!(reason.contains("never asks"), "{reason}");
    // A mode the device chose is denrei's own: started with it, whatever the configuration.
    let id = rig.launch_with("go", Some("manual"), false);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (sid, _) = c.call("thread/start").await;
    let mut a = thread_answer(&rig.repo, &rig.rollout, "idle");
    a["approvalPolicy"] = json!("never");
    a["sandbox"] = json!({"type": "dangerFullAccess"});
    c.reply(&sid, a);
    let p = c.turn("t1").await;
    assert_eq!(p["approvalPolicy"], "on-request");
    assert_eq!(p["sandboxPolicy"]["type"], "workspaceWrite");
    assert_eq!(rig.launch_state(&id), LaunchState::Bound);
    rig.driver.abort();
}

#[tokio::test]
async fn an_old_codex_is_refused() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let id = rig.launch("go");
    let mut c = rig.conn().await;
    c.hello("0.178.2").await;
    rig.until("the launch fails", |e| {
        e.launch_info(&id).unwrap().state == LaunchState::Failed
    })
    .await;
    let reason = lock(&rig.engine).launch_info(&id).unwrap().reason.unwrap();
    assert!(
        reason.contains("0.178.2") && reason.contains("0.179.0"),
        "{reason}"
    );
    rig.driver.abort();
}

#[tokio::test]
async fn compact_runs_on_the_thread_in_turn() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    let r = rig.command(CommandOp::SessionCommand {
        s: SID.into(),
        name: "compact".into(),
        args: None,
    });
    assert!(r.ok, "{r:?}");
    assert!(rig.send("then this").ok);
    c.completed("t1");
    // The launch's settings are set on the thread first, as a turn names them.
    c.check("idle").await;
    let (id, p) = c.call("thread/settings/update").await;
    assert_eq!(p["threadId"], THREAD);
    assert_eq!(p["approvalPolicy"], "on-request");
    assert_eq!(p["approvalsReviewer"], "user");
    assert_eq!(p["sandboxPolicy"]["type"], "workspaceWrite");
    assert_eq!(p["cwd"], rig.repo.as_str());
    assert_eq!(p["model"], "gpt-test");
    assert_eq!(p["effort"], "medium");
    // Codex reports the thread's settings as they now are; the thread is read again right
    // before `/compact`.
    c.note(
        "thread/settings/updated",
        json!({"threadId": THREAD, "threadSettings": reported(&p)}),
    );
    c.reply(&id, json!({}));
    c.check_thread(verified(&rig.repo)).await;
    let (id, p) = c.call("thread/compact/start").await;
    assert_eq!(p, json!({"threadId": THREAD}));
    c.reply(&id, json!({}));
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "k1", "status": "inProgress"}}),
    );
    let mut events = lock(&rig.engine).subscribe();
    c.note(
        "item/completed",
        json!({"threadId": THREAD, "turnId": "k1", "item": {"type": "contextCompaction", "id": "x"}}),
    );
    c.completed("k1");
    let p = c.turn("t2").await;
    assert_eq!(p["input"][0]["text"], "then this");
    assert_eq!(notices(&drain(&mut events), "command.compacted").len(), 1);
    rig.driver.abort();
}

/// The prompt states until one is `Discarded` (or a while passed).
async fn discarded(
    events: &mut tokio::sync::broadcast::Receiver<denrei_proto::Event>,
) -> Vec<PromptState> {
    let mut states = Vec::new();
    let end = Instant::now() + WAIT;
    while !states.contains(&PromptState::Discarded) && Instant::now() < end {
        states.extend(prompt_states(&drain(events)));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    states
}

/// The `ThreadSettings` Codex reports after `thread/settings/update` `p`.
fn reported(p: &Value) -> Value {
    if let Some(id) = p.get("permissions") {
        let mut r = p.clone();
        r["activePermissionProfile"] = json!({"id": id, "extends": null});
        r.as_object_mut().unwrap().remove("permissions");
        return r;
    }
    json!({
        "cwd": p["cwd"], "approvalPolicy": p["approvalPolicy"],
        "approvalsReviewer": p["approvalsReviewer"], "sandboxPolicy": p["sandboxPolicy"],
        "model": p["model"], "effort": p["effort"], "environments": p["environments"],
        "collaborationMode": {"mode": "default", "settings": {"model": p["model"],
            "reasoning_effort": p["effort"], "developer_instructions": null}},
    })
}

#[tokio::test]
async fn compact_runs_when_its_settings_are_the_ones_the_thread_has() {
    // Codex reports the settings the turn before was given, and nothing when they are set again.
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, p) = rig.running("first", "t1").await;
    c.note(
        "thread/settings/updated",
        json!({"threadId": THREAD, "threadSettings": reported(&p)}),
    );
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    for changed in [false, true] {
        let mut events = lock(&rig.engine).subscribe();
        let r = rig.command(CommandOp::SessionCommand {
            s: SID.into(),
            name: "compact".into(),
            args: None,
        });
        assert!(r.ok, "{r:?}");
        c.check("idle").await;
        let (id, p) = c.call("thread/settings/update").await;
        if changed {
            let mut other = reported(&p);
            other["sandboxPolicy"]["networkAccess"] = json!(true);
            c.note(
                "thread/settings/updated",
                json!({"threadId": THREAD, "threadSettings": other}),
            );
        }
        c.reply(&id, json!({}));
        c.check_thread(verified(&rig.repo)).await;
        if changed {
            let states = discarded(&mut events).await;
            assert_eq!(states.last(), Some(&PromptState::Discarded));
            assert!(!c.asked("thread/compact/start"));
        } else {
            let (id, _) = c.call("thread/compact/start").await;
            c.reply(&id, json!({}));
            c.note(
                "turn/started",
                json!({"threadId": THREAD, "turn": {"id": "k1", "status": "inProgress"}}),
            );
            c.note(
                "item/completed",
                json!({"threadId": THREAD, "turnId": "k1",
                    "item": {"type": "contextCompaction", "id": "x"}}),
            );
            c.completed("k1");
            rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
                .await;
        }
    }
    rig.driver.abort();
}

#[tokio::test]
async fn compact_isnt_sent_after_its_settings_changed() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    for change in ["approvalPolicy", "cwd", "model"] {
        let mut events = lock(&rig.engine).subscribe();
        let r = rig.command(CommandOp::SessionCommand {
            s: SID.into(),
            name: "compact".into(),
            args: None,
        });
        assert!(r.ok, "{r:?}");
        c.check("idle").await;
        let (id, p) = c.call("thread/settings/update").await;
        // Another client of the thread sets something else after it.
        let mut other = reported(&p);
        other[change] = json!(match change {
            "approvalPolicy" => "never",
            "cwd" => "/elsewhere",
            _ => "gpt-other",
        });
        c.note(
            "thread/settings/updated",
            json!({"threadId": THREAD, "threadSettings": reported(&p)}),
        );
        c.reply(&id, json!({}));
        c.note(
            "thread/settings/updated",
            json!({"threadId": THREAD, "threadSettings": other}),
        );
        c.check_thread(verified(&rig.repo)).await;
        let states = discarded(&mut events).await;
        assert_eq!(states.last(), Some(&PromptState::Discarded), "{change}");
        assert!(!c.answered(-1).await);
        assert!(
            !c.skipped
                .iter()
                .any(|m| m["method"] == "thread/compact/start"),
            "{change}: {:?}",
            c.skipped
        );
        c.skipped.clear();
    }
    rig.driver.abort();
}

#[tokio::test]
async fn compact_isnt_sent_once_the_directory_changed_while_its_settings_were_set() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    let mut events = lock(&rig.engine).subscribe();
    let r = rig.command(CommandOp::SessionCommand {
        s: SID.into(),
        name: "compact".into(),
        args: None,
    });
    assert!(r.ok, "{r:?}");
    c.check("idle").await;
    let (id, p) = c.call("thread/settings/update").await;
    c.note(
        "thread/settings/updated",
        json!({"threadId": THREAD, "threadSettings": reported(&p)}),
    );
    c.reply(&id, json!({}));
    // Another real directory takes the project's path before the thread is read again.
    std::fs::rename(&rig.repo, format!("{}-moved", rig.repo)).unwrap();
    std::fs::create_dir_all(&rig.repo).unwrap();
    c.check_thread(verified(&rig.repo)).await;
    let states = discarded(&mut events).await;
    assert_eq!(states.last(), Some(&PromptState::Discarded));
    assert!(!c.answered(-1).await);
    assert!(
        !c.skipped
            .iter()
            .any(|m| m["method"] == "thread/compact/start"),
        "{:?}",
        c.skipped
    );
    rig.driver.abort();
}

#[tokio::test]
async fn a_turn_typed_at_the_mac_shows_in_the_session() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    let mut events = lock(&rig.engine).subscribe();
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "m1", "status": "inProgress"}}),
    );
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "m1", "item": {"type": "userMessage", "id": "u1",
            "content": [{"type": "text", "text": "typed at the Mac"}]}}),
    );
    rig.until("the turn runs", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    // An instruction from the device waits for it.
    assert!(rig.send("from the phone").ok);
    c.reply_text("m1", "answered");
    c.completed("m1");
    let p = c.turn("t2").await;
    assert_eq!(p["input"][0]["text"], "from the phone");
    let evs = drain(&mut events);
    assert!(
        evs.iter().any(|b| matches!(
            b,
            EventBody::MessageUser { text, .. } if text == "typed at the Mac"
        )),
        "{evs:?}"
    );
    rig.driver.abort();
}

#[tokio::test]
async fn a_resume_checks_the_thread_then_takes_the_instruction() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let id = rig.launch_with("go on", None, true);
    assert_eq!(rig.launch_state(&id), LaunchState::Bound);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, p) = c.call("thread/read").await;
    assert_eq!(p["threadId"], THREAD);
    c.reply(
        &rid,
        json!({"thread": {"id": THREAD, "status": {"type": "notLoaded"}}}),
    );
    let (rid, p) = c.call("thread/resume").await;
    assert_eq!(p["threadId"], THREAD);
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    let p = c.turn("t1").await;
    assert_eq!(p["input"][0]["text"], "go on");
    // No new thread, and no new name.
    assert!(
        c.skipped
            .iter()
            .all(|m| m["method"] != "thread/start" && m["method"] != "thread/name/set")
    );
    rig.driver.abort();
}

#[tokio::test]
async fn a_resume_of_a_thread_whose_state_cant_be_read_is_refused() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let mut events = lock(&rig.engine).subscribe();
    let id = rig.launch_with("go on", None, true);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, _) = c.call("thread/read").await;
    c.reply(
        &rid,
        json!({"thread": {"id": THREAD, "status": {"type": "unheard"}}}),
    );
    // The session stays, let go of; its instruction is dropped, with why.
    rig.until("the thread is let go of", |e| {
        e.launch_held(&id) == Some("released")
    })
    .await;
    assert!(c.skipped.iter().all(|m| m["method"] != "thread/resume"));
    let evs = drain(&mut events);
    assert!(
        evs.iter().any(|b| matches!(
            b,
            EventBody::PromptState {
                state: PromptState::Discarded,
                ..
            }
        )),
        "{evs:?}"
    );
    // The thread was never opened: the next instruction checks it again first.
    assert!(rig.send("now").ok);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, _) = c.call("thread/read").await;
    assert!(c.skipped.iter().all(|m| m["method"] != "thread/resume"));
    c.reply(
        &rid,
        json!({"thread": {"id": THREAD, "status": {"type": "idle"}}}),
    );
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    let p = c.turn("t1").await;
    assert_eq!(p["input"][0]["text"], "now");
    rig.driver.abort();
}

#[tokio::test]
async fn a_thread_the_codex_app_has_is_refused_with_what_to_do() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let mut events = lock(&rig.engine).subscribe();
    let id = rig.launch_with("go on", None, true);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, _) = c.call("thread/read").await;
    c.reply(
        &rid,
        json!({"thread": {"id": THREAD, "status": {"type": "notLoaded"}}}),
    );
    let (rid, _) = c.call("thread/resume").await;
    c.fail(
        &rid,
        &format!("thread {THREAD} already has an active writer"),
    );
    rig.until("the thread is let go of", |e| {
        e.launch_held(&id) == Some("released")
    })
    .await;
    let evs = drain(&mut events);
    let said = format!("{evs:?}");
    assert!(said.contains("quit that app there"), "{said}");
    // The session says so, with what to do, and no notice repeats it.
    assert!(notices(&evs, "session.exited").is_empty(), "{said}");
    let shown = lock(&rig.engine).session(SID).unwrap().launch.unwrap();
    assert_eq!(shown.attach_hint, None);
    let mac = shown.mac.expect("who has it");
    assert_eq!((mac.place.as_str(), mac.copy), ("codex", true));
    // Sent to meanwhile, it is refused at once, with who has it.
    let r = rig.send("and again");
    assert_eq!((r.ok, r.code.as_deref()), (false, Some("busy")), "{r:?}");
    assert_eq!(r.data.unwrap()["mac"]["copy"], true);
    // Free again: what is sent opens it.
    lock(&rig.engine).codex_seen_elsewhere(SID, None, None);
    let shown = lock(&rig.engine).session(SID).unwrap().launch.unwrap();
    assert!(shown.mac.is_none() && shown.attach_hint.is_some());
    assert!(rig.send("and again").ok);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    // Nothing was sent for the instruction: it is dropped, not run.
    assert!(c.skipped.iter().all(|m| m["method"] != "turn/start"));
    assert!(
        evs.iter().any(|b| matches!(
            b,
            EventBody::PromptState {
                state: PromptState::Discarded,
                ..
            }
        )),
        "{said}"
    );
    rig.driver.abort();
}

#[tokio::test]
async fn an_idle_thread_is_let_go_and_the_next_instruction_resumes_it() {
    let mut rig = Rig::new(Duration::from_millis(200));
    let (mut c, _) = rig.running("first", "t1").await;
    let id = lock(&rig.engine).session(SID).unwrap().launch.unwrap().id;
    c.completed("t1");
    let (uid, p) = c.call("thread/unsubscribe").await;
    assert_eq!(p, json!({"threadId": THREAD}));
    c.reply(&uid, json!({"status": "unsubscribed"}));
    rig.until("released", |e| e.launch_held(&id) == Some("released"))
        .await;
    assert!(rig.send("again").ok);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    let p = c.turn("t2").await;
    assert_eq!(p["input"][0]["text"], "again");
    rig.driver.abort();
}

#[tokio::test]
async fn a_thread_goes_at_once_for_the_app_at_the_mac() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    // During a turn it waits for the end.
    assert!(lock(&rig.engine).codex_has_open());
    lock(&rig.engine).codex_wanted_in_app("01a2a4df-1eef-7f12-a469-d800b1f6df62");
    lock(&rig.engine).codex_wanted_in_app(THREAD);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!c.asked("thread/unsubscribe"));
    c.completed("t1");
    let (uid, _) = c.call("thread/unsubscribe").await;
    c.reply(&uid, json!({"status": "unsubscribed"}));
    // Opened once more for Codex to free it soon.
    let (rid, p) = c.call("thread/resume").await;
    assert_eq!(p["config"], json!({"thread_unload_delay_secs": 1}));
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    let (uid, _) = c.call("thread/unsubscribe").await;
    c.reply(&uid, json!({"status": "unsubscribed"}));
    // An instruction meanwhile waits until Codex has unloaded that one, then opens it as ever, and
    // it stays open: nobody is at the app since.
    assert!(rig.send("again").ok);
    assert!(
        tokio::time::timeout(Duration::from_secs(1), rig.conns.recv())
            .await
            .is_err(),
        "the thread was opened again while it had the short delay"
    );
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, p) = c.call("thread/resume").await;
    assert!(p.get("config").is_none());
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    c.turn("t2").await;
    c.completed("t2");
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!c.asked("thread/unsubscribe"));
    rig.driver.abort();
}

#[tokio::test]
async fn an_instruction_while_the_thread_is_let_go_waits_for_the_run_before() {
    let mut rig = Rig::new(Duration::from_millis(200));
    let (mut c, _) = rig.running("first", "t1").await;
    let id = lock(&rig.engine).session(SID).unwrap().launch.unwrap().id;
    c.completed("t1");
    // Being let go of: Codex hasn't answered the unsubscribe yet.
    let (uid, _) = c.call("thread/unsubscribe").await;
    rig.until("releasing", |e| e.launch_held(&id) == Some("releasing"))
        .await;
    assert!(rig.send("again").ok);
    // The next run of the conversation starts only once this one has exited.
    assert!(
        tokio::time::timeout(Duration::from_millis(300), rig.conns.recv())
            .await
            .is_err(),
        "a second client of the thread while the first one was still on it"
    );
    c.reply(&uid, json!({"status": "unsubscribed"}));
    let mut c2 = rig.conn().await;
    c2.hello("0.179.0").await;
    let (rid, _) = c2.call("thread/resume").await;
    c2.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    let p = c2.turn("t2").await;
    assert_eq!(p["input"][0]["text"], "again");
    rig.until("the turn runs", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    // What is left of the run before tells nothing of this one.
    drop(c);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(rig.turn(), TurnState::Running);
    c2.completed("t2");
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    rig.driver.abort();
}

#[tokio::test]
async fn a_thread_no_turn_has_run_in_isnt_let_go_of() {
    let mut rig = Rig::new(Duration::from_millis(200));
    rig.launch("");
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let repo = rig.repo.clone();
    let rollout = rig.rollout.clone();
    c.started(&repo, &rollout).await;
    rig.until("bound", |e| e.session(SID).is_some()).await;
    // Codex couldn't resume it: it has no rollout until a turn runs.
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(
        !c.answered(-1).await
            && !c
                .skipped
                .iter()
                .any(|m| m["method"] == "thread/unsubscribe"),
        "{:?}",
        c.skipped
    );
    assert!(rig.send("now").ok);
    let p = c.turn("t1").await;
    assert_eq!(p["input"][0]["text"], "now");
    c.completed("t1");
    // Once one has, it is let go of when idle.
    let (uid, _) = c.call("thread/unsubscribe").await;
    c.reply(&uid, json!({"status": "unsubscribed"}));
    rig.driver.abort();
}

#[tokio::test]
async fn a_lost_connection_is_made_again_and_the_thread_followed() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    drop(c);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, p) = c.call("thread/resume").await;
    assert_eq!(p["threadId"], THREAD);
    // The turn ran on meanwhile.
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "active"));
    assert_eq!(rig.turn(), TurnState::Running);
    c.reply_text("t1", "still here");
    c.completed("t1");
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    rig.driver.abort();
}

#[tokio::test]
async fn a_lost_connection_isnt_made_again_in_another_directory_at_its_path() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    let id = lock(&rig.engine).session(SID).unwrap().launch.unwrap().id;
    std::fs::rename(&rig.repo, format!("{}-moved", rig.repo)).unwrap();
    std::fs::create_dir_all(&rig.repo).unwrap();
    drop(c);
    assert!(
        tokio::time::timeout(Duration::from_millis(1500), rig.conns.recv())
            .await
            .is_err(),
        "connected again in the other directory"
    );
    rig.until("let go of", |e| e.launch_held(&id) != Some("daemon"))
        .await;
    rig.driver.abort();
}

fn stop(rig: &Rig, generation: Option<i64>) -> CommandResult {
    rig.command(CommandOp::TurnStop {
        s: SID.into(),
        generation,
    })
}

/// A thread opened again after its connection was lost, found running a turn: the read of
/// its turns that follows, unanswered.
async fn reconnected_active(rig: &mut Rig) -> (Server, Value) {
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "active"));
    let (lid, _) = c.call("thread/turns/list").await;
    (c, lid)
}

#[tokio::test]
async fn a_resumed_thread_whose_connection_is_lost_during_its_turn_is_resumed_again_at_once() {
    let mut rig = Rig::new(Duration::from_secs(600));
    rig.launch_with("long job", None, true);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    c.check("idle").await;
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    c.turn("t1").await;
    rig.until("the turn runs", |e| {
        e.session(SID).is_some_and(|s| s.turn == TurnState::Running)
    })
    .await;
    drop(c);
    let (c, lid) = reconnected_active(&mut rig).await;
    assert!(c.skipped.iter().all(|m| m["method"] != "thread/read"));
    c.reply(
        &lid,
        json!({"data": [{"id": "t1", "status": "inProgress", "items": []}], "nextCursor": null}),
    );
    c.completed("t1");
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    rig.driver.abort();
}

#[tokio::test]
async fn a_turn_the_mac_began_while_the_connection_was_lost_is_a_turn_of_its_own() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    let old = lock(&rig.engine).session_turn_gen(SID);
    drop(c);
    // Meanwhile t1 ended, and the Mac began t9.
    let (mut c, lid) = reconnected_active(&mut rig).await;
    c.reply(
        &lid,
        json!({"data": [{"id": "t9", "status": "inProgress", "items": [{"type": "userMessage",
            "id": "u9", "clientId": "tui", "content": [{"type": "text", "text": "at the Mac"}]}]}],
            "nextCursor": null}),
    );
    rig.until("the Mac's turn shows", |e| e.session_turn_gen(SID) > old)
        .await;
    assert_eq!(rig.turn(), TurnState::Running);
    // A stop of the turn before reaches nothing.
    let r = stop(&rig, Some(old));
    assert!(!r.ok, "{r:?}");
    let r = stop(&rig, None);
    assert!(r.ok, "{r:?}");
    let (iid, ip) = c.call("turn/interrupt").await;
    assert_eq!(ip["turnId"], "t9");
    c.reply(&iid, json!({}));
    c.note(
        "turn/completed",
        json!({"threadId": THREAD, "turn": {"id": "t9", "status": "interrupted"}}),
    );
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    rig.driver.abort();
}

#[tokio::test]
async fn a_turn_that_ends_before_the_read_of_the_turns_comes_back_ends_after_it() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    drop(c);
    let before = lock(&rig.engine).session_turn_gen(SID);
    let (mut c, lid) = reconnected_active(&mut rig).await;
    // t1 ended while the connection was lost; the Mac's t9 ends before the read, which saw
    // it running, is answered. Its end is handled after the read: t9 is a turn of its own.
    c.completed("t9");
    c.reply(
        &lid,
        json!({"data": [{"id": "t9", "status": "inProgress", "items": []}], "nextCursor": null}),
    );
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    assert_eq!(lock(&rig.engine).session_turn_gen(SID), before + 1);
    assert!(rig.send("next").ok);
    let p = c.turn("t2").await;
    assert_eq!(p["input"][0]["text"], "next");
    rig.driver.abort();
}

#[tokio::test]
async fn a_read_that_finds_no_turn_running_ends_the_one_kept() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    drop(c);
    let (mut c, lid) = reconnected_active(&mut rig).await;
    c.reply(
        &lid,
        json!({"data": [{"id": "t1", "status": "completed", "items": []}], "nextCursor": null}),
    );
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    let before = lock(&rig.engine).session_turn_gen(SID);
    // Its completion, late, brings nothing back.
    c.completed("t1");
    assert!(rig.send("next").ok);
    let p = c.turn("t2").await;
    assert_eq!(p["input"][0]["text"], "next");
    rig.until("the turn runs", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    assert_eq!(lock(&rig.engine).session_turn_gen(SID), before + 1);
    rig.driver.abort();
}

#[tokio::test]
async fn a_stop_lost_with_the_connection_can_be_asked_again() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("long job", "t1").await;
    assert!(stop(&rig, None).ok);
    c.call("turn/interrupt").await;
    drop(c);
    rig.until("the stop failed", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    let (mut c, lid) = reconnected_active(&mut rig).await;
    c.reply(
        &lid,
        json!({"data": [{"id": "t1", "status": "inProgress", "items": []}], "nextCursor": null}),
    );
    let r = stop(&rig, None);
    assert!(r.ok, "{r:?}");
    let (iid, ip) = c.call("turn/interrupt").await;
    assert_eq!(ip["turnId"], "t1");
    c.reply(&iid, json!({}));
    rig.driver.abort();
}

#[tokio::test]
async fn a_stop_while_the_connection_is_lost_is_sent_on_the_next_one_to_the_same_turn() {
    for same in [true, false] {
        let mut rig = Rig::new(Duration::from_secs(600));
        let (c, _) = rig.running("long job", "t1").await;
        let old = lock(&rig.engine).session_turn_gen(SID);
        *rig.fake.refuse.lock().unwrap() = Some("not there".into());
        drop(c);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let r = stop(&rig, None);
        assert!(r.ok, "{r:?}");
        // One connection more is lost before the thread is open: the stop waits on.
        *rig.fake.refuse.lock().unwrap() = None;
        let mut c = rig.conn().await;
        c.call("initialize").await;
        assert_eq!(rig.turn(), TurnState::Stopping);
        drop(c);
        let (mut c, lid) = reconnected_active(&mut rig).await;
        assert_eq!(rig.turn(), TurnState::Stopping);
        assert!(!c.asked("turn/interrupt"));
        let (id, client) = if same {
            ("t1", Value::Null)
        } else {
            ("m9", json!("tui"))
        };
        let mut items = json!([]);
        if !same {
            items = json!([{"type": "userMessage", "id": "u9", "clientId": client,
                "content": [{"type": "text", "text": "at the Mac"}]}]);
        }
        c.reply(
            &lid,
            json!({"data": [{"id": id, "status": "inProgress", "items": items}], "nextCursor": null}),
        );
        if same {
            let (iid, ip) = c.call("turn/interrupt").await;
            assert_eq!(ip["turnId"], "t1");
            c.reply(&iid, json!({}));
            c.note(
                "turn/completed",
                json!({"threadId": THREAD, "turn": {"id": "t1", "status": "interrupted"}}),
            );
            rig.until("the turn ends", |e| {
                e.session(SID).unwrap().turn == TurnState::Idle
            })
            .await;
        } else {
            // The turn it was for is over, and the Mac's isn't stopped for it.
            rig.until("the Mac's turn shows", |e| e.session_turn_gen(SID) > old)
                .await;
            assert_eq!(rig.turn(), TurnState::Running);
            assert!(!c.answered(-1).await);
            assert!(!c.asked("turn/interrupt"));
        }
        rig.driver.abort();
    }
}

#[tokio::test]
async fn a_stop_while_the_connection_is_lost_for_good_is_told_to_have_failed() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("long job", "t1").await;
    let mut events = lock(&rig.engine).subscribe();
    drop(c);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(stop(&rig, None).ok);
    assert_eq!(rig.turn(), TurnState::Stopping);
    // The next connection can't be used: the run ends with it.
    let mut c = rig.conn().await;
    c.hello("0.170.0").await;
    rig.until("the turn isn't stopping any more", |e| {
        e.session(SID).unwrap().turn != TurnState::Stopping
    })
    .await;
    let told = notices(&drain(&mut events), "turn.stop_failed");
    assert_eq!(told.len(), 1, "{told:?}");
    rig.driver.abort();
}

#[tokio::test]
async fn a_turn_that_ends_before_its_start_is_answered_holds_up_nothing() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    assert!(rig.send("second").ok);
    c.check("idle").await;
    let (sid, p) = c.call("turn/start").await;
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "t2", "status": "inProgress"}}),
    );
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "t2", "item": {"type": "userMessage", "id": "u2",
            "clientId": p["clientUserMessageId"], "content": [{"type": "text", "text": "second"}]}}),
    );
    c.completed("t2");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    // The answer comes last.
    c.reply(
        &sid,
        json!({"turn": {"id": "t2", "status": "inProgress", "items": []}}),
    );
    assert!(rig.send("third").ok);
    let p = c.turn("t3").await;
    assert_eq!(p["input"][0]["text"], "third");
    rig.driver.abort();
}

#[tokio::test]
async fn a_thread_isnt_started_in_a_directory_put_at_the_path_while_codex_answered() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let id = rig.launch("first");
    let mut c = rig.conn().await;
    let (iid, _) = c.call("initialize").await;
    std::fs::rename(&rig.repo, format!("{}-moved", rig.repo)).unwrap();
    std::fs::create_dir_all(&rig.repo).unwrap();
    c.reply(
        &iid,
        json!({"userAgent": "codex_cli_rs/0.179.0 (Mac OS 26.1.0; arm64)"}),
    );
    rig.until("the launch failed", |e| {
        e.launch_info(&id).unwrap().state == LaunchState::Failed
    })
    .await;
    assert!(!c.answered(-1).await);
    assert!(c.skipped.iter().all(|m| m["method"] != "thread/start"));
    rig.driver.abort();
}

#[tokio::test]
async fn a_thread_started_in_a_directory_put_at_the_path_meanwhile_isnt_bound() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let id = rig.launch("first");
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (sid, _) = c.call("thread/start").await;
    std::fs::rename(&rig.repo, format!("{}-moved", rig.repo)).unwrap();
    std::fs::create_dir_all(&rig.repo).unwrap();
    c.reply(&sid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    rig.until("the launch failed", |e| {
        e.launch_info(&id).unwrap().state == LaunchState::Failed
    })
    .await;
    assert!(lock(&rig.engine).session(SID).is_none());
    rig.driver.abort();
}

#[tokio::test]
async fn after_a_restart_a_thread_no_turn_is_known_to_have_run_in_is_asked_for() {
    for ran in [false, true] {
        let (dir, root, repo, rollout, db) = lab_with_db();
        let keep = tempfile::tempdir().unwrap();
        let mut rig = Rig::with(
            keep,
            root.clone(),
            repo.clone(),
            rollout.clone(),
            Duration::from_secs(600),
            Some(&db),
        );
        let id = rig.launch("");
        let mut c = rig.conn().await;
        c.hello("0.179.0").await;
        // Codex names the rollout it will write with the first turn.
        let unwritten = root.join("codex/sessions/2026/12/15/rollout-unwritten.jsonl");
        c.started(&rig.repo.clone(), unwritten.to_str().unwrap())
            .await;
        rig.until("bound", |e| e.session(SID).is_some()).await;
        lock(&rig.engine).stop_owned_driver();
        let _ = tokio::time::timeout(WAIT, &mut rig.driver).await;
        drop(rig);
        let mut rig = Rig::with(
            tempfile::tempdir().unwrap(),
            root.clone(),
            repo.clone(),
            rollout.clone(),
            Duration::from_secs(600),
            Some(&db),
        );
        // Whether a turn ran (the Mac's, while denrei was down) is Codex's to say.
        let mut c = rig.conn().await;
        c.hello("0.179.0").await;
        let (rid, _) = c.call("thread/resume").await;
        if ran {
            c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
            tokio::time::sleep(Duration::from_millis(200)).await;
            let info = lock(&rig.engine).launch_info(&id).unwrap();
            assert_ne!(info.state, LaunchState::Ended);
            // Known to have run now, and open: the next restart opens it again, and a refusal
            // for no rollout fails that open alone.
            lock(&rig.engine).stop_owned_driver();
            let _ = tokio::time::timeout(WAIT, &mut rig.driver).await;
            drop(c);
            drop(rig);
            let mut rig = Rig::with(
                dir,
                root,
                repo,
                rollout,
                Duration::from_secs(600),
                Some(&db),
            );
            let mut c = rig.conn().await;
            c.hello("0.179.0").await;
            let (rid, _) = c.call("thread/resume").await;
            c.fail(&rid, &format!("no rollout found for thread id {THREAD}"));
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(lock(&rig.engine).session(SID).unwrap().rc);
            rig.driver.abort();
            continue;
        } else {
            c.fail(&rid, &format!("no rollout found for thread id {THREAD}"));
            rig.until("the launch ends", |e| {
                e.launch_info(&id).unwrap().state == LaunchState::Ended
            })
            .await;
            let info = lock(&rig.engine).launch_info(&id).unwrap();
            assert_eq!(
                info.reason.as_deref(),
                Some(Text::codex_thread_never_ran().english())
            );
            assert!(!lock(&rig.engine).session(SID).unwrap().rc);
        }
        rig.driver.abort();
    }
}

#[tokio::test]
async fn an_app_server_that_cant_be_reached_fails_the_launch() {
    let mut rig = Rig::new(Duration::from_secs(600));
    *rig.fake.refuse.lock().unwrap() = Some("codex: command not found".into());
    let id = rig.launch("go");
    rig.until("the launch fails", |e| {
        e.launch_info(&id).unwrap().state == LaunchState::Failed
    })
    .await;
    let reason = lock(&rig.engine).launch_info(&id).unwrap().reason.unwrap();
    assert!(reason.contains("command not found"), "{reason}");
    assert!(rig.conns.try_recv().is_err());
    rig.driver.abort();
}

#[tokio::test]
async fn ending_the_session_lets_the_thread_go_and_leaves_it_codexs() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, p) = rig.running("first", "t1").await;
    rig.runs("t1", p["clientUserMessageId"].clone());
    end(&rig);
    // The turn under way is interrupted, then the daemon unsubscribes.
    let (uid, _) = c.call("thread/unsubscribe").await;
    assert_eq!(rig.work().ended, ["t1"]);
    c.reply(&uid, json!({"status": "unsubscribed"}));
    rig.until("the session is off", |e| !e.session(SID).unwrap().rc)
        .await;
    assert!(c.skipped.iter().all(|m| m["method"] != "thread/archive"));
    rig.driver.abort();
}

#[tokio::test]
async fn after_a_daemon_restart_a_turn_under_way_is_followed_again() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let repo = root.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let history = root.join("codex/sessions/2026/12/15");
    std::fs::create_dir_all(&history).unwrap();
    let rollout = history.join(format!("rollout-2026-12-15T00-00-00-{THREAD}.jsonl"));
    std::fs::write(
        &rollout,
        format!(
            "{}\n",
            json!({"type": "session_meta", "payload": {"id": THREAD, "cwd": repo}})
        ),
    )
    .unwrap();
    std::fs::create_dir_all(root.join("home")).unwrap();
    let db = root.join("denrei.db");
    let keep = tempfile::tempdir().unwrap();
    let mut rig = Rig::with(
        keep,
        root.clone(),
        repo.clone(),
        rollout.clone(),
        Duration::from_secs(600),
        Some(&db),
    );
    let (_c, _) = rig.running("long job", "t1").await;
    // The daemon stops: the thread and its turn stay Codex's.
    lock(&rig.engine).stop_owned_driver();
    let _ = tokio::time::timeout(WAIT, &mut rig.driver).await;
    drop(rig);
    let mut rig = Rig::with(
        dir,
        root,
        repo,
        rollout,
        Duration::from_secs(600),
        Some(&db),
    );
    let before = lock(&rig.engine).session_turn_gen(SID);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "active"));
    let (lid, _) = c.call("thread/turns/list").await;
    // What comes before the read is answered waits for it.
    c.reply_text("t1", "finished");
    c.completed("t1");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(rig.turn(), TurnState::Running);
    c.reply(
        &lid,
        json!({"data": [{"id": "t1", "status": "inProgress", "items": []}], "nextCursor": null}),
    );
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    // It ended as the turn stored by its id, not as a turn of its own.
    assert_eq!(lock(&rig.engine).session_turn_gen(SID), before);
    rig.driver.abort();
}

fn decide(rig: &Rig, n: i64, decision: Decision) -> CommandResult {
    rig.command(CommandOp::ApprovalDecide {
        s: SID.into(),
        n,
        decision,
        reason: None,
        digest: None,
    })
}

fn resolutions(evs: &[EventBody]) -> Vec<denrei_proto::ApprovalResolution> {
    evs.iter()
        .filter_map(|b| match b {
            EventBody::ApprovalResolved { decision, .. } => Some(*decision),
            _ => None,
        })
        .collect()
}

fn prompt_states(evs: &[EventBody]) -> Vec<PromptState> {
    evs.iter()
        .filter_map(|b| match b {
            EventBody::PromptState { state, .. } => Some(*state),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn an_instruction_waits_for_a_turn_the_check_finds_running() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    assert!(rig.send("from the phone").ok);
    // The Mac started a turn the daemon hasn't heard of yet: nothing is sent into it.
    c.check("active").await;
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "m1", "status": "inProgress"}}),
    );
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "m1", "item": {"type": "userMessage", "id": "u1",
            "clientId": "tui-7", "content": [{"type": "text", "text": "typed at the Mac"}]}}),
    );
    rig.until("the Mac's turn shows", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    c.completed("m1");
    let p = c.turn("t2").await;
    assert_eq!(p["input"][0]["text"], "from the phone");
    let starts = c
        .skipped
        .iter()
        .filter(|m| m["method"] == "turn/start")
        .count();
    assert_eq!(starts, 0, "nothing was sent into the Mac's turn");
    rig.driver.abort();
}

#[tokio::test]
async fn a_turn_that_starts_before_codex_answers_is_the_macs_unless_the_answer_names_it() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    let mut events = lock(&rig.engine).subscribe();
    assert!(rig.send("from the phone").ok);
    c.check("idle").await;
    let (tid, p) = c.call("turn/start").await;
    // The Mac's turn starts between the check and the turn/start: Codex folds the
    // instruction into it.
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "m1", "status": "inProgress"}}),
    );
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "m1", "item": {"type": "userMessage", "id": "u1",
            "clientId": "tui-7", "content": [{"type": "text", "text": "typed at the Mac"}]}}),
    );
    c.reply(&tid, json!({"turn": {"id": "m1", "status": "inProgress"}}));
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "m1", "item": {"type": "userMessage", "id": "u2",
            "clientId": p["clientUserMessageId"], "content": [{"type": "text", "text": "from the phone"}]}}),
    );
    c.completed("m1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    let evs = drain(&mut events);
    // The Mac's prompt shows as the Mac's, and the instruction is delivered (into it).
    assert!(
        evs.iter().any(|b| matches!(
            b,
            EventBody::MessageUser { text, origin: denrei_proto::Origin::Pc, .. } if text == "typed at the Mac"
        )),
        "{evs:?}"
    );
    assert_eq!(prompt_states(&evs).last(), Some(&PromptState::Delivered));
    rig.driver.abort();
}

#[tokio::test]
async fn delivered_stays_delivered_after_the_turn() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    let mut events = lock(&rig.engine).subscribe();
    // A turn at the Mac after it says nothing of the instruction.
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "m1", "status": "inProgress"}}),
    );
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "m1", "item": {"type": "userMessage", "id": "u1",
            "content": [{"type": "text", "text": "typed at the Mac"}]}}),
    );
    rig.until("the turn runs", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    assert!(prompt_states(&drain(&mut events)).is_empty());
    rig.driver.abort();
}

#[tokio::test]
async fn the_sandbox_is_computed_never_taken_from_the_thread() {
    let mut rig = Rig::new(Duration::from_secs(600));
    // With no mode chosen, the thread's own extra writable places must be inside the
    // session's directory.
    for (roots, said) in [
        (json!(["/"]), "write anywhere"),
        (json!(["/Users"]), "outside its directory"),
    ] {
        let id = rig.launch("go");
        let mut c = rig.conn().await;
        c.hello("0.179.0").await;
        let (sid, _) = c.call("thread/start").await;
        let mut a = thread_answer(&rig.repo, &rig.rollout, "idle");
        a["sandbox"]["writableRoots"] = roots;
        c.reply(&sid, a);
        rig.until("the launch fails", |e| {
            e.launch_info(&id).unwrap().state == LaunchState::Failed
        })
        .await;
        let reason = lock(&rig.engine).launch_info(&id).unwrap().reason.unwrap();
        assert!(reason.contains(said), "{reason}");
    }
    let inside = format!("{}/out", rig.repo);
    rig.launch("go");
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (sid, _) = c.call("thread/start").await;
    let mut a = thread_answer(&rig.repo, &rig.rollout, "idle");
    a["sandbox"]["writableRoots"] = json!([inside]);
    a["sandbox"]["networkAccess"] = json!(true);
    c.reply(&sid, a);
    let p = c.turn("t1").await;
    assert_eq!(p["sandboxPolicy"]["writableRoots"], json!([inside]));
    assert_eq!(p["sandboxPolicy"]["networkAccess"], true);
    assert_eq!(p["approvalsReviewer"], "user");
    rig.driver.abort();
    // The folder the ChatGPT app gives a thread for what it draws, made or not; not a link there, nor
    // another place beside it.
    let mut rig = Rig::new(Duration::from_secs(600));
    let codex = lock(&rig.engine).launch_locations().codex;
    let day = codex.join("visualizations/2026/12/23");
    std::fs::create_dir_all(day.join(THREAD)).unwrap();
    let other = "01a2a503-5082-7712-a558-b4a1759c0622";
    std::os::unix::fs::symlink("/", day.join("01a2a4de-1d74-7bf2-9530-ee08aa6b5569")).unwrap();
    let at = |p: &str| day.join(p).to_str().unwrap().to_owned();
    for (root, ok) in [
        (at(THREAD), true),
        (at(other), true),
        (at("01a2a4de-1d74-7bf2-9530-ee08aa6b5569"), false),
        (at(""), false),
        (at("notes"), false),
        (at(&format!("{THREAD}/../../../../..")), false),
        (codex.to_str().unwrap().to_owned(), false),
    ] {
        assert_eq!(super::drawings(&root, &codex), ok, "{root}");
    }
    rig.launch("go");
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    let (sid, _) = c.call("thread/start").await;
    let mut a = thread_answer(&rig.repo, &rig.rollout, "idle");
    a["sandbox"]["writableRoots"] = json!([at(THREAD)]);
    c.reply(&sid, a);
    let p = c.turn("t1").await;
    assert_eq!(p["sandboxPolicy"]["writableRoots"], json!([at(THREAD)]));
    rig.driver.abort();
    // A mode the device chose: the workspace sandbox of the session's directory alone.
    let mut rig = Rig::new(Duration::from_secs(600));
    rig.launch_with("go", Some("manual"), false);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (sid, _) = c.call("thread/start").await;
    let mut a = thread_answer(&rig.repo, &rig.rollout, "idle");
    a["sandbox"]["writableRoots"] = json!(["/"]);
    a["approvalsReviewer"] = json!("auto_review");
    c.reply(&sid, a);
    let p = c.turn("t1").await;
    assert_eq!(p["sandboxPolicy"]["type"], "workspaceWrite");
    assert_eq!(p["sandboxPolicy"]["writableRoots"], json!([]));
    assert_eq!(p["approvalsReviewer"], "user");
    rig.driver.abort();
}

/// A turn that failed (a usage limit, no network) leaves its thread `systemError`, in which
/// nothing runs: the next instruction is sent as ever.
#[tokio::test]
async fn after_a_turn_that_failed_the_next_instruction_starts_one() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    c.note(
        "turn/completed",
        json!({"threadId": THREAD, "turn": {"id": "t1", "status": "failed",
            "error": {"message": "You've hit your usage limit."}}}),
    );
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    assert!(rig.send("again").ok);
    c.check("systemError").await;
    let (_, p) = c.call("turn/start").await;
    assert_eq!(p["input"][0]["text"], "again");
    rig.driver.abort();
    // Resumed from a device, too.
    let mut rig = Rig::new(Duration::from_secs(600));
    rig.launch_with("go on", None, true);
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    c.check("systemError").await;
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "systemError"));
    c.check("systemError").await;
    c.call("turn/start").await;
    rig.driver.abort();
}

/// Codex's answer that opened a thread, which runs with permission profile `id` and `sandbox`.
fn with_profile(mut answer: Value, id: &str, sandbox: Value) -> Value {
    answer["activePermissionProfile"] = json!({"id": id, "extends": ":workspace"});
    answer["sandbox"] = sandbox;
    answer
}

fn writes(roots: &[&str]) -> Value {
    json!({"type": "workspaceWrite", "writableRoots": roots, "networkAccess": false})
}

#[tokio::test]
async fn a_turn_keeps_the_permission_profile_the_user_starts_threads_with() {
    for mode in [None, Some("manual"), Some("auto")] {
        let mut rig = Rig::new(Duration::from_secs(600));
        rig.launch_with("go", mode, false);
        let mut c = rig.conn().await;
        c.hello("0.180.0").await;
        let (sid, p) = c.call("thread/start").await;
        assert!(p.get("permissions").is_none() && p.get("sandbox").is_none());
        let a = thread_answer(&rig.repo, &rig.rollout, "idle");
        c.reply(&sid, with_profile(a, "mine", writes(&[])));
        let p = c.turn("t1").await;
        // Codex takes one or the other, and a sandbox drops what the profile denies.
        assert_eq!(p["permissions"], "mine", "{mode:?}");
        assert!(p.get("sandboxPolicy").is_none(), "{mode:?}");
        assert_eq!(p["approvalPolicy"], "on-request");
        rig.driver.abort();
    }
    // One that writes outside the session's directory isn't kept, and isn't dropped for a
    // sandbox either.
    for mode in [None, Some("manual")] {
        let mut rig = Rig::new(Duration::from_secs(600));
        let id = rig.launch_with("go", mode, false);
        let mut c = rig.conn().await;
        c.hello("0.180.0").await;
        let (sid, _) = c.call("thread/start").await;
        let a = thread_answer(&rig.repo, &rig.rollout, "idle");
        c.reply(&sid, with_profile(a, "mine", writes(&["/Users"])));
        rig.until("the launch fails", |e| {
            e.launch_info(&id).unwrap().state == LaunchState::Failed
        })
        .await;
        let reason = lock(&rig.engine).launch_info(&id).unwrap().reason.unwrap();
        assert!(reason.contains("your Codex permission profile"), "{reason}");
        rig.driver.abort();
    }
}

#[tokio::test]
async fn a_thread_opened_again_has_the_users_own_profile_or_no_turn() {
    let full = json!({"type": "dangerFullAccess"});
    let read = json!({"type": "readOnly", "networkAccess": false});
    // What the configuration names, what the thread has, the mode chosen, and what the turn names.
    let cases = [
        (Some("mine"), Some("mine"), writes(&[]), None, Some("mine")),
        // A sandbox another client gave it, or full access: as a new thread, never as it is.
        (Some("mine"), None, writes(&[]), None, Some("mine")),
        (
            Some("mine"),
            Some(":workspace"),
            writes(&[]),
            Some("manual"),
            Some("mine"),
        ),
        (
            Some("mine"),
            Some(":danger-full-access"),
            full.clone(),
            Some("manual"),
            Some("mine"),
        ),
        (Some("mine"), Some(":danger-full-access"), full, None, None),
        // One that lets it do less than the profile does.
        (Some("mine"), None, read, None, None),
        // A profile that isn't the configuration's: what it denies would be lost.
        (
            Some("mine"),
            Some("other"),
            writes(&[]),
            Some("manual"),
            None,
        ),
        (None, Some("other"), writes(&[]), Some("manual"), None),
        (None, Some("other"), writes(&[]), None, None),
    ];
    for (own, active, sandbox, mode, named) in cases {
        let case = format!("{own:?} {active:?} {sandbox} {mode:?}");
        let mut rig = Rig::new(Duration::from_secs(600));
        let mut events = lock(&rig.engine).subscribe();
        rig.work().profile = own.map(str::to_owned);
        rig.launch_with("go", mode, true);
        let mut c = rig.conn().await;
        c.hello("0.180.0").await;
        c.check("idle").await;
        if let Some(own) = own {
            // A thread nothing keeps says what the profile lets a new one do.
            let (id, p) = c.call("thread/start").await;
            assert_eq!(p["ephemeral"], true);
            let mut a = thread_answer(&rig.repo, &rig.rollout, "idle");
            a["thread"] = json!({"id": "eph"});
            c.reply(&id, with_profile(a, own, writes(&[])));
            let (_, p) = c.call("thread/unsubscribe").await;
            assert_eq!(p["threadId"], "eph");
        }
        let (rid, p) = c.call("thread/resume").await;
        assert_eq!(p["threadId"], THREAD);
        let mut a = thread_answer(&rig.repo, &rig.rollout, "idle");
        a["sandbox"] = sandbox;
        if let Some(id) = active {
            a["activePermissionProfile"] = json!({"id": id, "extends": null});
        }
        c.reply(&rid, a);
        if let Some(named) = named {
            let p = c.turn("t1").await;
            assert_eq!(p["permissions"], named, "{case}");
            assert!(p.get("sandboxPolicy").is_none(), "{case}");
        } else {
            let end = Instant::now() + WAIT;
            let mut seen = Vec::new();
            while !prompt_states(&seen).contains(&PromptState::Discarded) {
                assert!(Instant::now() < end, "never dropped: {case}");
                tokio::time::sleep(Duration::from_millis(10)).await;
                seen.extend(drain(&mut events));
            }
            assert!(!c.asked("turn/start"), "{case}");
            if active == Some("other") {
                assert!(
                    format!("{seen:?}").contains("launch_permissions_unkept"),
                    "{case}: {seen:?}"
                );
            }
        }
        rig.driver.abort();
    }
}

#[tokio::test]
async fn an_allow_a_stop_overtook_is_withheld() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("deploy", "t1").await;
    let mut events = lock(&rig.engine).subscribe();
    c.ask(
        90,
        "item/commandExecution/requestApproval",
        json!({"threadId": THREAD, "turnId": "t1", "itemId": "c1", "command": "make deploy"}),
    );
    rig.until("the approval is shown", |e| {
        e.session(SID).unwrap().turn == TurnState::AwaitingApproval
    })
    .await;
    // The tap, then a stop, before the driver has answered Codex.
    {
        let mut e = lock(&rig.engine);
        let r = e.command(
            "phone",
            &cmd(CommandOp::ApprovalDecide {
                s: SID.into(),
                n: 1,
                decision: Decision::Allow,
                reason: None,
                digest: None,
            }),
        );
        assert!(r.ok, "{r:?}");
        let r = e.command(
            "phone",
            &cmd(CommandOp::TurnStop {
                s: SID.into(),
                generation: None,
            }),
        );
        assert!(r.ok, "{r:?}");
    }
    assert_eq!(c.answer(90).await, json!({"decision": "decline"}));
    // Recorded and shown as what Codex was sent: denied by the stop.
    assert_eq!(
        resolutions(&drain(&mut events)),
        [denrei_proto::ApprovalResolution::Deny]
    );
    rig.driver.abort();
}

#[tokio::test]
async fn an_answer_at_the_mac_that_came_first_corrects_the_devices() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("deploy", "t1").await;
    let mut events = lock(&rig.engine).subscribe();
    c.ask(
        90,
        "item/commandExecution/requestApproval",
        json!({"threadId": THREAD, "turnId": "t1", "itemId": "c1", "command": "make deploy"}),
    );
    rig.until("the approval is shown", |e| {
        e.session(SID).unwrap().turn == TurnState::AwaitingApproval
    })
    .await;
    assert!(decide(&rig, 1, Decision::Allow).ok);
    assert_eq!(c.answer(90).await, json!({"decision": "accept"}));
    // Resolved says nothing of whose answer counted; the item does: the Mac declined.
    c.note(
        "serverRequest/resolved",
        json!({"threadId": THREAD, "requestId": 90}),
    );
    c.note(
        "item/completed",
        json!({"threadId": THREAD, "turnId": "t1", "item": {"type": "commandExecution", "id": "c1",
            "command": "make deploy", "status": "declined"}}),
    );
    let want = [
        denrei_proto::ApprovalResolution::Allow,
        denrei_proto::ApprovalResolution::Pc,
    ];
    let end = Instant::now() + WAIT;
    let mut seen = Vec::new();
    while seen.len() < 2 && Instant::now() < end {
        seen.extend(resolutions(&drain(&mut events)));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(seen, want);
    rig.driver.abort();
}

#[tokio::test]
async fn a_question_is_declined_in_the_daemons_turn_and_left_in_the_macs() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("plan it", "t1").await;
    let q = json!([{"id": "q1", "header": "Scope", "question": "Which part?",
        "options": [{"label": "API", "description": ""}]}]);
    c.ask(
        95,
        "item/tool/requestUserInput",
        json!({"threadId": THREAD, "turnId": "t1", "itemId": "i1", "questions": q, "isBlocking": true}),
    );
    // Never an empty answer.
    let e = c.error(95).await;
    assert!(
        e["message"].as_str().unwrap().contains("next message"),
        "{e}"
    );
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "m1", "status": "inProgress"}}),
    );
    c.ask(
        96,
        "item/tool/requestUserInput",
        json!({"threadId": THREAD, "turnId": "m1", "itemId": "i2", "questions": q, "isBlocking": true}),
    );
    assert!(!c.answered(96).await);
    rig.driver.abort();
}

#[tokio::test]
async fn a_turn_start_codex_doesnt_answer_is_found_out_and_the_queue_goes_on() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let mut events = lock(&rig.engine).subscribe();
    rig.launch("first");
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let repo = rig.repo.clone();
    let rollout = rig.rollout.clone();
    c.started(&repo, &rollout).await;
    c.check("idle").await;
    c.call("turn/start").await;
    rig.until("bound", |e| e.session(SID).is_some()).await;
    assert!(rig.send("second").ok);
    // No answer, no turn: the thread is read, and it runs nothing.
    let (rid, _) = c.call("thread/read").await;
    c.reply(
        &rid,
        json!({"thread": {"id": THREAD, "status": {"type": "idle"}}}),
    );
    let p = c.turn("t2").await;
    assert_eq!(p["input"][0]["text"], "second");
    assert!(prompt_states(&drain(&mut events)).contains(&PromptState::Unknown));
    rig.driver.abort();
}

#[tokio::test]
async fn a_read_after_an_unanswered_start_that_comes_after_the_turn_ended_holds_up_nothing() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    assert!(rig.send("second").ok);
    c.check("idle").await;
    c.call("turn/start").await;
    // No answer: the thread is read. Before that read is answered, the turn the start
    // began runs and ends.
    let (rid, _) = c.call("thread/read").await;
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "t2", "status": "inProgress"}}),
    );
    c.completed("t2");
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    // The read, from while it ran, says a turn runs.
    c.reply(
        &rid,
        json!({"thread": {"id": THREAD, "status": {"type": "active"}}}),
    );
    // Nothing waits on a turn that is over: the next instruction goes.
    assert!(rig.send("third").ok);
    let p = c.turn("t3").await;
    assert_eq!(p["input"][0]["text"], "third");
    assert!(
        !c.skipped.iter().any(|m| m["method"] == "thread/turns/list"),
        "{:?}",
        c.skipped
    );
    rig.driver.abort();
}

#[tokio::test]
async fn a_read_that_runs_out_of_time_after_the_next_turn_began_holds_up_nothing() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    let id = lock(&rig.engine).session(SID).unwrap().launch.unwrap().id;
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    assert!(rig.send("second").ok);
    c.check("idle").await;
    let (_, p) = c.call("turn/start").await;
    assert!(rig.send("third").ok);
    // No answer: the thread is read, and that read is never answered. The turn the start
    // began runs and ends meanwhile, and the next one starts.
    c.call("thread/read").await;
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "t2", "status": "inProgress"}}),
    );
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "t2", "item": {"type": "userMessage", "id": "u2",
            "clientId": p["clientUserMessageId"], "content": [{"type": "text", "text": "second"}]}}),
    );
    c.completed("t2");
    let p = c.turn("t3").await;
    assert_eq!(p["input"][0]["text"], "third");
    rig.until("the turn runs", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    // The first read's time runs out: the turn under way stays followed.
    tokio::time::sleep(Duration::from_millis(2000)).await;
    assert_eq!(rig.turn(), TurnState::Running);
    assert_eq!(lock(&rig.engine).launch_held(&id), Some("daemon"));
    let r = rig.command(CommandOp::TurnStop {
        s: SID.into(),
        generation: None,
    });
    assert!(r.ok, "{r:?}");
    let (iid, ip) = c.call("turn/interrupt").await;
    assert_eq!(ip["turnId"], "t3");
    c.reply(&iid, json!({}));
    rig.driver.abort();
}

#[tokio::test]
async fn a_turn_followed_again_takes_its_id_from_its_items_and_can_be_stopped() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    drop(c);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "active"));
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "t1", "item": {"type": "commandExecution", "id": "c1",
            "command": "sleep 60", "status": "inProgress"}}),
    );
    rig.until("the tool shows", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let r = rig.command(CommandOp::TurnStop {
        s: SID.into(),
        generation: None,
    });
    assert!(r.ok, "{r:?}");
    let (_, p) = c.call("turn/interrupt").await;
    assert_eq!(p, json!({"threadId": THREAD, "turnId": "t1"}));
    rig.driver.abort();
}

#[tokio::test]
async fn a_launch_cancelled_as_it_connects_starts_no_thread() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let id = rig.launch("go");
    let mut c = rig.conn().await;
    let (iid, _) = c.call("initialize").await;
    let r = rig.command(CommandOp::SessionEnd {
        s: None,
        launch: Some(id.clone()),
    });
    assert!(r.ok, "{r:?}");
    assert_eq!(rig.launch_state(&id), LaunchState::Cancelled);
    // Codex answers at once, whether the driver has the close yet or not: the cancel the
    // engine took is what counts.
    c.reply(
        &iid,
        json!({"userAgent": "codex_cli_rs/0.179.0 (Mac OS 26.1.0; arm64)"}),
    );
    loop {
        match tokio::time::timeout(WAIT, c.rx.recv()).await {
            Ok(Some(text)) => {
                let m: Value = serde_json::from_str(&text).unwrap();
                assert_ne!(m["method"], "thread/start", "{m}");
            }
            Ok(None) => break,
            Err(_) => panic!("the connection stayed open"),
        }
    }
    assert_eq!(rig.launch_state(&id), LaunchState::Cancelled);
    rig.driver.abort();
}

#[tokio::test]
async fn a_turn_runs_in_the_sessions_directory_whatever_another_client_set() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    assert!(rig.send("next").ok);
    // A terminal at the Mac moved the thread elsewhere, with more to write to.
    c.check_thread(json!({"model": "gpt-mac", "reasoningEffort": "high", "environments": [
        {"environmentId": "local", "cwd": "/elsewhere", "runtimeWorkspaceRoots": ["/", "/elsewhere"]}]}))
        .await;
    let (_, p) = c.call("turn/start").await;
    assert_eq!(p["cwd"], rig.repo.as_str());
    assert_eq!(p["runtimeWorkspaceRoots"], json!([rig.repo]));
    assert_eq!(
        p["environments"],
        json!([{"environmentId": "local", "cwd": rig.repo, "runtimeWorkspaceRoots": [rig.repo]}])
    );
    // The thread's model and effort, as read, are named too.
    assert_eq!(
        (p["model"].as_str(), p["effort"].as_str()),
        (Some("gpt-mac"), Some("high"))
    );
    rig.driver.abort();
}

#[test]
fn a_file_change_is_shown_with_every_line_of_its_hunks() {
    let change = |kind: Value, diff: &str| json!({"type": "fileChange", "id": "p1", "changes": [{"path": "a.txt", "kind": kind, "diff": diff}]});
    let update = json!({"type": "update", "move_path": null});
    // Lines that look like file headers inside a hunk are part of the change.
    let diff = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,3 +1,3 @@ fn x\n--- old\n+++ new\n keep\n-x\n+y\n\\ No newline at end of file\n";
    assert_eq!(
        patch_of(&change(update.clone(), diff)).as_deref(),
        Some(
            "*** Begin Patch\n*** Update File: a.txt\n@@ -1,3 +1,3 @@ fn x\n--- old\n+++ new\n keep\n-x\n+y\n\\ No newline at end of file\n*** End Patch"
        )
    );
    let two = "@@ -1 +1 @@\n-a\n+b\n@@ -9,0 +10,1 @@\n++++ c\n";
    assert!(patch_of(&change(update.clone(), two)).is_some());
    assert_eq!(
        patch_of(&change(json!({"type": "add"}), "--- x\n+++ y\n")).as_deref(),
        Some("*** Begin Patch\n*** Add File: a.txt\n+--- x\n++++ y\n*** End Patch")
    );
    let moved = json!({"type": "update", "move_path": "b.txt"});
    assert!(patch_of(&change(moved, "")).is_some());
    // Anything in doubt isn't made into a patch.
    for (kind, diff) in [
        (update.clone(), "@@ -1,2 +1,2 @@\n-a\n+b\n"),
        (update.clone(), "@@ -1 +1 @@\n-a\n+b\n+c\n"),
        (update.clone(), "@@ -1 +1 @@\n-a\n+b\nstray\n"),
        (update.clone(), "@@ -1 +1 @@\n-a\n+b\n--- a/b.txt\n"),
        (update.clone(), "@@ -1 +1 @@\nx\n+b\n"),
        (update.clone(), "-a\n+b\n"),
        (update.clone(), ""),
        (json!({"type": "rename"}), ""),
        (json!(null), ""),
    ] {
        assert_eq!(
            patch_of(&change(kind.clone(), diff)),
            None,
            "{kind} {diff:?}"
        );
    }
    let forged = json!({"type": "fileChange", "changes": [{"path": "a.txt\n*** Delete File: b",
        "kind": {"type": "add"}, "diff": ""}]});
    assert_eq!(patch_of(&forged), None);
}

/// A turn whose `turn/start` Codex doesn't answer, started on the thread meanwhile, and a
/// request of it: what the read of the turn that runs, whose first message names `client`,
/// makes of them.
async fn a_turn_found_after_an_unanswered_start(client: Option<&str>) -> (Rig, Server) {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    assert!(rig.send("second").ok);
    c.check("idle").await;
    let (_, p) = c.call("turn/start").await;
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "t2", "status": "inProgress"}}),
    );
    c.ask(
        70,
        "item/commandExecution/requestApproval",
        json!({"threadId": THREAD, "turnId": "t2", "itemId": "c1", "command": "make"}),
    );
    c.ask(
        71,
        "mcpServer/elicitation/request",
        json!({"threadId": THREAD, "turnId": "t2", "message": "Sign in?"}),
    );
    // No answer: the thread is read, then the turn that runs.
    let (rid, _) = c.call("thread/read").await;
    c.reply(
        &rid,
        json!({"thread": {"id": THREAD, "status": {"type": "active"}}}),
    );
    let (lid, lp) = c.call("thread/turns/list").await;
    assert_eq!(
        (lp["limit"].as_i64(), lp["sortDirection"].as_str()),
        (Some(READ_TURNS as i64), Some("desc"))
    );
    let message = |client: Value| {
        json!([{"type": "userMessage", "id": "u1", "clientId": client,
            "content": [{"type": "text", "text": "a prompt"}]}])
    };
    let items = match client {
        Some("ours") => message(p["clientUserMessageId"].clone()),
        Some("none") => message(Value::Null),
        Some(other) => message(json!(other)),
        // No message of it listed yet.
        None => json!([]),
    };
    c.reply(
        &lid,
        json!({"data": [{"id": "t2", "status": "inProgress", "items": items}], "nextCursor": null}),
    );
    (rig, c)
}

#[tokio::test]
async fn a_turn_an_unanswered_start_began_is_told_and_its_requests_go_on() {
    for (client, declined) in [
        (Some("ours"), true),
        (Some("tui-7"), false),
        (Some("none"), false),
        (None, false),
    ] {
        let (rig, mut c) = a_turn_found_after_an_unanswered_start(client).await;
        let mut events = lock(&rig.engine).subscribe();
        // The approval reaches the device, whoever's turn it is.
        rig.until("the approval is shown", |e| e.session_approvals(SID) == 1)
            .await;
        // What can't be shown is declined in the daemon's turn only.
        assert_eq!(c.answered(71).await, declined, "{client:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
        let notes = notices(&drain(&mut events), "approval.unshown");
        let said = match client {
            Some("ours") => "so Denrei declined it",
            None => "may be the Mac's",
            _ => "answer it at the Mac",
        };
        assert!(
            notes.iter().any(|n| n.contains(said)),
            "{client:?}: {notes:?}"
        );
        let r = rig.command(CommandOp::TurnStop {
            s: SID.into(),
            generation: None,
        });
        assert!(r.ok, "{r:?}");
        if client.is_none() {
            // Whose it is isn't settled: its stop isn't sent, and the device is told. The
            // approval it would have denied stays open, still waiting for an answer.
            rig.until("the stop failed", |e| {
                e.session(SID).unwrap().turn == TurnState::AwaitingApproval
            })
            .await;
            assert!(!notices(&drain(&mut events), "turn.stop_failed").is_empty());
            assert_eq!(lock(&rig.engine).session_approvals(SID), 1);
            assert!(!c.answered(70).await);
            assert!(c.skipped.iter().all(|m| m["method"] != "turn/interrupt"));
            // Its first message comes, after its start on this connection: the Mac opened
            // it. It shows again as the Mac's, under a generation of its own, which can be
            // stopped.
            let old = lock(&rig.engine).session_turn_gen(SID);
            c.note(
                "item/started",
                json!({"threadId": THREAD, "turnId": "t2", "item": {"type": "userMessage",
                    "id": "u2", "clientId": "tui-7", "content": [{"type": "text", "text": "hi"}]}}),
            );
            rig.until("the Mac's turn shows", |e| e.session_turn_gen(SID) > old)
                .await;
            let r = stop(&rig, Some(old));
            assert!(!r.ok, "{r:?}");
            let r = stop(&rig, None);
            assert!(r.ok, "{r:?}");
        }
        // The turn, settled, can be stopped.
        let (_, p) = c.call("turn/interrupt").await;
        assert_eq!(p, json!({"threadId": THREAD, "turnId": "t2"}));
        rig.driver.abort();
    }
}

#[tokio::test]
async fn a_turn_followed_again_keeps_its_id_until_the_read_names_another() {
    for other in [false, true] {
        let mut rig = Rig::new(Duration::from_secs(600));
        let (c, _) = rig.running("first", "t1").await;
        drop(c);
        let mut c = rig.conn().await;
        c.hello("0.179.0").await;
        let (rid, _) = c.call("thread/resume").await;
        c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "active"));
        let (lid, _) = c.call("thread/turns/list").await;
        let turn = if other {
            // Another turn runs now (the Mac's): it is followed instead, once its message
            // settles whose it is.
            c.reply(
                &lid,
                json!({"data": [{"id": "m5", "status": "inProgress", "items": []}], "nextCursor": null}),
            );
            c.note(
                "item/started",
                json!({"threadId": THREAD, "turnId": "m5", "item": {"type": "userMessage",
                    "id": "u5", "clientId": "tui", "content": [{"type": "text", "text": "hi"}]}}),
            );
            c.opening("m5", &[json!("tui")]).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            "m5"
        } else {
            // Stop has its target before the read is answered.
            "t1"
        };
        let r = rig.command(CommandOp::TurnStop {
            s: SID.into(),
            generation: None,
        });
        assert!(r.ok, "{r:?}");
        let (_, p) = c.call("turn/interrupt").await;
        assert_eq!(p, json!({"threadId": THREAD, "turnId": turn}));
        rig.driver.abort();
    }
}

#[tokio::test]
async fn a_turn_the_answer_names_whose_first_message_names_no_client_is_the_macs() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    assert!(rig.send("from the phone").ok);
    c.check("idle").await;
    let (tid, _) = c.call("turn/start").await;
    // A turn starts before the answer, and its first message names no client: the Mac's,
    // which the instruction was folded into (Codex answers with its id).
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "m1", "status": "inProgress"}}),
    );
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "m1", "item": {"type": "userMessage", "id": "u1",
            "content": [{"type": "text", "text": "typed somewhere"}]}}),
    );
    c.reply(&tid, json!({"turn": {"id": "m1", "status": "inProgress"}}));
    let mut events = lock(&rig.engine).subscribe();
    c.ask(
        80,
        "item/tool/requestUserInput",
        json!({"threadId": THREAD, "turnId": "m1", "itemId": "q1",
            "questions": [{"id": "a", "question": "Which one?", "options": [{"label": "A"}]}]}),
    );
    c.ask(
        81,
        "mcpServer/elicitation/request",
        json!({"threadId": THREAD, "turnId": "m1", "message": "Sign in?"}),
    );
    c.ask(
        82,
        "item/commandExecution/requestApproval",
        json!({"threadId": THREAD, "turnId": "m1", "itemId": "c1", "command": "make"}),
    );
    rig.until("the approval is shown", |e| e.session_approvals(SID) == 1)
        .await;
    // Nothing is answered for the Mac; the devices are told.
    assert!(!c.answered(80).await);
    assert!(!c.answered(81).await);
    let evs = drain(&mut events);
    let notes = notices(&evs, "approval.unshown");
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("answer it at the Mac"), "{notes:?}");
    assert!(
        evs.iter().any(|b| matches!(
            b,
            EventBody::MessageUser { text, origin: denrei_proto::Origin::Pc, .. } if text == "typed somewhere"
        )),
        "{evs:?}"
    );
    // And the turn can be stopped.
    let r = rig.command(CommandOp::TurnStop {
        s: SID.into(),
        generation: None,
    });
    assert!(r.ok, "{r:?}");
    let (_, p) = c.call("turn/interrupt").await;
    assert_eq!(p["turnId"], "m1");
    rig.driver.abort();
}

#[tokio::test]
async fn a_read_answered_late_tells_nothing_of_a_later_offer() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    assert!(rig.send("next").ok);
    let (late, _) = c.call("thread/read").await;
    // A turn at the Mac starts and ends while the read is unanswered.
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "m1", "status": "inProgress"}}),
    );
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "m1", "item": {"type": "userMessage", "id": "u1",
            "content": [{"type": "text", "text": "typed at the Mac"}]}}),
    );
    c.completed("m1");
    rig.until("the Mac's turn ended", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    // Its answer, from while the Mac's turn ran, comes last: it is past.
    c.reply(
        &late,
        json!({"thread": {"id": THREAD, "status": {"type": "active"}}}),
    );
    loop {
        let m = c.read().await;
        if m["method"] == "turn/start" {
            assert_eq!(m["params"]["input"][0]["text"], "next");
            break;
        }
        if m["method"] == "thread/read" {
            c.reply(
                &m["id"],
                json!({"thread": {"id": THREAD, "status": {"type": "idle"}}}),
            );
        }
    }
    rig.driver.abort();
}

#[tokio::test]
async fn a_read_a_later_offer_took_over_from_may_go_unanswered() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    let id = lock(&rig.engine).session(SID).unwrap().launch.unwrap().id;
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    assert!(rig.send("next").ok);
    // Never answered.
    c.call("thread/read").await;
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "m1", "status": "inProgress"}}),
    );
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "m1", "item": {"type": "userMessage", "id": "u1",
            "content": [{"type": "text", "text": "typed at the Mac"}]}}),
    );
    c.completed("m1");
    // The instruction is offered again once the Mac's turn is over, and goes.
    let p = c.turn("t2").await;
    assert_eq!(p["input"][0]["text"], "next");
    // The first read's time runs out: the thread stays followed.
    tokio::time::sleep(Duration::from_millis(2000)).await;
    assert_eq!(rig.turn(), TurnState::Running);
    assert_eq!(lock(&rig.engine).launch_held(&id), Some("daemon"));
    c.completed("t2");
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    rig.driver.abort();
}

#[tokio::test]
async fn an_instruction_isnt_sent_once_the_directory_changed() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    // The project is moved, and a link left at its path.
    let moved = format!("{}-moved", rig.repo);
    std::fs::rename(&rig.repo, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &rig.repo).unwrap();
    let mut events = lock(&rig.engine).subscribe();
    assert!(rig.send("next").ok);
    c.check("idle").await;
    let states = discarded(&mut events).await;
    assert_eq!(states.last(), Some(&PromptState::Discarded));
    assert!(!c.answered(-1).await);
    assert!(
        !c.skipped.iter().any(|m| m["method"] == "turn/start"),
        "{:?}",
        c.skipped
    );
    rig.driver.abort();
}

#[tokio::test]
async fn a_thread_let_go_of_isnt_opened_again_in_another_directory_at_its_path() {
    let mut rig = Rig::new(Duration::from_millis(200));
    let (mut c, _) = rig.running("first", "t1").await;
    let id = lock(&rig.engine).session(SID).unwrap().launch.unwrap().id;
    c.completed("t1");
    let (uid, _) = c.call("thread/unsubscribe").await;
    c.reply(&uid, json!({"status": "unsubscribed"}));
    rig.until("released", |e| e.launch_held(&id) == Some("released"))
        .await;
    // While no run has the thread, another real directory takes the project's path.
    std::fs::rename(&rig.repo, format!("{}-moved", rig.repo)).unwrap();
    std::fs::create_dir_all(format!("{}/.git", rig.repo)).unwrap();
    let mut events = lock(&rig.engine).subscribe();
    assert!(rig.send("again").ok);
    let states = discarded(&mut events).await;
    assert_eq!(states.last(), Some(&PromptState::Discarded));
    assert!(
        tokio::time::timeout(Duration::from_millis(300), rig.conns.recv())
            .await
            .is_err(),
        "the thread was opened in the other directory"
    );
    rig.driver.abort();
}

/// A lab with a database, for a restart: its directory, root, repository, rollout and
/// database.
fn lab_with_db() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let repo = root.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let history = root.join("codex/sessions/2026/12/15");
    std::fs::create_dir_all(&history).unwrap();
    let rollout = history.join(format!("rollout-2026-12-15T00-00-00-{THREAD}.jsonl"));
    std::fs::write(
        &rollout,
        format!(
            "{}\n",
            json!({"type": "session_meta", "payload": {"id": THREAD, "cwd": repo}})
        ),
    )
    .unwrap();
    std::fs::create_dir_all(root.join("home")).unwrap();
    let db = root.join("denrei.db");
    (dir, root, repo, rollout, db)
}

#[tokio::test]
async fn after_a_restart_a_resumed_threads_turn_is_followed_and_can_be_stopped() {
    let (dir, root, repo, rollout, db) = lab_with_db();
    let keep = tempfile::tempdir().unwrap();
    let mut rig = Rig::with(
        keep,
        root.clone(),
        repo.clone(),
        rollout.clone(),
        Duration::from_secs(600),
        Some(&db),
    );
    rig.launch_with("long job", None, true);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    c.check("idle").await;
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    let started = c.turn("t1").await;
    rig.until("the turn runs", |e| {
        e.session(SID).is_some_and(|s| s.turn == TurnState::Running)
    })
    .await;
    lock(&rig.engine).stop_owned_driver();
    let _ = tokio::time::timeout(WAIT, &mut rig.driver).await;
    drop(rig);
    let mut rig = Rig::with(
        dir,
        root,
        repo,
        rollout,
        Duration::from_secs(600),
        Some(&db),
    );
    // Opened before: resumed at once, its turn followed.
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, _) = c.call("thread/resume").await;
    assert!(c.skipped.iter().all(|m| m["method"] != "thread/read"));
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "active"));
    assert_eq!(rig.turn(), TurnState::Running);
    let (lid, _) = c.call("thread/turns/list").await;
    // The message that opened it, as Codex lists it, settles that it is the instruction's.
    c.reply(
        &lid,
        json!({"data": [{"id": "t1", "status": "inProgress", "items": [{"type": "userMessage",
            "id": "u1", "clientId": started["clientUserMessageId"],
            "content": [{"type": "text", "text": "long job"}]}]}], "nextCursor": null}),
    );
    let r = rig.command(CommandOp::TurnStop {
        s: SID.into(),
        generation: None,
    });
    assert!(r.ok, "{r:?}");
    let (id, p) = c.call("turn/interrupt").await;
    assert_eq!(p, json!({"threadId": THREAD, "turnId": "t1"}));
    c.reply(&id, json!({}));
    c.note(
        "turn/completed",
        json!({"threadId": THREAD, "turn": {"id": "t1", "status": "interrupted"}}),
    );
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    rig.driver.abort();
}

#[tokio::test]
async fn after_a_restart_a_thread_isnt_followed_in_another_directory_at_its_path() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let repo = root.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let history = root.join("codex/sessions/2026/12/15");
    std::fs::create_dir_all(&history).unwrap();
    let rollout = history.join(format!("rollout-2026-12-15T00-00-00-{THREAD}.jsonl"));
    std::fs::write(
        &rollout,
        format!(
            "{}\n",
            json!({"type": "session_meta", "payload": {"id": THREAD, "cwd": repo}})
        ),
    )
    .unwrap();
    std::fs::create_dir_all(root.join("home")).unwrap();
    let db = root.join("denrei.db");
    let keep = tempfile::tempdir().unwrap();
    let mut rig = Rig::with(
        keep,
        root.clone(),
        repo.clone(),
        rollout.clone(),
        Duration::from_secs(600),
        Some(&db),
    );
    let (_c, _) = rig.running("long job", "t1").await;
    lock(&rig.engine).stop_owned_driver();
    let _ = tokio::time::timeout(WAIT, &mut rig.driver).await;
    drop(rig);
    // While the daemon is stopped, another real directory takes the project's path.
    std::fs::rename(&repo, root.join("repo-moved")).unwrap();
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let mut rig = Rig::with(
        dir,
        root,
        repo,
        rollout,
        Duration::from_secs(600),
        Some(&db),
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(500), rig.conns.recv())
            .await
            .is_err(),
        "the thread was followed in the other directory"
    );
    rig.driver.abort();
}

/// Makes the lab's repository one of Git's, with a commit to make worktrees of.
fn git_repo(repo: &str) {
    std::fs::remove_dir_all(format!("{repo}/.git")).unwrap();
    for args in [
        &["init", "-q"][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "--no-verify",
            "-m",
            "first",
        ][..],
    ] {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }
}

#[tokio::test]
async fn a_worktree_is_made_of_the_directory_the_launch_read() {
    let mut rig = Rig::new(Duration::from_secs(600));
    git_repo(&rig.repo);
    let id = rig.launch_worktree("in a worktree", || {});
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (sid, p) = c.call("thread/start").await;
    let cwd = p["cwd"].as_str().unwrap().to_owned();
    assert!(cwd.contains(&format!("/worktrees/{id}/")), "{cwd}");
    let rollout = rig.rollout.clone();
    c.reply(&sid, thread_answer(&cwd, &rollout, "idle"));
    c.check("idle").await;
    let (_, p) = c.call("turn/start").await;
    assert_eq!(p["cwd"], json!(cwd));
    rig.driver.abort();
}

#[tokio::test]
async fn a_worktree_isnt_made_of_another_directory_put_at_the_path() {
    let mut rig = Rig::new(Duration::from_secs(600));
    git_repo(&rig.repo);
    let repo = rig.repo.clone();
    let id = rig.launch_worktree("in a worktree", || {
        // After `launch.start` read the directory: another repository takes its path.
        std::fs::rename(&repo, format!("{repo}-moved")).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        git_repo_new(&repo);
    });
    rig.until("the launch failed", |e| {
        e.launch_info(&id).unwrap().state == LaunchState::Failed
    })
    .await;
    assert!(
        tokio::time::timeout(Duration::from_millis(300), rig.conns.recv())
            .await
            .is_err()
    );
    let worktrees = std::path::Path::new(&rig.repo)
        .parent()
        .unwrap()
        .join(format!("codex/worktrees/{id}"));
    assert!(
        std::fs::read_dir(&worktrees).map_or(true, |mut d| d.next().is_none()),
        "a worktree was made"
    );
    rig.driver.abort();
}

#[tokio::test]
async fn a_launch_cancelled_as_its_worktree_is_made_ends_git() {
    let mut rig = Rig::new(Duration::from_secs(600));
    git_repo(&rig.repo);
    let pid = format!("{}/.git/hook-pid", rig.repo);
    let hook = format!("{}/.git/hooks/post-checkout", rig.repo);
    std::fs::create_dir_all(format!("{}/.git/hooks", rig.repo)).unwrap();
    let script = format!("#!/bin/sh\necho $$ > '{pid}.new'; mv '{pid}.new' '{pid}'; sleep 600\n");
    std::fs::write(&hook, script).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let id = rig.launch_worktree("in a worktree", || {});
    let read = || std::fs::read_to_string(&pid).ok();
    rig.until("the hook runs", |_| read().is_some()).await;
    let hook: u32 = read().unwrap().trim().parse().unwrap();
    let r = rig.command(CommandOp::SessionEnd {
        s: None,
        launch: Some(id.clone()),
    });
    assert!(r.ok, "{r:?}");
    let own = std::path::Path::new(&rig.repo)
        .parent()
        .unwrap()
        .join(format!("codex/worktrees/{id}"));
    rig.until("git and what it made are gone", |_| {
        crate::launch::proc_start(hook).is_none() && !own.exists()
    })
    .await;
    assert!(rig.conns.try_recv().is_err());
    rig.driver.abort();
}

/// A new repository of Git's at `repo`, with a commit.
fn git_repo_new(repo: &str) {
    std::fs::create_dir_all(format!("{repo}/.git")).unwrap();
    git_repo(repo);
}

#[tokio::test]
async fn compact_isnt_sent_without_the_threads_settings_reported() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    let mut events = lock(&rig.engine).subscribe();
    let r = rig.command(CommandOp::SessionCommand {
        s: SID.into(),
        name: "compact".into(),
        args: None,
    });
    assert!(r.ok, "{r:?}");
    c.check("idle").await;
    let (id, _) = c.call("thread/settings/update").await;
    c.reply(&id, json!({}));
    c.check_thread(verified(&rig.repo)).await;
    let states = discarded(&mut events).await;
    assert_eq!(states.last(), Some(&PromptState::Discarded));
    assert!(!c.answered(-1).await);
    assert!(
        !c.skipped
            .iter()
            .any(|m| m["method"] == "thread/compact/start")
    );
    rig.driver.abort();
}

#[tokio::test]
async fn a_thread_no_turn_ran_in_ends_its_launch_once_codex_cant_open_it() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let id = rig.launch("");
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let repo = rig.repo.clone();
    let rollout = rig.rollout.clone();
    c.started(&repo, &rollout).await;
    rig.until("bound", |e| e.session(SID).is_some()).await;
    drop(c);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, _) = c.call("thread/resume").await;
    c.fail(&rid, &format!("no rollout found for thread id {THREAD}"));
    rig.until("ended", |e| {
        e.launch_info(&id)
            .is_some_and(|l| l.state == LaunchState::Ended)
    })
    .await;
    let l = lock(&rig.engine).launch_info(&id).unwrap();
    assert!(
        l.reason
            .as_deref()
            .is_some_and(|r| r.contains("no turn yet")),
        "{l:?}"
    );
    // Nothing starts it again.
    assert!(!rig.send("again").ok);
    rig.driver.abort();
}

#[test]
fn versions_and_settings_are_checked() {
    assert!(version_ok("0.179.0") && version_ok("0.180.1") && version_ok("1.0.0"));
    assert!(!version_ok("0.178.9"));
    assert_eq!(
        version_of("codex_cli_rs/0.179.0 (Mac OS 26.1.0; arm64) Apple_Terminal/466").as_deref(),
        Some("0.179.0")
    );
    assert_eq!(normal("/a/./b/../c/").as_deref(), Some("/a/c"));
    assert_eq!(normal("/.."), None);
    assert_eq!(normal("a/b"), None);
    assert_eq!(inside("/r/repo/out", "/r/repo"), Some(true));
    assert_eq!(inside("/r/repo", "/r/repo"), Some(true));
    assert_eq!(inside("/r/repo2", "/r/repo"), Some(false));
    assert_eq!(inside("/r/repo/../x", "/r/repo"), Some(false));
    assert_eq!(inside("/", "/r/repo"), Some(false));
    // Nothing is bounded by `/`.
    assert_eq!(inside("/etc", "/"), Some(false));
}

#[test]
fn a_command_that_failed_or_exited_non_zero_is_not_shown_as_succeeded() {
    let item = |status: &str, code: Value| {
        json!({"type": "commandExecution", "command": "touch /etc/x", "status": status,
               "exitCode": code, "aggregatedOutput": "Operation not permitted\n"})
    };
    let ok = |status: &str, code: Value| {
        crate::diff::tool_ok("Bash", &tool_response("Bash", &item(status, code)))
    };
    assert!(ok("completed", json!(0)));
    assert!(ok("completed", Value::Null));
    assert!(!ok("completed", json!(1)));
    assert!(!ok("failed", json!(1)));
    assert!(!ok("failed", Value::Null));
    assert!(!ok("declined", Value::Null));
    // The output is still shown.
    let r = tool_response("Bash", &item("failed", json!(1)));
    assert_eq!(
        crate::diff::tool_excerpt("Bash", &r).as_deref(),
        Some("Operation not permitted")
    );
}

#[tokio::test]
async fn compact_isnt_sent_when_the_thread_works_in_other_environments() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    let other = tempfile::tempdir().unwrap();
    let other = other.path().canonicalize().unwrap();
    let other = other.to_str().unwrap().to_owned();
    for change in [
        "id",
        "no roots",
        "another root",
        "another environment",
        "reported",
    ] {
        let mut events = lock(&rig.engine).subscribe();
        let r = rig.command(CommandOp::SessionCommand {
            s: SID.into(),
            name: "compact".into(),
            args: None,
        });
        assert!(r.ok, "{r:?}");
        c.check("idle").await;
        let (id, p) = c.call("thread/settings/update").await;
        let mut reported = reported(&p);
        let mut read = verified(&rig.repo);
        let env =
            json!({"environmentId": "local", "cwd": rig.repo, "runtimeWorkspaceRoots": [rig.repo]});
        match change {
            "id" => read["environments"][0]["environmentId"] = json!("remote"),
            "no roots" => {
                read["environments"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("runtimeWorkspaceRoots");
            }
            "another root" => {
                read["environments"][0]["runtimeWorkspaceRoots"] = json!([rig.repo, other]);
            }
            "another environment" => {
                read["environments"] = json!([env, {"environmentId": "other", "cwd": other,
                    "runtimeWorkspaceRoots": [other]}]);
            }
            _ => reported["environments"][0]["environmentId"] = json!("remote"),
        }
        c.note(
            "thread/settings/updated",
            json!({"threadId": THREAD, "threadSettings": reported}),
        );
        c.reply(&id, json!({}));
        c.check_thread(read).await;
        let states = discarded(&mut events).await;
        assert_eq!(states.last(), Some(&PromptState::Discarded), "{change}");
        assert!(!c.answered(-1).await);
        assert!(
            !c.skipped
                .iter()
                .any(|m| m["method"] == "thread/compact/start"),
            "{change}: {:?}",
            c.skipped
        );
        c.skipped.clear();
    }
    rig.driver.abort();
}

#[tokio::test]
async fn a_thread_opened_in_another_directory_than_the_one_checked_isnt_followed() {
    for start in [false, true] {
        let mut rig = Rig::new(Duration::from_secs(600));
        let other = tempfile::tempdir().unwrap();
        let other = other.path().canonicalize().unwrap();
        let other = other.to_str().unwrap().to_owned();
        let mut events = lock(&rig.engine).subscribe();
        let id = rig.launch_with("first", None, !start);
        let mut c = rig.conn().await;
        c.hello("0.179.0").await;
        if start {
            // Codex reports the thread's own directory elsewhere.
            let (sid, _) = c.call("thread/start").await;
            let mut a = thread_answer(&rig.repo, &rig.rollout, "idle");
            a["thread"]["cwd"] = json!(other);
            c.reply(&sid, a);
        } else {
            c.check("idle").await;
            let (rid, _) = c.call("thread/resume").await;
            c.reply(&rid, thread_answer(&other, &rig.rollout, "idle"));
        }
        if start {
            rig.until("the launch failed", |e| {
                e.launch_info(&id).unwrap().state == LaunchState::Failed
            })
            .await;
            let info = lock(&rig.engine).launch_info(&id).unwrap();
            assert!(
                info.reason.as_deref().unwrap_or("").contains("directory"),
                "{info:?}"
            );
            assert!(lock(&rig.engine).session(SID).is_none());
        } else {
            // The instruction is dropped, with why.
            let states = discarded(&mut events).await;
            assert_eq!(states.last(), Some(&PromptState::Discarded));
        }
        assert!(!c.answered(-1).await);
        assert!(c.skipped.iter().all(|m| m["method"] != "turn/start"));
        rig.driver.abort();
    }
}

#[tokio::test]
async fn a_request_of_the_turn_the_read_finds_waits_for_it_and_is_shown() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    let old = lock(&rig.engine).session_turn_gen(SID);
    drop(c);
    let (mut c, lid) = reconnected_active(&mut rig).await;
    // t1 ended while the connection was lost; the Mac's t9 asks before the read is answered.
    c.ask(
        70,
        "item/commandExecution/requestApproval",
        json!({"threadId": THREAD, "turnId": "t9", "itemId": "c9", "command": "make"}),
    );
    c.reply(
        &lid,
        json!({"data": [{"id": "t9", "status": "inProgress", "items": [{"type": "userMessage",
            "id": "u9", "clientId": "tui", "content": [{"type": "text", "text": "at the Mac"}]}]}],
            "nextCursor": null}),
    );
    rig.until("the approval is shown", |e| {
        e.session(SID).unwrap().turn == TurnState::AwaitingApproval
    })
    .await;
    assert_eq!(lock(&rig.engine).session_turn_gen(SID), old + 1);
    let r = decide(&rig, 1, Decision::Allow);
    assert!(r.ok, "{r:?}");
    assert_eq!(c.answer(70).await, json!({"decision": "accept"}));
    rig.driver.abort();
}

#[tokio::test]
async fn word_of_a_turn_the_read_found_over_brings_nothing_back() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    drop(c);
    let (mut c, lid) = reconnected_active(&mut rig).await;
    // The Mac's t9 ran and ended while the connection was lost; its word comes after.
    c.reply(
        &lid,
        json!({"data": [{"id": "t9", "status": "completed", "items": []}], "nextCursor": null}),
    );
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    let before = lock(&rig.engine).session_turn_gen(SID);
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "t9", "status": "inProgress"}}),
    );
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "t9", "item": {"type": "userMessage", "id": "u9",
            "clientId": "tui", "content": [{"type": "text", "text": "at the Mac"}]}}),
    );
    c.ask(
        71,
        "item/commandExecution/requestApproval",
        json!({"threadId": THREAD, "turnId": "t9", "itemId": "c9", "command": "make"}),
    );
    c.completed("t9");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(rig.turn(), TurnState::Idle);
    assert_eq!(lock(&rig.engine).session_turn_gen(SID), before);
    // The queue goes on.
    assert!(rig.send("next").ok);
    let p = c.turn("t2").await;
    assert_eq!(p["input"][0]["text"], "next");
    rig.until("the turn runs", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    assert_eq!(lock(&rig.engine).session_turn_gen(SID), before + 1);
    rig.driver.abort();
}

#[tokio::test]
async fn a_late_answer_for_a_turn_over_doesnt_tell_whose_the_next_is() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    assert!(rig.send("second").ok);
    c.check("idle").await;
    let (sid, p) = c.call("turn/start").await;
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "t2", "status": "inProgress"}}),
    );
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "t2", "item": {"type": "userMessage", "id": "u2",
            "clientId": p["clientUserMessageId"], "content": [{"type": "text", "text": "second"}]}}),
    );
    c.completed("t2");
    // The Mac's m3 starts before the answer for t2 comes; the answer tells nothing of it.
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "m3", "status": "inProgress"}}),
    );
    c.reply(
        &sid,
        json!({"turn": {"id": "t2", "status": "inProgress", "items": []}}),
    );
    c.ask(
        72,
        "item/commandExecution/requestApproval",
        json!({"threadId": THREAD, "turnId": "m3", "itemId": "c3", "command": "make"}),
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_ne!(rig.turn(), TurnState::AwaitingApproval);
    // Its own first message does.
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "m3", "item": {"type": "userMessage", "id": "u3",
            "clientId": "tui", "content": [{"type": "text", "text": "at the Mac"}]}}),
    );
    rig.until("the approval is shown", |e| {
        e.session(SID).unwrap().turn == TurnState::AwaitingApproval
    })
    .await;
    rig.driver.abort();
}

#[tokio::test]
async fn a_stop_of_a_turn_not_named_yet_waits_for_the_read_of_the_turns() {
    for ours in [true, false] {
        let mut rig = Rig::new(Duration::from_secs(600));
        let (mut c, _) = rig.running("first", "t1").await;
        c.completed("t1");
        rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
            .await;
        assert!(rig.send("second").ok);
        c.check("idle").await;
        let (_, p) = c.call("turn/start").await;
        let client = p["clientUserMessageId"].clone();
        rig.until("the turn runs", |e| {
            e.session(SID).unwrap().turn == TurnState::Running
        })
        .await;
        let old = lock(&rig.engine).session_turn_gen(SID);
        // The connection is lost before Codex names the turn.
        drop(c);
        let (mut c, lid) = reconnected_active(&mut rig).await;
        let r = stop(&rig, Some(old));
        assert!(r.ok, "{r:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(c.skipped.iter().all(|m| m["method"] != "turn/interrupt"));
        // The instruction's turn (by its first message), or another one: the Mac's.
        let (id, client) = if ours {
            ("t2", client)
        } else {
            ("m2", json!("tui"))
        };
        c.reply(
            &lid,
            json!({"data": [{"id": id, "status": "inProgress", "items": [{"type": "userMessage",
                "id": "u2", "clientId": client, "content": [{"type": "text", "text": "second"}]}]}],
                "nextCursor": null}),
        );
        if ours {
            let (_, ip) = c.call("turn/interrupt").await;
            assert_eq!(ip["turnId"], "t2");
            assert_eq!(lock(&rig.engine).session_turn_gen(SID), old);
        } else {
            rig.until("the Mac's turn shows", |e| e.session_turn_gen(SID) > old)
                .await;
            assert!(!c.answered(-1).await);
            assert!(
                c.skipped.iter().all(|m| m["method"] != "turn/interrupt"),
                "{:?}",
                c.skipped
            );
        }
        rig.driver.abort();
    }
}

#[tokio::test]
async fn after_a_restart_a_turn_stored_by_another_id_than_the_one_running_is_a_turn_of_its_own() {
    let (dir, root, repo, rollout, db) = lab_with_db();
    let keep = tempfile::tempdir().unwrap();
    let mut rig = Rig::with(
        keep,
        root.clone(),
        repo.clone(),
        rollout.clone(),
        Duration::from_secs(600),
        Some(&db),
    );
    let (_c, _) = rig.running("long job", "t1").await;
    lock(&rig.engine).stop_owned_driver();
    let _ = tokio::time::timeout(WAIT, &mut rig.driver).await;
    drop(rig);
    let mut rig = Rig::with(
        dir,
        root,
        repo,
        rollout,
        Duration::from_secs(600),
        Some(&db),
    );
    let before = lock(&rig.engine).session_turn_gen(SID);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "active"));
    let (lid, _) = c.call("thread/turns/list").await;
    // t1 ended while denrei was down, and the Mac began t7.
    c.reply(
        &lid,
        json!({"data": [{"id": "t7", "status": "inProgress", "items": [{"type": "userMessage",
            "id": "u7", "clientId": "tui", "content": [{"type": "text", "text": "at the Mac"}]}]}],
            "nextCursor": null}),
    );
    rig.until("the Mac's turn shows", |e| e.session_turn_gen(SID) > before)
        .await;
    // A stop of the turn stored reaches nothing.
    let r = stop(&rig, Some(before));
    assert!(!r.ok, "{r:?}");
    c.completed("t7");
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    rig.driver.abort();
}

/// The daemon's instruction is sent and the connection lost before Codex says anything of
/// it: the turn the session shows is the instruction's, not known by any id. Its stop's
/// generation and the instruction's id.
async fn an_unnamed_turn_lost(rig: &mut Rig, named: bool) -> (Server, Value, i64, Value) {
    let (mut c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    assert!(rig.send("second").ok);
    c.check("idle").await;
    let (_, p) = c.call("turn/start").await;
    if named {
        // Codex names the turn, but nothing of whose it is comes before the connection goes.
        c.note(
            "turn/started",
            json!({"threadId": THREAD, "turn": {"id": "t2", "status": "inProgress"}}),
        );
    }
    rig.until("the turn runs", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    let old = lock(&rig.engine).session_turn_gen(SID);
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(c);
    let (c, lid) = reconnected_active(rig).await;
    (c, lid, old, p["clientUserMessageId"].clone())
}

#[tokio::test]
async fn a_turn_the_read_lists_no_message_of_isnt_the_one_kept_and_isnt_stopped() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, lid, old, _) = an_unnamed_turn_lost(&mut rig, false).await;
    let mut events = lock(&rig.engine).subscribe();
    let r = stop(&rig, Some(old));
    assert!(r.ok, "{r:?}");
    // The instruction's turn ended meanwhile, and the Mac began m3; its first message comes
    // while the read is under way, which lists none of it.
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "m3", "item": {"type": "userMessage", "id": "u3",
            "clientId": "tui", "content": [{"type": "text", "text": "at the Mac"}]}}),
    );
    c.reply(
        &lid,
        json!({"data": [{"id": "m3", "status": "inProgress", "items": []}], "nextCursor": null}),
    );
    rig.until("the Mac's turn shows", |e| e.session_turn_gen(SID) > old)
        .await;
    assert!(!c.answered(-1).await);
    assert!(
        c.skipped.iter().all(|m| m["method"] != "turn/interrupt"),
        "{:?}",
        c.skipped
    );
    assert_eq!(rig.turn(), TurnState::Running);
    let _ = drain(&mut events);
    // Codex's list of the turn settles that the Mac opened it: it already shows under a
    // generation of its own, which stays.
    let shown = lock(&rig.engine).session_turn_gen(SID);
    c.opening("m3", &[json!("tui")]).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(lock(&rig.engine).session_turn_gen(SID), shown);
    // A stop of the Mac's turn, now known, reaches it.
    let r = stop(&rig, None);
    assert!(r.ok, "{r:?}");
    let (_, ip) = c.call("turn/interrupt").await;
    assert_eq!(ip["turnId"], "m3");
    rig.driver.abort();
}

#[tokio::test]
async fn a_turn_found_with_no_message_isnt_taken_for_the_unnamed_one_kept() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, lid, old, _) = an_unnamed_turn_lost(&mut rig, false).await;
    // A turn runs whose message the read doesn't list, and none came: it may be another's,
    // so it is a turn of its own, and a stop of the one kept reaches nothing.
    c.reply(
        &lid,
        json!({"data": [{"id": "m3", "status": "inProgress", "items": []}], "nextCursor": null}),
    );
    rig.until("a turn of its own", |e| e.session_turn_gen(SID) > old)
        .await;
    let r = stop(&rig, Some(old));
    assert!(!r.ok, "{r:?}");
    rig.driver.abort();
}

#[tokio::test]
async fn a_stop_of_a_turn_whose_opener_isnt_known_isnt_sent() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, lid, old, client) = an_unnamed_turn_lost(&mut rig, true).await;
    let mut events = lock(&rig.engine).subscribe();
    // The turn is known by its id, but not whose it is: it may be the Mac's, shown under
    // the instruction's generation, so its stop waits for the read, then isn't sent.
    let r = stop(&rig, Some(old));
    assert!(r.ok, "{r:?}");
    tokio::time::sleep(Duration::from_millis(50)).await;
    c.reply(
        &lid,
        json!({"data": [{"id": "t2", "status": "inProgress", "items": []}], "nextCursor": null}),
    );
    rig.until("the stop failed", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    assert_eq!(lock(&rig.engine).session_turn_gen(SID), old);
    assert_eq!(notices(&drain(&mut events), "turn.stop_failed").len(), 1);
    assert!(!c.answered(-1).await);
    assert!(c.skipped.iter().all(|m| m["method"] != "turn/interrupt"));
    // Its first message comes, and Codex's list of the turn says it opened it: the
    // instruction's, settled, and the device's stop of it now reaches it.
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "t2", "item": {"type": "userMessage", "id": "u2",
            "clientId": client, "content": [{"type": "text", "text": "second"}]}}),
    );
    c.opening("t2", std::slice::from_ref(&client)).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let r = stop(&rig, Some(old));
    assert!(r.ok, "{r:?}");
    let (_, ip) = c.call("turn/interrupt").await;
    assert_eq!(ip["turnId"], "t2");
    rig.driver.abort();
}

#[tokio::test]
async fn a_turn_named_before_the_connection_went_is_told_by_its_first_message_after() {
    for listed in [true, false] {
        let mut rig = Rig::new(Duration::from_secs(600));
        let (mut c, lid, old, client) = an_unnamed_turn_lost(&mut rig, true).await;
        // Its question comes while the read is under way.
        c.ask(
            80,
            "item/tool/requestUserInput",
            json!({"threadId": THREAD, "turnId": "t2", "itemId": "q1",
                "questions": [{"id": "a", "question": "Which one?", "options": [{"label": "A"}]}]}),
        );
        let message = json!({"type": "userMessage", "id": "u2", "clientId": client,
            "content": [{"type": "text", "text": "second"}]});
        let items = if listed {
            json!([message])
        } else {
            // Not listed yet: it comes as Codex goes on, after the question in this test.
            c.note(
                "item/started",
                json!({"threadId": THREAD, "turnId": "t2", "item": message}),
            );
            json!([])
        };
        c.reply(
            &lid,
            json!({"data": [{"id": "t2", "status": "inProgress", "items": items}], "nextCursor": null}),
        );
        if !listed {
            // Whether that message opened the turn, Codex's list of it tells.
            c.opening("t2", std::slice::from_ref(&client)).await;
        }
        // The daemon's turn: its question is declined, so the next instruction answers it.
        let e = c.error(80).await;
        assert!(e["message"].as_str().is_some(), "{e}");
        assert_eq!(lock(&rig.engine).session_turn_gen(SID), old, "{listed}");
        rig.driver.abort();
    }
}

#[tokio::test]
async fn turns_that_began_and_ended_while_the_turns_were_read_dont_replace_the_one_found() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    let old = lock(&rig.engine).session_turn_gen(SID);
    drop(c);
    let (mut c, lid) = reconnected_active(&mut rig).await;
    // While the read is under way: the Mac's B begins and ends, then C begins.
    for (id, end) in [("b", true), ("c", false)] {
        c.note(
            "turn/started",
            json!({"threadId": THREAD, "turn": {"id": id, "status": "inProgress"}}),
        );
        c.note(
            "item/started",
            json!({"threadId": THREAD, "turnId": id, "item": {"type": "userMessage", "id": format!("u{id}"),
                "clientId": "tui", "content": [{"type": "text", "text": "at the Mac"}]}}),
        );
        if end {
            c.completed(id);
        }
    }
    // The read found C, and lists B before it.
    c.reply(
        &lid,
        json!({"data": [{"id": "c", "status": "inProgress", "items": [{"type": "userMessage",
            "id": "uc", "clientId": "tui", "content": [{"type": "text", "text": "at the Mac"}]}]},
            {"id": "b", "status": "completed", "items": []}],
            "nextCursor": null}),
    );
    c.ask(
        73,
        "item/commandExecution/requestApproval",
        json!({"threadId": THREAD, "turnId": "c", "itemId": "c9", "command": "make"}),
    );
    rig.until("C's approval is shown", |e| {
        e.session(SID).unwrap().turn == TurnState::AwaitingApproval
    })
    .await;
    let r = decide(&rig, 1, Decision::Allow);
    assert!(r.ok, "{r:?}");
    assert_eq!(c.answer(73).await, json!({"decision": "accept"}));
    c.completed("c");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    // C is the one turn after the one kept; B never showed.
    assert_eq!(lock(&rig.engine).session_turn_gen(SID), old + 1);
    assert!(rig.send("next").ok);
    let p = c.turn("t2").await;
    assert_eq!(p["input"][0]["text"], "next");
    rig.driver.abort();
}

#[tokio::test]
async fn what_comes_after_the_turn_the_read_found_ended_applies() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    let old = lock(&rig.engine).session_turn_gen(SID);
    drop(c);
    let (c, lid) = reconnected_active(&mut rig).await;
    // t1 ends while the read is under way, and the Mac's D begins after it.
    c.completed("t1");
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "d", "status": "inProgress"}}),
    );
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "d", "item": {"type": "userMessage", "id": "ud",
            "clientId": "tui", "content": [{"type": "text", "text": "at the Mac"}]}}),
    );
    c.reply(
        &lid,
        json!({"data": [{"id": "t1", "status": "inProgress", "items": []}], "nextCursor": null}),
    );
    rig.until("D shows", |e| {
        e.session_turn_gen(SID) == old + 1 && e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    c.completed("d");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    rig.driver.abort();
}

#[tokio::test]
async fn after_a_restart_a_turn_codex_no_longer_runs_ends_and_word_of_it_is_past() {
    let (dir, root, repo, rollout, db) = lab_with_db();
    let keep = tempfile::tempdir().unwrap();
    let mut rig = Rig::with(
        keep,
        root.clone(),
        repo.clone(),
        rollout.clone(),
        Duration::from_secs(600),
        Some(&db),
    );
    let (_c, _) = rig.running("long job", "t1").await;
    lock(&rig.engine).stop_owned_driver();
    let _ = tokio::time::timeout(WAIT, &mut rig.driver).await;
    drop(rig);
    let mut rig = Rig::with(
        dir,
        root,
        repo,
        rollout,
        Duration::from_secs(600),
        Some(&db),
    );
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    let before = lock(&rig.engine).session_turn_gen(SID);
    // A late word of t1 brings nothing back.
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "t1", "status": "inProgress"}}),
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(rig.turn(), TurnState::Idle);
    assert!(rig.send("next").ok);
    let p = c.turn("t2").await;
    assert_eq!(p["input"][0]["text"], "next");
    rig.until("the turn runs", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    assert_eq!(lock(&rig.engine).session_turn_gen(SID), before + 1);
    rig.driver.abort();
}

#[tokio::test]
async fn a_thread_never_answered_for_is_asked_for_again_at_the_next_restart() {
    let (dir, root, repo, rollout, db) = lab_with_db();
    let keep = tempfile::tempdir().unwrap();
    let mut rig = Rig::with(
        keep,
        root.clone(),
        repo.clone(),
        rollout.clone(),
        Duration::from_secs(600),
        Some(&db),
    );
    let id = rig.launch("");
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let unwritten = root.join("codex/sessions/2026/12/15/rollout-unwritten.jsonl");
    c.started(&rig.repo.clone(), unwritten.to_str().unwrap())
        .await;
    rig.until("bound", |e| e.session(SID).is_some()).await;
    lock(&rig.engine).stop_owned_driver();
    let _ = tokio::time::timeout(WAIT, &mut rig.driver).await;
    drop(rig);
    // The daemon stops again before Codex answers the resume.
    let keep = tempfile::tempdir().unwrap();
    let mut rig = Rig::with(
        keep,
        root.clone(),
        repo.clone(),
        rollout.clone(),
        Duration::from_secs(600),
        Some(&db),
    );
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let _ = c.call("thread/resume").await;
    lock(&rig.engine).stop_owned_driver();
    let _ = tokio::time::timeout(WAIT, &mut rig.driver).await;
    drop(c);
    drop(rig);
    let mut rig = Rig::with(
        dir,
        root,
        repo,
        rollout,
        Duration::from_secs(600),
        Some(&db),
    );
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, _) = c.call("thread/resume").await;
    c.fail(&rid, &format!("no rollout found for thread id {THREAD}"));
    rig.until("the launch ends", |e| {
        e.launch_info(&id).unwrap().state == LaunchState::Ended
    })
    .await;
    rig.driver.abort();
}

#[tokio::test]
async fn a_rollout_codex_cant_find_for_a_thread_that_ran_fails_that_open_alone() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let mut events = lock(&rig.engine).subscribe();
    let id = rig.launch_with("go on", None, true);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    c.check("idle").await;
    let (rid, _) = c.call("thread/resume").await;
    c.fail(&rid, &format!("no rollout found for thread id {THREAD}"));
    let states = discarded(&mut events).await;
    assert_eq!(states.last(), Some(&PromptState::Discarded));
    let info = lock(&rig.engine).launch_info(&id).unwrap();
    assert_ne!(info.state, LaunchState::Ended);
    assert!(lock(&rig.engine).session(SID).unwrap().rc);
    rig.driver.abort();
}

#[tokio::test]
async fn a_thread_whose_connection_drops_each_time_its_turns_are_read_is_let_go_of() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    drop(c);
    for _ in 0..RECONCILE_TRIES {
        let (c, _) = reconnected_active(&mut rig).await;
        drop(c);
    }
    // No more tries: the run ends.
    assert!(
        tokio::time::timeout(Duration::from_secs(20), rig.conns.recv())
            .await
            .is_err()
    );
    rig.until("the session lost the thread", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    rig.driver.abort();
}

#[tokio::test]
async fn word_of_an_older_turn_held_while_the_latest_had_ended_brings_no_turn_back() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    let old = lock(&rig.engine).session_turn_gen(SID);
    drop(c);
    let (mut c, lid) = reconnected_active(&mut rig).await;
    // While the read is under way, word of the Mac's B comes (its start, prompt and end);
    // the read finds S, after B, over already, though word of S's end is still to come.
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "b", "status": "inProgress"}}),
    );
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "b", "item": {"type": "userMessage", "id": "ub",
            "clientId": "tui", "content": [{"type": "text", "text": "at the Mac"}]}}),
    );
    c.completed("b");
    c.reply(
        &lid,
        json!({"data": [{"id": "s", "status": "completed", "items": []},
            {"id": "b", "status": "completed", "items": []}], "nextCursor": null}),
    );
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    c.completed("s");
    tokio::time::sleep(Duration::from_millis(100)).await;
    // No turn of B's or S's showed.
    assert_eq!(lock(&rig.engine).session_turn_gen(SID), old);
    assert!(rig.send("next").ok);
    let p = c.turn("t2").await;
    assert_eq!(p["input"][0]["text"], "next");
    rig.until("the turn runs", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    assert_eq!(lock(&rig.engine).session_turn_gen(SID), old + 1);
    rig.driver.abort();
}

#[tokio::test]
async fn a_stop_waiting_for_the_read_reaches_the_turn_its_held_first_message_tells_is_ours() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, lid, old, client) = an_unnamed_turn_lost(&mut rig, false).await;
    let r = stop(&rig, Some(old));
    assert!(r.ok, "{r:?}");
    // The read lists no message of t2, but its start and then its first message, naming the
    // instruction, came meanwhile: it is the instruction's turn, under the generation it had.
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "t2", "status": "inProgress"}}),
    );
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "t2", "item": {"type": "userMessage", "id": "u2",
            "clientId": client, "content": [{"type": "text", "text": "second"}]}}),
    );
    c.reply(
        &lid,
        json!({"data": [{"id": "t2", "status": "inProgress", "items": []}], "nextCursor": null}),
    );
    let (_, ip) = c.call("turn/interrupt").await;
    assert_eq!(ip["turnId"], "t2");
    assert_eq!(lock(&rig.engine).session_turn_gen(SID), old);
    rig.driver.abort();
}

#[tokio::test]
async fn an_unsure_turn_whose_first_message_names_the_instruction_is_the_daemons() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, lid, old, client) = an_unnamed_turn_lost(&mut rig, true).await;
    // The read finds t2 with no message yet: unsure.
    c.reply(
        &lid,
        json!({"data": [{"id": "t2", "status": "inProgress", "items": []}], "nextCursor": null}),
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    // Its first message, naming the instruction, comes after: it is the daemon's, so its
    // question is declined (the next instruction answers it), never left to the Mac.
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "t2", "item": {"type": "userMessage", "id": "u2",
            "clientId": client, "content": [{"type": "text", "text": "second"}]}}),
    );
    // Its start came before the connection was lost: whether this message opened it,
    // Codex's list of it tells.
    c.opening("t2", std::slice::from_ref(&client)).await;
    c.ask(
        81,
        "item/tool/requestUserInput",
        json!({"threadId": THREAD, "turnId": "t2", "itemId": "q1",
            "questions": [{"id": "a", "question": "Which one?", "options": [{"label": "A"}]}]}),
    );
    let e = c.error(81).await;
    assert!(e["message"].as_str().is_some(), "{e}");
    assert_eq!(lock(&rig.engine).session_turn_gen(SID), old);
    rig.driver.abort();
}

#[tokio::test]
async fn after_a_restart_a_turn_not_told_yet_is_told_by_the_instruction_stored() {
    for listed in [true, false] {
        a_turn_not_told_yet_across_a_restart(listed).await;
    }
}

async fn a_turn_not_told_yet_across_a_restart(listed: bool) {
    let (dir, root, repo, rollout, db) = lab_with_db();
    let keep = tempfile::tempdir().unwrap();
    let mut rig = Rig::with(
        keep,
        root.clone(),
        repo.clone(),
        rollout.clone(),
        Duration::from_secs(600),
        Some(&db),
    );
    let (mut c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    assert!(rig.send("second").ok);
    c.check("idle").await;
    let (_, p) = c.call("turn/start").await;
    let client = p["clientUserMessageId"].clone();
    // Codex names the turn; the daemon stops before its first message or the answer.
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "t2", "status": "inProgress"}}),
    );
    rig.until("the turn runs", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let before = lock(&rig.engine).session_turn_gen(SID);
    lock(&rig.engine).stop_owned_driver();
    let _ = tokio::time::timeout(WAIT, &mut rig.driver).await;
    drop(c);
    drop(rig);
    let mut rig = Rig::with(
        dir,
        root,
        repo,
        rollout,
        Duration::from_secs(600),
        Some(&db),
    );
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "active"));
    let (lid, _) = c.call("thread/turns/list").await;
    let message = json!({"type": "userMessage", "id": "u2", "clientId": client,
        "content": [{"type": "text", "text": "second"}]});
    if listed {
        c.reply(
            &lid,
            json!({"data": [{"id": "t2", "status": "inProgress", "items": [message]}],
                "nextCursor": null}),
        );
    } else {
        // Known by the id stored, its first message still to come.
        c.reply(
            &lid,
            json!({"data": [{"id": "t2", "status": "inProgress", "items": []}], "nextCursor": null}),
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
        c.note(
            "item/started",
            json!({"threadId": THREAD, "turnId": "t2", "item": message}),
        );
        c.opening("t2", std::slice::from_ref(&client)).await;
    }
    // The daemon's turn, under the generation it had: its question is declined.
    c.ask(
        82,
        "item/tool/requestUserInput",
        json!({"threadId": THREAD, "turnId": "t2", "itemId": "q1",
            "questions": [{"id": "a", "question": "Which one?", "options": [{"label": "A"}]}]}),
    );
    let e = c.error(82).await;
    assert!(e["message"].as_str().is_some(), "{e}");
    assert_eq!(lock(&rig.engine).session_turn_gen(SID), before, "{listed}");
    rig.driver.abort();
}

#[tokio::test]
async fn a_late_start_of_a_turn_the_read_lists_before_the_latest_brings_nothing_back() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    let old = lock(&rig.engine).session_turn_gen(SID);
    drop(c);
    let (mut c, lid) = reconnected_active(&mut rig).await;
    // The read finds the Mac's C running, and lists B, over, before it; nothing of B came.
    c.reply(
        &lid,
        json!({"data": [{"id": "c", "status": "inProgress", "items": [{"type": "userMessage",
            "id": "uc", "clientId": "tui", "content": [{"type": "text", "text": "at the Mac"}]}]},
            {"id": "b", "status": "completed", "items": []}], "nextCursor": null}),
    );
    rig.until("C shows", |e| e.session_turn_gen(SID) == old + 1)
        .await;
    // B's word comes late: it changes nothing.
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "b", "status": "inProgress"}}),
    );
    c.completed("b");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(rig.turn(), TurnState::Running);
    assert_eq!(lock(&rig.engine).session_turn_gen(SID), old + 1);
    c.completed("c");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    assert!(rig.send("next").ok);
    let p = c.turn("t2").await;
    assert_eq!(p["input"][0]["text"], "next");
    rig.driver.abort();
}

#[tokio::test]
async fn requests_of_an_unsure_turn_found_to_be_the_daemons_are_answered_as_its() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, lid, _, client) = an_unnamed_turn_lost(&mut rig, true).await;
    // While the read is under way, t2 asks for an approval and a question.
    c.ask(
        74,
        "item/commandExecution/requestApproval",
        json!({"threadId": THREAD, "turnId": "t2", "itemId": "c4", "command": "make"}),
    );
    c.ask(
        75,
        "item/tool/requestUserInput",
        json!({"threadId": THREAD, "turnId": "t2", "itemId": "q1",
            "questions": [{"id": "a", "question": "Which one?", "options": [{"label": "A"}]}]}),
    );
    // The read lists no message of t2: unsure; the approval waits for a device, and the
    // question is left to the Mac.
    c.reply(
        &lid,
        json!({"data": [{"id": "t2", "status": "inProgress", "items": []}], "nextCursor": null}),
    );
    rig.until("the approval is shown", |e| e.session_approvals(SID) == 1)
        .await;
    assert!(!c.answered(75).await);
    // Its first message, ending only (its start was missed), names the instruction: the
    // daemon's turn. The question is declined so the next instruction answers it.
    c.note(
        "item/completed",
        json!({"threadId": THREAD, "turnId": "t2", "item": {"type": "userMessage", "id": "u2",
            "clientId": client, "content": [{"type": "text", "text": "second"}]}}),
    );
    c.opening("t2", std::slice::from_ref(&client)).await;
    let e = c.error(75).await;
    assert!(e["message"].as_str().is_some(), "{e}");
    // The approval's wait ends unanswered: declined, so the turn waits on nobody.
    let key = lock(&rig.engine).session_approval_keys(SID)[0];
    lock(&rig.engine).approval_wait_ended(SID, key);
    assert_eq!(c.answer(74).await, json!({"decision": "decline"}));
    rig.driver.abort();
}

#[tokio::test]
async fn the_end_of_the_turn_kept_that_came_with_the_read_is_its_own() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    let old = lock(&rig.engine).session_turn_gen(SID);
    drop(c);
    let (c, lid) = reconnected_active(&mut rig).await;
    let mut events = lock(&rig.engine).subscribe();
    // t1 fails while the read is under way; its last output and its end come meanwhile.
    c.reply_text("t1", "almost");
    c.note(
        "turn/completed",
        json!({"threadId": THREAD, "turn": {"id": "t1", "status": "failed",
            "error": {"message": "the model is overloaded"}}}),
    );
    c.reply(
        &lid,
        json!({"data": [{"id": "t1", "status": "failed", "items": []}], "nextCursor": null}),
    );
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let evs = drain(&mut events);
    let failed = notices(&evs, "turn.failed");
    assert_eq!(failed.len(), 1, "{evs:?}");
    assert!(failed[0].contains("overloaded"), "{failed:?}");
    assert_eq!(lock(&rig.engine).session_turn_gen(SID), old);
    rig.driver.abort();
}

#[tokio::test]
async fn the_end_of_the_turn_kept_that_came_before_a_later_turn_is_its_own() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    let old = lock(&rig.engine).session_turn_gen(SID);
    drop(c);
    let (c, lid) = reconnected_active(&mut rig).await;
    let mut events = lock(&rig.engine).subscribe();
    // t1 fails, then the Mac's C begins, all while the read is under way.
    c.note(
        "turn/completed",
        json!({"threadId": THREAD, "turn": {"id": "t1", "status": "failed",
            "error": {"message": "the model is overloaded"}}}),
    );
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "c", "status": "inProgress"}}),
    );
    c.reply(
        &lid,
        json!({"data": [{"id": "c", "status": "inProgress", "items": [{"type": "userMessage",
            "id": "uc", "clientId": "tui", "content": [{"type": "text", "text": "at the Mac"}]}]},
            {"id": "t1", "status": "failed", "items": []}], "nextCursor": null}),
    );
    rig.until("C shows", |e| e.session_turn_gen(SID) == old + 1)
        .await;
    assert_eq!(rig.turn(), TurnState::Running);
    let evs = drain(&mut events);
    assert_eq!(notices(&evs, "turn.failed").len(), 1, "{evs:?}");
    rig.driver.abort();
}

#[tokio::test]
async fn a_message_of_another_turn_doesnt_tell_whose_the_turn_followed_is() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    assert!(rig.send("second").ok);
    c.check("idle").await;
    let (sid, p) = c.call("turn/start").await;
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "t2", "status": "inProgress"}}),
    );
    // A message Codex names by another turn's id: it says nothing of t2.
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "m9", "item": {"type": "userMessage", "id": "u9",
            "clientId": "tui", "content": [{"type": "text", "text": "elsewhere"}]}}),
    );
    c.reply(&sid, json!({"turn": {"id": "t2", "status": "inProgress"}}));
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "t2", "item": {"type": "userMessage", "id": "u2",
            "clientId": p["clientUserMessageId"], "content": [{"type": "text", "text": "second"}]}}),
    );
    c.ask(
        83,
        "item/tool/requestUserInput",
        json!({"threadId": THREAD, "turnId": "t2", "itemId": "q1",
            "questions": [{"id": "a", "question": "Which one?", "options": [{"label": "A"}]}]}),
    );
    let e = c.error(83).await;
    assert!(e["message"].as_str().is_some(), "{e}");
    rig.driver.abort();
}

#[tokio::test]
async fn an_instruction_folded_into_a_turn_of_the_macs_doesnt_make_it_the_daemons() {
    let mut rig = Rig::new(Duration::from_secs(600));
    // The Mac's t2 began just before the instruction, which Codex folded into it; the
    // connection went before its first message came. The session shows t2 under the
    // instruction's generation.
    let (mut c, lid, old, client) = an_unnamed_turn_lost(&mut rig, true).await;
    c.ask(
        76,
        "item/commandExecution/requestApproval",
        json!({"threadId": THREAD, "turnId": "t2", "itemId": "c6", "command": "make"}),
    );
    c.ask(
        77,
        "item/tool/requestUserInput",
        json!({"threadId": THREAD, "turnId": "t2", "itemId": "q1",
            "questions": [{"id": "a", "question": "Which one?", "options": [{"label": "A"}]}]}),
    );
    c.reply(
        &lid,
        json!({"data": [{"id": "t2", "status": "inProgress", "items": []}], "nextCursor": null}),
    );
    rig.until("the approval is shown", |e| e.session_approvals(SID) == 1)
        .await;
    // The folded instruction's message: it didn't open the turn, the Mac's did.
    c.note(
        "item/completed",
        json!({"threadId": THREAD, "turnId": "t2", "item": {"type": "userMessage", "id": "u2",
            "clientId": client, "content": [{"type": "text", "text": "second"}]}}),
    );
    c.opening("t2", &[json!("tui"), client.clone()]).await;
    // The Mac opened it: it shows again, as the Mac's, under a generation of its own, so
    // neither a stop nor a decision for the instruction's reaches it.
    rig.until("the Mac's turn shows", |e| e.session_turn_gen(SID) > old)
        .await;
    let r = stop(&rig, Some(old));
    assert!(!r.ok, "{r:?}");
    let r = decide(&rig, 1, Decision::Allow);
    assert!(!r.ok, "{r:?}");
    // The question and the approval stay the Mac's to answer.
    assert!(!c.answered(77).await);
    assert!(!c.answered(76).await, "{:?}", c.skipped);
    assert!(
        c.skipped.iter().all(|m| m["method"] != "turn/interrupt"),
        "{:?}",
        c.skipped
    );
    // A stop of the turn as it shows now, settled, reaches it.
    let r = stop(&rig, None);
    assert!(r.ok, "{r:?}");
    let (_, ip) = c.call("turn/interrupt").await;
    assert_eq!(ip["turnId"], "t2");
    rig.driver.abort();
}

#[tokio::test]
async fn a_message_that_came_without_its_turns_start_doesnt_tell_whose_the_turn_is() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, lid, old, client) = an_unnamed_turn_lost(&mut rig, false).await;
    let r = stop(&rig, Some(old));
    assert!(r.ok, "{r:?}");
    // A message naming the instruction comes meanwhile, but not t2's start: it may be the
    // instruction folded into a turn of the Mac's, so t2 is a turn of its own, and the stop
    // of the one kept isn't sent to it.
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "t2", "item": {"type": "userMessage", "id": "u2",
            "clientId": client, "content": [{"type": "text", "text": "second"}]}}),
    );
    c.reply(
        &lid,
        json!({"data": [{"id": "t2", "status": "inProgress", "items": []}], "nextCursor": null}),
    );
    rig.until("a turn of its own", |e| e.session_turn_gen(SID) > old)
        .await;
    c.opening("t2", &[json!("tui"), client.clone()]).await;
    assert!(!c.answered(-1).await);
    assert!(
        c.skipped.iter().all(|m| m["method"] != "turn/interrupt"),
        "{:?}",
        c.skipped
    );
    rig.driver.abort();
}

/// The daemon's t1 runs and the daemon restarts during it, its turn stored as `stored`'s
/// (`None`: as it was, the daemon's; another: as an earlier build may have stored it). The
/// thread is opened again, found running: the read of its turns, unanswered, the generation
/// the session shows t1 under, and the instruction's id.
async fn restarted_during_a_turn(stored: Option<&str>) -> (Rig, Server, Value, i64, Value) {
    let (dir, root, repo, rollout, db) = lab_with_db();
    let keep = tempfile::tempdir().unwrap();
    let mut rig = Rig::with(
        keep,
        root.clone(),
        repo.clone(),
        rollout.clone(),
        Duration::from_secs(600),
        Some(&db),
    );
    let (_c, p) = rig.running("long job", "t1").await;
    lock(&rig.engine).stop_owned_driver();
    let _ = tokio::time::timeout(WAIT, &mut rig.driver).await;
    drop(rig);
    if let Some(owner) = stored {
        let db = rusqlite::Connection::open(&db).unwrap();
        let n = db
            .execute(
                "UPDATE launches SET codex_turn_owner = ?1 WHERE codex_turn = 't1'",
                [owner],
            )
            .unwrap();
        assert_eq!(n, 1);
    }
    let mut rig = Rig::with(
        dir,
        root,
        repo,
        rollout,
        Duration::from_secs(600),
        Some(&db),
    );
    let before = lock(&rig.engine).session_turn_gen(SID);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "active"));
    let (lid, _) = c.call("thread/turns/list").await;
    (rig, c, lid, before, p["clientUserMessageId"].clone())
}

fn turn_listed(turn: &str, clients: &[Value]) -> Value {
    let items: Vec<Value> = clients
        .iter()
        .enumerate()
        .map(|(i, c)| {
            json!({"type": "userMessage", "id": format!("u{i}"), "clientId": c,
                "content": [{"type": "text", "text": "a message"}]})
        })
        .collect();
    json!({"data": [{"id": turn, "status": "inProgress", "items": items}], "nextCursor": null})
}

fn question(c: &Server, id: i64, turn: &str) {
    c.ask(
        id,
        "item/tool/requestUserInput",
        json!({"threadId": THREAD, "turnId": turn, "itemId": format!("q{id}"),
            "questions": [{"id": "a", "question": "Which one?", "options": [{"label": "A"}]}]}),
    );
}

#[tokio::test]
async fn after_a_restart_the_message_that_opened_a_turn_stored_as_the_daemons_can_make_it_the_macs()
{
    let (rig, mut c, lid, before, client) = restarted_during_a_turn(None).await;
    // Codex lists the Mac's message first: the instruction was folded into a turn of the
    // Mac's, whatever was stored.
    c.reply(&lid, turn_listed("t1", &[json!("tui"), client]));
    // It shows again, as the Mac's, under a generation of its own.
    rig.until("the Mac's turn shows", |e| e.session_turn_gen(SID) > before)
        .await;
    // Its question is the Mac's to answer, and a stop of the generation stored reaches
    // nothing.
    question(&c, 81, "t1");
    assert!(!c.answered(81).await);
    let r = stop(&rig, Some(before));
    assert!(!r.ok, "{r:?}");
    assert!(c.skipped.iter().all(|m| m["method"] != "turn/interrupt"));
    let r = stop(&rig, None);
    assert!(r.ok, "{r:?}");
    let (_, ip) = c.call("turn/interrupt").await;
    assert_eq!(ip["turnId"], "t1");
    rig.driver.abort();
}

#[tokio::test]
async fn after_a_restart_a_turn_stored_as_the_daemons_is_unsettled_until_its_opener_is_known() {
    let (rig, mut c, lid, before, client) = restarted_during_a_turn(None).await;
    let mut events = lock(&rig.engine).subscribe();
    // The read lists no message of it: it stays the turn shown, but whose it is isn't
    // settled. Its question isn't declined for anyone, and a stop of it isn't sent.
    c.reply(&lid, turn_listed("t1", &[]));
    question(&c, 82, "t1");
    assert!(!c.answered(82).await);
    let r = stop(&rig, Some(before));
    assert!(r.ok, "{r:?}");
    rig.until("the stop failed", |e| {
        e.session(SID).unwrap().turn != TurnState::Stopping
    })
    .await;
    let evs = drain(&mut events);
    assert_eq!(notices(&evs, "turn.stop_failed").len(), 1, "{evs:?}");
    assert!(c.skipped.iter().all(|m| m["method"] != "turn/interrupt"));
    // A message of it comes (after the restart, so not known to be the one that opened
    // it): Codex's list of the turn tells. It names the instruction: the daemon's, settled,
    // and its question is declined now, so the next instruction answers it.
    c.note(
        "item/completed",
        json!({"threadId": THREAD, "turnId": "t1", "item": {"type": "userMessage", "id": "u1",
            "clientId": client, "content": [{"type": "text", "text": "long job"}]}}),
    );
    c.opening("t1", std::slice::from_ref(&client)).await;
    let e = c.error(82).await;
    assert!(e["message"].as_str().is_some(), "{e}");
    assert_eq!(lock(&rig.engine).session_turn_gen(SID), before);
    let r = stop(&rig, Some(before));
    assert!(r.ok, "{r:?}");
    let (_, ip) = c.call("turn/interrupt").await;
    assert_eq!(ip["turnId"], "t1");
    rig.driver.abort();
}

#[tokio::test]
async fn after_a_restart_the_message_that_opened_a_turn_stored_as_the_macs_can_make_it_the_daemons()
{
    let (rig, mut c, lid, before, client) = restarted_during_a_turn(Some("mac")).await;
    // Stored as the Mac's, but Codex lists the instruction's message first: the daemon's,
    // under the generation it shows.
    c.reply(&lid, turn_listed("t1", std::slice::from_ref(&client)));
    question(&c, 83, "t1");
    let e = c.error(83).await;
    assert!(e["message"].as_str().is_some(), "{e}");
    assert_eq!(lock(&rig.engine).session_turn_gen(SID), before);
    rig.driver.abort();
}

#[tokio::test]
async fn a_turn_that_starts_while_an_unanswered_instruction_is_read_is_told_by_its_opening_message()
{
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    assert!(rig.send("second").ok);
    c.check("idle").await;
    let (_, p) = c.call("turn/start").await;
    // No answer: the thread is read. Meanwhile a turn starts, which may be the
    // instruction's: its opening message names it, so it is the daemon's, and its question
    // is declined.
    let _ = c.call("thread/read").await;
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "t2", "status": "inProgress"}}),
    );
    // A question before its message: whose the turn is isn't settled yet, so it is left to
    // the Mac, until the message tells.
    question(&c, 84, "t2");
    assert!(!c.answered(84).await);
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "t2", "item": {"type": "userMessage", "id": "u2",
            "clientId": p["clientUserMessageId"], "content": [{"type": "text", "text": "second"}]}}),
    );
    let e = c.error(84).await;
    assert!(e["message"].as_str().is_some(), "{e}");
    rig.driver.abort();
}

#[tokio::test]
async fn a_stop_sent_denies_the_approvals_of_its_turn_and_one_not_sent_leaves_them_open() {
    for settled in [true, false] {
        let mut rig = Rig::new(Duration::from_secs(600));
        let (mut c, lid, old, client) = an_unnamed_turn_lost(&mut rig, true).await;
        let items = if settled {
            json!([{"type": "userMessage", "id": "u2", "clientId": client,
                "content": [{"type": "text", "text": "second"}]}])
        } else {
            json!([])
        };
        c.reply(
            &lid,
            json!({"data": [{"id": "t2", "status": "inProgress", "items": items}], "nextCursor": null}),
        );
        c.ask(
            91,
            "item/commandExecution/requestApproval",
            json!({"threadId": THREAD, "turnId": "t2", "itemId": "c1", "command": "make"}),
        );
        rig.until("the approval is shown", |e| {
            e.session(SID).unwrap().turn == TurnState::AwaitingApproval
        })
        .await;
        let mut events = lock(&rig.engine).subscribe();
        let r = stop(&rig, Some(old));
        assert!(r.ok, "{r:?}");
        if settled {
            // The daemon's turn, settled: the interrupt goes, and the stop denies the
            // approval with it.
            let (_, ip) = c.call("turn/interrupt").await;
            assert_eq!(ip["turnId"], "t2");
            assert_eq!(c.answer(91).await, json!({"decision": "decline"}));
            assert_eq!(
                resolutions(&drain(&mut events)),
                [denrei_proto::ApprovalResolution::Deny]
            );
        } else {
            // Not settled: no interrupt, and the approval stays open on the device, still
            // waiting for an answer.
            rig.until("the stop failed", |e| {
                e.session(SID).unwrap().turn == TurnState::AwaitingApproval
            })
            .await;
            let evs = drain(&mut events);
            assert!(resolutions(&evs).is_empty(), "{evs:?}");
            assert_eq!(notices(&evs, "turn.stop_failed").len(), 1);
            assert!(!c.answered(91).await);
            assert!(c.skipped.iter().all(|m| m["method"] != "turn/interrupt"));
            // A device's answer to it still counts.
            assert!(decide(&rig, 1, Decision::Deny).ok);
            assert_eq!(c.answer(91).await, json!({"decision": "decline"}));
        }
        rig.driver.abort();
    }
}

/// `/compact` taken after t1, its settings being set on the thread (that request
/// unanswered), the session showing it.
async fn compact_being_prepared(rig: &mut Rig) -> (Server, Value, Value) {
    let (mut c, _) = rig.running("first", "t1").await;
    let r = rig.command(CommandOp::SessionCommand {
        s: SID.into(),
        name: "compact".into(),
        args: None,
    });
    assert!(r.ok, "{r:?}");
    c.completed("t1");
    c.check("idle").await;
    let (id, p) = c.call("thread/settings/update").await;
    rig.until("the compaction shows", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    (c, id, p)
}

#[tokio::test]
async fn a_compaction_the_mac_starts_while_the_daemons_settings_are_set_isnt_the_daemons() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, id, p) = compact_being_prepared(&mut rig).await;
    // Before `thread/compact/start` is sent, the Mac compacts the thread itself.
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "m1", "status": "inProgress"}}),
    );
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "m1", "item": {"type": "contextCompaction", "id": "x"}}),
    );
    // The Mac's: a stop of the compaction's generation doesn't reach it, and its question
    // is the Mac's to answer.
    let mut events = lock(&rig.engine).subscribe();
    let r = stop(&rig, None);
    assert!(r.ok, "{r:?}");
    rig.until("the stop failed", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    assert_eq!(notices(&drain(&mut events), "turn.stop_failed").len(), 1);
    let shown = lock(&rig.engine).session_turn_gen(SID);
    question(&c, 85, "m1");
    assert!(!c.answered(85).await);
    // It shows as the Mac's turn, under a generation of its own.
    assert!(lock(&rig.engine).session_turn_gen(SID) > shown);
    assert!(
        c.skipped.iter().all(|m| m["method"] != "turn/interrupt"),
        "{:?}",
        c.skipped
    );
    // The daemon's compaction is dropped: the thread runs a turn.
    c.note(
        "thread/settings/updated",
        json!({"threadId": THREAD, "threadSettings": reported(&p)}),
    );
    c.reply(&id, json!({}));
    let (rid, _) = c.call("thread/read").await;
    c.reply(
        &rid,
        json!({"thread": {"id": THREAD, "status": {"type": "active"}}}),
    );
    assert!(!c.answered(-1).await);
    assert!(
        c.skipped
            .iter()
            .all(|m| m["method"] != "thread/compact/start")
    );
    rig.driver.abort();
}

#[tokio::test]
async fn the_daemons_compaction_isnt_settled_by_its_item_and_isnt_stopped() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, id, p) = compact_being_prepared(&mut rig).await;
    c.note(
        "thread/settings/updated",
        json!({"threadId": THREAD, "threadSettings": reported(&p)}),
    );
    c.reply(&id, json!({}));
    c.check_thread(verified(&rig.repo)).await;
    let (id, _) = c.call("thread/compact/start").await;
    c.reply(&id, json!({}));
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "k1", "status": "inProgress"}}),
    );
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "k1", "item": {"type": "contextCompaction", "id": "x"}}),
    );
    // Taken for the daemon's, but Codex's answer named no turn, and the Mac's own
    // compaction would show the same item: a stop of it isn't sent, and its question is
    // declined for no one.
    question(&c, 86, "k1");
    assert!(!c.answered(86).await);
    let mut events = lock(&rig.engine).subscribe();
    let r = stop(&rig, None);
    assert!(r.ok, "{r:?}");
    rig.until("the stop failed", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    assert_eq!(notices(&drain(&mut events), "turn.stop_failed").len(), 1);
    assert!(c.skipped.iter().all(|m| m["method"] != "turn/interrupt"));
    c.note(
        "item/completed",
        json!({"threadId": THREAD, "turnId": "k1", "item": {"type": "contextCompaction", "id": "x"}}),
    );
    c.completed("k1");
    rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
        .await;
    rig.driver.abort();
}

impl Rig {
    /// Appends `lines` to the thread's rollout.
    fn append_rollout(&self, lines: &[Value]) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.rollout)
            .unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
    }
}

/// A rollout's message of `role`.
fn message(role: &str, text: &str) -> Value {
    let kind = if role == "assistant" {
        "output_text"
    } else {
        "input_text"
    };
    json!({"type": "response_item", "payload": {"type": "message", "role": role,
        "content": [{"type": kind, "text": text}]}})
}

/// A turn at the Mac as Codex writes it to the rollout: its start, the context it adds,
/// the prompt, a tool call between two texts, and the turn's end.
fn mac_turn(prompt: &str, texts: [&str; 2]) -> Vec<Value> {
    let turn = format!("mac-{prompt}");
    vec![
        json!({"type": "event_msg", "payload": {"type": "task_started", "turn_id": turn}}),
        message(
            "user",
            "<environment_context>\n  <cwd>/w</cwd>\n</environment_context>",
        ),
        message("user", prompt),
        message("assistant", texts[0]),
        json!({"type": "response_item", "payload": {"type": "function_call", "name": "shell"}}),
        json!({"type": "response_item", "payload": {"type": "function_call_output"}}),
        message("assistant", texts[1]),
        json!({"type": "event_msg", "payload": {"type": "task_complete", "turn_id": turn}}),
    ]
}

/// What devices are told of messages until device instruction `until` shows, in order.
async fn timeline(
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
                let done = line == format!("device: {until}");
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
async fn turns_at_the_mac_while_the_thread_was_let_go_are_caught_up_once() {
    let mut rig = Rig::new(Duration::from_millis(200));
    let (mut c, _) = rig.running("first", "t1").await;
    let id = lock(&rig.engine).session(SID).unwrap().launch.unwrap().id;
    c.completed("t1");
    let (uid, _) = c.call("thread/unsubscribe").await;
    c.reply(&uid, json!({"status": "unsubscribed"}));
    rig.until("released", |e| e.launch_held(&id) == Some("released"))
        .await;
    rig.append_rollout(&mac_turn("from the Mac", ["Looking.", "Done there."]));
    let mut events = lock(&rig.engine).subscribe();
    assert!(rig.send("again").ok);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    let p = c.turn("t2").await;
    assert_eq!(p["input"][0]["text"], "again");
    assert_eq!(
        timeline(&mut events, "again").await,
        [
            "pc: from the Mac",
            "text: Looking.",
            "final: Done there.",
            "device: again"
        ]
    );
    // Read once: the next open has nothing to catch up.
    c.completed("t2");
    let (uid, _) = c.call("thread/unsubscribe").await;
    c.reply(&uid, json!({"status": "unsubscribed"}));
    rig.until("released again", |e| e.launch_held(&id) == Some("released"))
        .await;
    assert!(rig.send("once more").ok);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    c.turn("t3").await;
    let shown = timeline(&mut events, "once more").await;
    assert!(shown.iter().all(|l| !l.starts_with("pc: ")), "{shown:?}");
    rig.driver.abort();
}

#[tokio::test]
async fn a_resumed_thread_the_session_didnt_mirror_is_caught_up_from_its_start() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let mut lines = vec![message(
        "user",
        "# AGENTS.md instructions for /w\n\n<INSTRUCTIONS>be brief</INSTRUCTIONS>",
    )];
    lines.extend(mac_turn("one", ["a", "b"]));
    lines.extend(mac_turn("two", ["c", "d"]));
    rig.append_rollout(&lines);
    let mut events = lock(&rig.engine).subscribe();
    rig.launch_with("go on", None, true);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, _) = c.call("thread/read").await;
    c.reply(
        &rid,
        json!({"thread": {"id": THREAD, "status": {"type": "notLoaded"}}}),
    );
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    c.turn("t1").await;
    assert_eq!(
        timeline(&mut events, "go on").await,
        [
            "pc: one",
            "text: a",
            "final: b",
            "pc: two",
            "text: c",
            "final: d",
            "device: go on"
        ]
    );
    rig.driver.abort();
}

/// A thread let go of as it was idle is opened again once a terminal goes on with it.
#[tokio::test]
async fn a_thread_let_go_of_is_followed_again_as_a_terminal_goes_on_with_it() {
    let mut rig = Rig::new(Duration::from_millis(200));
    let (mut c, _) = rig.running("first", "t1").await;
    let id = lock(&rig.engine).session(SID).unwrap().launch.unwrap().id;
    c.completed("t1");
    let (uid, _) = c.call("thread/unsubscribe").await;
    c.reply(&uid, json!({"status": "unsubscribed"}));
    rig.until("released", |e| e.launch_held(&id) == Some("released"))
        .await;
    let mut events = lock(&rig.engine).subscribe();
    lock(&rig.engine).codex_goes_on(SID);
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "active"));
    c.opening("m1", &[json!("tui")]).await;
    rig.until("the turn shows", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    let begun = |e: &&EventBody| {
        matches!(
            e,
            EventBody::TurnUpdated {
                state: TurnState::Running,
                ..
            }
        )
    };
    let shown = drain(&mut events);
    assert_eq!(shown.iter().filter(begun).count(), 1, "{shown:?}");
    // Open already: nothing more.
    lock(&rig.engine).codex_goes_on(SID);
    assert_eq!(lock(&rig.engine).launch_held(&id), Some("daemon"));
    rig.driver.abort();
}

/// One whose turn ends as the daemon joins it is shown with its prompt all the same.
#[tokio::test]
async fn a_turn_that_ends_as_it_is_joined_keeps_its_prompt() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let mut events = lock(&rig.engine).subscribe();
    rig.launch_with("go on", None, true);
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    let (rid, _) = c.call("thread/read").await;
    c.reply(
        &rid,
        json!({"thread": {"id": THREAD, "status": {"type": "active"}}}),
    );
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "active"));
    let (rid, _) = c.call("thread/turns/list").await;
    c.reply_text("m1", "did it");
    c.completed("m1");
    c.reply(
        &rid,
        json!({"data": [{"id": "m1", "status": "completed", "items": [
            {"type": "userMessage", "id": "u", "clientId": "tui",
             "content": [{"type": "text", "text": "at the Mac"}]}]}], "nextCursor": null}),
    );
    c.turn("t1").await;
    assert_eq!(
        timeline(&mut events, "go on").await,
        ["pc: at the Mac", "final: did it", "device: go on"]
    );
    rig.driver.abort();
}

/// A thread a terminal at the Mac runs a turn of is joined in it: the turn shows, as one, and
/// what the device sent goes once it is over.
#[tokio::test]
async fn a_thread_is_opened_during_a_turn_of_the_macs() {
    let mut rig = Rig::new(Duration::from_secs(600));
    rig.append_rollout(&mac_turn("one", ["a", "b"]));
    let mut events = lock(&rig.engine).subscribe();
    rig.launch_with("go on", None, true);
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    let (rid, _) = c.call("thread/read").await;
    c.reply(
        &rid,
        json!({"thread": {"id": THREAD, "status": {"type": "active"}}}),
    );
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "active"));
    c.opening("m1", &[json!("tui")]).await;
    rig.until("the turn shows", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    assert!(!c.asked("turn/start"));
    let shown = drain(&mut events);
    let begun = |e: &&EventBody| {
        matches!(
            e,
            EventBody::TurnUpdated {
                state: TurnState::Running,
                ..
            }
        )
    };
    assert_eq!(shown.iter().filter(begun).count(), 1, "{shown:?}");
    c.completed("m1");
    let p = c.turn("t1").await;
    assert_eq!(p["input"][0]["text"], "go on");
    rig.driver.abort();
}

#[tokio::test]
async fn a_thread_resumed_again_is_caught_up_from_where_its_session_stopped() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    // The daemon's own turn, mirrored as it ends.
    rig.append_rollout(&[message("user", "first"), message("assistant", "ok")]);
    c.reply_text("t1", "ok");
    c.completed("t1");
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    let mut c = c;
    rig.work().answers = true;
    end(&rig);
    let (uid, _) = c.call("thread/unsubscribe").await;
    c.reply(&uid, json!({"status": "unsubscribed"}));
    rig.until("the session is off", |e| !e.session(SID).unwrap().rc)
        .await;
    rig.until("its launch is over", |e| {
        e.session(SID)
            .unwrap()
            .launch
            .is_none_or(|l| l.held.as_deref() != Some("releasing"))
    })
    .await;
    rig.work().answers = false;
    rig.append_rollout(&mac_turn("at the Mac", ["x", "y"]));
    let mut events = lock(&rig.engine).subscribe();
    rig.launch_with("go on", None, true);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, _) = c.call("thread/read").await;
    c.reply(
        &rid,
        json!({"thread": {"id": THREAD, "status": {"type": "notLoaded"}}}),
    );
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    c.turn("t2").await;
    assert_eq!(
        timeline(&mut events, "go on").await,
        ["pc: at the Mac", "text: x", "final: y", "device: go on"]
    );
    rig.driver.abort();
}

// ---------------------------------------------------------------- what outlives a turn

fn end(rig: &Rig) {
    let r = rig.command(CommandOp::SessionEnd {
        s: Some(SID.into()),
        launch: None,
    });
    assert!(r.ok, "{r:?}");
}

/// End during a turn: the turn is interrupted, and the command and the subagent it left
/// running are ended, before the session is; the connection is kept until then.
#[tokio::test]
async fn end_leaves_nothing_of_the_session_running() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (mut c, p) = rig.running("first", "t1").await;
    rig.runs("t1", p["clientUserMessageId"].clone());
    rig.command_runs("t1", "c1");
    rig.subagent_runs("t1", "kid");
    rig.work().stuck = true;
    let mut events = lock(&rig.engine).subscribe();
    end(&rig);
    // Not shown as ended while the turn isn't known to be over, and nothing is let go of.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let s = lock(&rig.engine).session(SID).unwrap();
    assert!(s.rc && s.turn == TurnState::Stopping, "{s:?}");
    assert!(!c.asked("thread/unsubscribe"));
    rig.work().stuck = false;
    rig.until_ended().await;
    {
        let w = rig.work();
        assert!(w.turn.is_none() && w.terminals.is_empty(), "{:?}", w.ended);
        assert!(w.kids[0].turn.is_none() && w.kids[0].commands == 0);
    }
    c.call("thread/unsubscribe").await;
    let evs = drain(&mut events);
    for code in ["turn.stop_failed", "launch.stop_failed", "background.done"] {
        assert!(notices(&evs, code).is_empty(), "{evs:?}");
    }
    rig.driver.abort();
}

/// End with no turn running: a command a turn left running is ended too.
#[tokio::test]
async fn end_of_an_idle_session_ends_the_commands_it_left() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    rig.command_runs("t1", "server");
    c.completed("t1");
    rig.until_background(1).await;
    rig.work().answers = true;
    end(&rig);
    rig.until_ended().await;
    assert_eq!(rig.work().ended, ["server"]);
    rig.driver.abort();
}

/// End asked while the instruction's `turn/start` is unanswered: the turn it begins is ended.
#[tokio::test]
async fn end_waits_for_an_instruction_being_started() {
    let mut rig = Rig::new(Duration::from_secs(600));
    rig.launch("go");
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    c.started(&rig.repo.clone(), &rig.rollout.clone()).await;
    c.check("idle").await;
    let (id, p) = c.call("turn/start").await;
    rig.work().answers = true;
    end(&rig);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(lock(&rig.engine).session(SID).unwrap().rc);
    rig.runs("t1", p["clientUserMessageId"].clone());
    c.reply(&id, json!({"turn": {"id": "t1", "status": "inProgress"}}));
    rig.until_ended().await;
    assert_eq!(rig.work().ended, ["t1"]);
    rig.driver.abort();
}

/// End whose connection is lost before the turn is known to be over goes on over a new one.
#[tokio::test]
async fn end_goes_on_over_a_new_connection_when_its_own_is_lost() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, p) = rig.running("first", "t1").await;
    rig.runs("t1", p["clientUserMessageId"].clone());
    rig.command_runs("t1", "c1");
    rig.work().mute = true;
    end(&rig);
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(c);
    rig.work().mute = false;
    let mut c = rig.conn().await;
    c.hello("0.180.0").await;
    rig.until_ended().await;
    assert_eq!(rig.work().ended, ["t1", "c1"]);
    rig.driver.abort();
}

/// End that can't be confirmed on either connection: the session stays, devices are told, and
/// End, asked again, ends it and says that it worked.
#[tokio::test]
async fn end_that_cant_be_confirmed_is_told_and_can_be_asked_again() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (_c, p) = rig.running("first", "t1").await;
    rig.runs("t1", p["clientUserMessageId"].clone());
    rig.work().stuck = true;
    let mut events = lock(&rig.engine).subscribe();
    end(&rig);
    // The first connection's try runs out of time; the second one's too.
    let mut second = rig.conn().await;
    second.hello("0.179.0").await;
    let mut evs = Vec::new();
    let end_at = Instant::now() + WAIT;
    while notices(&evs, "launch.stop_failed").is_empty() {
        assert!(Instant::now() < end_at, "never told: {evs:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
        evs.extend(drain(&mut events));
    }
    let s = lock(&rig.engine).session(SID).unwrap();
    assert!(s.rc && s.turn == TurnState::Running, "{s:?}");
    assert!(
        !evs.iter()
            .any(|b| matches!(b, EventBody::SessionDisconnected { .. }))
    );
    let launch = s.launch.unwrap().id;
    assert_eq!(rig.launch_state(&launch), LaunchState::Bound);
    assert!(evs.iter().any(
        |b| matches!(b, EventBody::Notice { code, launch: Some(l), .. }
        if code == "launch.stop_failed" && *l == launch)
    ));
    // Instructions are taken again: it is as it was.
    assert!(rig.send("more").ok);
    rig.work().stuck = false;
    end(&rig);
    rig.until_ended().await;
    assert_eq!(notices(&drain(&mut events), "launch.stopped").len(), 1);
    assert_eq!(rig.launch_state(&launch), LaunchState::Ended);
    rig.driver.abort();
}

/// What the Mac runs in the same thread is the Mac's: End leaves its turn and its commands,
/// and says so.
#[tokio::test]
async fn end_leaves_what_the_mac_runs() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    rig.command_runs("t1", "ours");
    c.completed("t1");
    rig.until_background(1).await;
    rig.mac_turn_runs("t2");
    rig.command_runs("t2", "macs");
    rig.until("the Mac's turn shows", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    let mut events = lock(&rig.engine).subscribe();
    end(&rig);
    rig.until_ended().await;
    {
        let w = rig.work();
        assert_eq!(w.ended, ["ours"]);
        assert!(w.turn.is_some() && w.terminals.len() == 1);
    }
    let evs = drain(&mut events);
    assert_eq!(notices(&evs, "session.left_at_mac").len(), 1, "{evs:?}");
    rig.driver.abort();
}

/// A command the Mac's turn left running, that turn over, is still the Mac's; and so is one
/// typed there (`!make`), whose turn has no message.
#[tokio::test]
async fn end_leaves_commands_of_the_macs_earlier_turns() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.mac_turn_runs("t2");
    rig.command_runs("t2", "macs");
    rig.work().turn = None;
    c.completed("t2");
    rig.until_background(1).await;
    // Codex lists no message of the turn of a command typed at the Mac.
    c.note(
        "turn/started",
        json!({"threadId": THREAD, "turn": {"id": "t3", "status": "inProgress"}}),
    );
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "t3", "item": {"type": "commandExecution",
            "id": "typed", "command": "make", "source": "userShell", "status": "inProgress"}}),
    );
    rig.work().turn = Some(("t3".into(), None));
    rig.until("the Mac's command shows", |e| {
        e.session(SID).unwrap().turn == TurnState::Running
    })
    .await;
    end(&rig);
    rig.until_ended().await;
    assert!(rig.work().ended.is_empty(), "{:?}", rig.work().ended);
    rig.driver.abort();
}

/// A command left running is shown, and keeps the thread open past `release_after`: Codex
/// would unload the thread and end the command. Devices are told as it ends, and only then
/// is the thread let go of.
#[tokio::test]
async fn an_idle_thread_with_a_command_running_is_kept_until_it_ends() {
    let mut rig = Rig::new(Duration::from_millis(200));
    let (mut c, _) = rig.running("first", "t1").await;
    rig.command_runs("t1", "server");
    rig.subagent_runs("t1", "kid");
    c.completed("t1");
    rig.until_background(2).await;
    let s = lock(&rig.engine).session(SID).unwrap();
    let shown: Vec<_> = s
        .background
        .iter()
        .map(|t| (t.kind.as_str(), t.description.as_str()))
        .collect();
    assert_eq!(shown, [("subagent", "kid"), ("shell", "run server")]);
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(!c.asked("thread/unsubscribe"));
    let mut events = lock(&rig.engine).subscribe();
    {
        let mut w = rig.work();
        w.kids[0].turn = None;
        w.kids[0].commands = 0;
        w.tell(
            "thread/status/changed",
            json!({"threadId": "kid", "status": {"type": "idle"}}),
        );
        w.terminals.clear();
        w.finish("server", "t1", "run server", 0);
    }
    c.call("thread/unsubscribe").await;
    assert_eq!(
        notices(&drain(&mut events), "background.done"),
        ["A background task finished: `run server` (exit code 0)"]
    );
    assert!(
        lock(&rig.engine)
            .session(SID)
            .unwrap()
            .background
            .is_empty()
    );
    rig.driver.abort();
}

/// Work Codex doesn't tell of isn't taken for none: the thread is kept.
#[tokio::test]
async fn an_idle_thread_whose_work_isnt_told_is_kept() {
    let mut rig = Rig::new(Duration::from_millis(100));
    let (mut c, _) = rig.running("first", "t1").await;
    rig.work().mute = true;
    c.completed("t1");
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(!c.asked("thread/unsubscribe"));
    rig.work().mute = false;
    c.call("thread/unsubscribe").await;
    rig.driver.abort();
}

/// A thread let go of with nothing running, then opened again: what runs in it by then is
/// the Mac's. A restart doesn't open one let go of, and its End asks nothing of Codex.
#[tokio::test]
async fn what_runs_as_a_thread_let_go_of_is_opened_is_the_macs() {
    let mut rig = Rig::new(Duration::from_millis(150));
    let (mut c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    let (id, _) = c.call("thread/unsubscribe").await;
    c.reply(&id, json!({"status": "unsubscribed"}));
    rig.command_runs("t9", "macs");
    rig.send("second");
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    let p = c.turn("t10").await;
    rig.runs("t10", p["clientUserMessageId"].clone());
    rig.command_runs("t10", "ours");
    tokio::time::sleep(Duration::from_millis(100)).await;
    end(&rig);
    rig.until_ended().await;
    assert_eq!(rig.work().ended, ["t10", "ours"]);
    rig.driver.abort();
}

#[tokio::test]
async fn end_of_a_thread_let_go_of_with_nothing_running_is_at_once() {
    let mut rig = Rig::new(Duration::from_millis(100));
    let (mut c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    let (id, _) = c.call("thread/unsubscribe").await;
    c.reply(&id, json!({"status": "unsubscribed"}));
    end(&rig);
    assert!(!lock(&rig.engine).session(SID).unwrap().rc);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(rig.conns.try_recv().is_err());
    rig.driver.abort();
}

/// The daemon stops while an End is under way: its next start goes on with it, on a
/// connection that opens nothing.
#[tokio::test]
async fn an_end_under_way_goes_on_after_a_restart() {
    let (dir, root, repo, rollout, db) = lab_with_db();
    let release = Duration::from_secs(600);
    let mut rig = Rig::with(
        tempfile::tempdir().unwrap(),
        root.clone(),
        repo.clone(),
        rollout.clone(),
        release,
        Some(&db),
    );
    let (_c, p) = rig.running("first", "t1").await;
    let client = p["clientUserMessageId"].clone();
    rig.runs("t1", client.clone());
    rig.command_runs("t1", "c1");
    rig.work().mute = true;
    tokio::time::sleep(Duration::from_millis(100)).await;
    end(&rig);
    tokio::time::sleep(Duration::from_millis(100)).await;
    lock(&rig.engine).stop_owned_driver();
    let _ = tokio::time::timeout(WAIT, &mut rig.driver).await;
    assert!(lock(&rig.engine).session(SID).unwrap().rc);
    drop(rig);
    let mut rig = Rig::with(dir, root, repo, rollout, release, Some(&db));
    rig.runs("t1", client);
    rig.work()
        .terminals
        .push(("c1".into(), "t1".into(), "make".into()));
    let mut events = lock(&rig.engine).subscribe();
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    rig.until_ended().await;
    assert_eq!(rig.work().ended, ["t1", "c1"]);
    assert!(!c.asked("thread/resume"));
    assert_eq!(notices(&drain(&mut events), "launch.stopped").len(), 1);
    // The reason is the End's.
    let launch = lock(&rig.engine).session(SID).unwrap().launch.unwrap().id;
    let info = lock(&rig.engine).launch_info(&launch).unwrap();
    assert_eq!(info.state, LaunchState::Ended);
    assert_eq!(info.reason.as_deref(), Some("ended from phone"));
    rig.driver.abort();
}

/// The run is lost for good (Codex can't be reached any more) with a turn that may run on:
/// End asks Codex again, rather than show an ended session.
#[tokio::test]
async fn end_after_the_thread_was_lost_ends_its_turn() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (_c, p) = rig.running("first", "t1").await;
    rig.runs("t1", p["clientUserMessageId"].clone());
    // Another directory at its path: the connection isn't made again.
    std::fs::rename(&rig.repo, format!("{}-moved", rig.repo)).unwrap();
    std::fs::create_dir_all(&rig.repo).unwrap();
    drop(_c);
    rig.until("the run ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    end(&rig);
    assert!(lock(&rig.engine).session(SID).unwrap().rc);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    rig.until_ended().await;
    assert_eq!(rig.work().ended, ["t1"]);
    rig.driver.abort();
}

/// A rig on a database, and what makes the next one on it: `restart` stops its daemon and
/// starts another, on the same fake app-server.
struct Restarts {
    lab: (
        std::path::PathBuf,
        std::path::PathBuf,
        std::path::PathBuf,
        std::path::PathBuf,
    ),
    _dir: tempfile::TempDir,
}

impl Restarts {
    fn new() -> (Restarts, Rig) {
        let (dir, root, repo, rollout, db) = lab_with_db();
        let lab = Restarts {
            lab: (root, repo, rollout, db),
            _dir: dir,
        };
        let rig = lab.rig();
        (lab, rig)
    }

    fn rig(&self) -> Rig {
        let (root, repo, rollout, db) = self.lab.clone();
        let release = Duration::from_secs(600);
        Rig::with(
            tempfile::tempdir().unwrap(),
            root,
            repo,
            rollout,
            release,
            Some(&db),
        )
    }

    async fn restart(&self, mut rig: Rig, refuse: bool) -> Rig {
        // What Codex said so far has been taken note of.
        tokio::time::sleep(Duration::from_millis(100)).await;
        lock(&rig.engine).stop_owned_driver();
        let _ = tokio::time::timeout(WAIT, &mut rig.driver).await;
        let mut work = std::mem::take(&mut *rig.work());
        work.heard.clear();
        drop(rig);
        let (root, repo, rollout, db) = self.lab.clone();
        // The engine opens threads as it is made; its driver's first connection may be refused.
        let release = Duration::from_secs(600);
        let rig = Rig::with(
            tempfile::tempdir().unwrap(),
            root,
            repo,
            rollout,
            release,
            Some(&db),
        );
        if refuse {
            *rig.fake.refuse.lock().unwrap() = Some("not up yet".into());
        }
        *rig.work() = work;
        rig
    }
}

/// End while the daemon still connects again after a restart: the device's own turn is known by
/// the instruction stored for it.
#[tokio::test]
async fn end_before_the_thread_is_open_again_after_a_restart_ends_the_devices_turn() {
    let (lab, mut rig) = Restarts::new();
    let (_c, p) = rig.running("first", "t1").await;
    rig.runs("t1", p["clientUserMessageId"].clone());
    rig.command_runs("t1", "c1");
    let mut rig = lab.restart(rig, true).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    *rig.fake.refuse.lock().unwrap() = None;
    let mut events = lock(&rig.engine).subscribe();
    end(&rig);
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    rig.until_ended().await;
    assert_eq!(rig.work().ended, ["t1", "c1"]);
    assert!(notices(&drain(&mut events), "session.left_at_mac").is_empty());
    rig.driver.abort();
}

/// What the Mac gave a subagent of the session's while the daemon wasn't connected isn't ended:
/// Codex tells whose turn the subagent's own came of, and which turns gave it more. What it can't
/// tell is named first.
#[tokio::test]
async fn end_leaves_what_the_mac_gave_a_subagent_while_the_connection_was_lost() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Meanwhile {
        /// It did a new task, of the Mac's turn.
        Task,
        /// It got a message, into the turn it ran.
        Message,
        /// The Mac's turn had nothing to do with it.
        Nothing,
        /// Codex doesn't say what it does.
        Untold,
    }
    use Meanwhile::*;
    for restart in [false, true] {
        for what in [Task, Message, Nothing, Untold] {
            let case = format!("{what:?} {restart}");
            let (lab, mut rig) = Restarts::new();
            let (c, p) = rig.running("first", "t1").await;
            rig.subagent_runs("t1", "kid");
            c.completed("t1");
            rig.until_background(1).await;
            {
                let mut w = rig.work();
                w.answers = true;
                w.past = vec![
                    ("t2".into(), Some(json!("tui"))),
                    ("t1".into(), Some(p["clientUserMessageId"].clone())),
                ];
                w.given.push(("t1".into(), "kid".into()));
                w.kids[0].commands = 0;
                match what {
                    Task => {
                        w.kids[0].turn = Some("kid-turn-2".into());
                        w.kids[0].root = "t2".into();
                        w.given.push(("t2".into(), "kid".into()));
                    }
                    Message => w.given.push(("t2".into(), "kid".into())),
                    Nothing => {}
                    Untold => w.kids[0].root = "t0".into(),
                }
            }
            if restart {
                rig = lab.restart(rig, false).await;
            }
            drop(c);
            let mut c = rig.conn().await;
            c.hello("0.180.0").await;
            let (rid, _) = c.call("thread/resume").await;
            c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
            // Devices are shown whose it is, too.
            rig.until_background(1).await;
            let owner = match what {
                Nothing => WorkOwner::Ours,
                Task => WorkOwner::Mac,
                Message | Untold => WorkOwner::Unsure,
            };
            rig.until(&case, |e| e.stored_codex_work(SID)[0].owner == owner)
                .await;
            let mut events = lock(&rig.engine).subscribe();
            end(&rig);
            match what {
                Nothing => {
                    rig.until_ended().await;
                    assert_eq!(rig.work().ended, ["kid-turn"], "{case}");
                }
                Task => {
                    rig.until_ended().await;
                    assert!(rig.work().ended.is_empty(), "{case}");
                    let told = notices(&drain(&mut events), "session.left_at_mac");
                    assert_eq!(told.len(), 1, "{case}");
                }
                Message | Untold => {
                    let told = rig.until_left(&mut events).await;
                    assert!(told.contains("kid"), "{case}: {told}");
                    assert!(rig.work().ended.is_empty(), "{case}");
                    // Asked again, it is ended.
                    end(&rig);
                    rig.until_ended().await;
                    assert_eq!(rig.work().ended, ["kid-turn"], "{case}");
                }
            }
            rig.driver.abort();
        }
    }
}

/// Whose each command and subagent is holds across a restart, for a thread opened again and for
/// an End that was under way: the device's go, also while the Mac runs a turn, and the Mac's
/// stay.
#[tokio::test]
async fn whose_the_work_is_holds_across_a_restart() {
    for under_way in [false, true] {
        let (lab, mut rig) = Restarts::new();
        let (c, p) = rig.running("first", "t1").await;
        let first = (String::from("t1"), Some(p["clientUserMessageId"].clone()));
        rig.work().past.push(first);
        rig.command_runs("t1", "ours");
        rig.subagent_runs("t1", "kid");
        c.completed("t1");
        rig.until_background(2).await;
        rig.mac_turn_runs("t2");
        rig.command_runs("t2", "macs");
        rig.until("the Mac's turn shows", |e| {
            e.session(SID).unwrap().turn == TurnState::Running
        })
        .await;
        if under_way {
            // Nothing is answered: the End is still under way as the daemon stops.
            tokio::time::sleep(Duration::from_millis(100)).await;
            rig.work().mute = true;
            end(&rig);
        }
        let mut rig = lab.restart(rig, false).await;
        rig.work().mute = false;
        let mut c = rig.conn().await;
        c.hello("0.179.0").await;
        if !under_way {
            let (rid, _) = c.call("thread/resume").await;
            c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "active"));
            tokio::time::sleep(Duration::from_millis(200)).await;
            end(&rig);
        }
        rig.until_ended().await;
        let w = rig.work();
        assert_eq!(w.ended, ["kid-turn", "kid", "ours"], "{under_way}");
        assert!(w.turn.is_some() && w.terminals[0].0 == "macs");
        drop(w);
        rig.driver.abort();
    }
}

/// A command that started while the daemon didn't follow the thread may be the Mac's: End
/// leaves it, says so by its command line, and the session stays; asked again, it ends it.
#[tokio::test]
async fn end_leaves_what_may_be_the_macs_until_it_is_asked_again() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    rig.command_runs("t1", "ours");
    c.completed("t1");
    rig.until_background(1).await;
    {
        let mut w = rig.work();
        w.answers = true;
        w.terminals
            .push(("unseen".into(), "t?".into(), "npm run dev".into()));
    }
    let mut events = lock(&rig.engine).subscribe();
    end(&rig);
    let mut evs = Vec::new();
    let end_at = Instant::now() + WAIT;
    while notices(&evs, "launch.stop_failed").is_empty() {
        assert!(Instant::now() < end_at, "never told: {evs:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
        evs.extend(drain(&mut events));
    }
    assert_eq!(
        notices(&evs, "launch.stop_failed"),
        [
            "Still running, and maybe started at the Mac, so Denrei left it: `npm run dev`. \
             End again to end it too."
        ]
    );
    assert_eq!(rig.work().ended, ["ours"]);
    let s = lock(&rig.engine).session(SID).unwrap();
    assert!(s.rc && s.turn == TurnState::Idle, "{s:?}");
    rig.until_background(1).await;
    end(&rig);
    rig.until_ended().await;
    assert_eq!(rig.work().ended, ["ours", "unseen"]);
    rig.driver.abort();
}

/// The same for an End that goes on after a restart: the thread is opened again, or Codex would
/// unload it and end the command without a word. What devices were told holds across a restart
/// too.
#[tokio::test]
async fn an_end_only_run_that_leaves_something_opens_the_thread_again() {
    let (lab, mut rig) = Restarts::new();
    let (_c, p) = rig.running("first", "t1").await;
    rig.runs("t1", p["clientUserMessageId"].clone());
    rig.work().mute = true;
    end(&rig);
    let mut rig = lab.restart(rig, false).await;
    {
        let mut w = rig.work();
        w.mute = false;
        w.terminals
            .push(("unseen".into(), "t?".into(), "npm run dev".into()));
    }
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    c.call("thread/resume").await;
    let s = lock(&rig.engine).session(SID).unwrap();
    assert!(s.rc && s.turn == TurnState::Idle, "{s:?}");
    assert_eq!(rig.work().ended, ["t1"]);
    drop(c);
    let mut rig = lab.restart(rig, false).await;
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    rig.until_background(1).await;
    end(&rig);
    rig.until_ended().await;
    assert_eq!(rig.work().ended, ["t1", "unseen"]);
    rig.driver.abort();
}

/// A turn Codex lists no message of, and that isn't known, is left and told as well.
#[tokio::test]
async fn end_leaves_a_turn_that_isnt_told() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    {
        let mut w = rig.work();
        w.answers = true;
        w.turn = Some(("t9".into(), None));
    }
    let mut events = lock(&rig.engine).subscribe();
    end(&rig);
    let mut evs = Vec::new();
    let end_at = Instant::now() + WAIT;
    while notices(&evs, "launch.stop_failed").is_empty() {
        assert!(Instant::now() < end_at, "never told: {evs:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
        evs.extend(drain(&mut events));
    }
    assert!(rig.work().ended.is_empty());
    end(&rig);
    rig.until_ended().await;
    assert_eq!(rig.work().ended, ["t9"]);
    rig.driver.abort();
}

/// A second End ends only what the notice of the first one named: what is left is named by the
/// next notice.
#[tokio::test]
async fn end_again_ends_only_what_was_named() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    {
        let mut w = rig.work();
        w.answers = true;
        w.turn = Some(("t9".into(), None));
        for i in 1..=5 {
            w.terminals
                .push((format!("u{i}"), "t?".into(), format!("cmd {i}")));
        }
    }
    let mut events = lock(&rig.engine).subscribe();
    // The turn alone is named first.
    end(&rig);
    let text = rig.until_left(&mut events).await;
    assert!(text.starts_with("A turn runs"), "{text}");
    assert!(rig.work().ended.is_empty());
    end(&rig);
    let text = rig.until_left(&mut events).await;
    assert!(text.contains("`cmd 1`, `cmd 2`, `cmd 3`, …."), "{text}");
    assert_eq!(rig.work().ended, ["t9"]);
    end(&rig);
    let text = rig.until_left(&mut events).await;
    assert!(text.contains(": `cmd 4`, `cmd 5`."), "{text}");
    assert_eq!(rig.work().ended, ["t9", "u1", "u2", "u3"]);
    end(&rig);
    rig.until_ended().await;
    assert_eq!(rig.work().ended.len(), 6);
    rig.driver.abort();
}

/// A command of the device's turn that the first look at an opened thread finds before Codex
/// says that it started isn't taken for the Mac's for good.
#[tokio::test]
async fn a_start_seen_replaces_what_the_first_look_took() {
    let mut rig = Rig::new(Duration::from_millis(150));
    let (mut c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    let (id, _) = c.call("thread/unsubscribe").await;
    c.reply(&id, json!({"status": "unsubscribed"}));
    rig.work().mute = true;
    rig.send("second");
    let mut c = rig.conn().await;
    c.hello("0.179.0").await;
    let (rid, _) = c.call("thread/resume").await;
    c.reply(&rid, thread_answer(&rig.repo, &rig.rollout, "idle"));
    let p = c.turn("t2").await;
    // The first look, answered only now, lists it already.
    {
        let mut w = rig.work();
        w.mute = false;
        w.terminals
            .push(("ours".into(), "t2".into(), "run ours".into()));
    }
    let stored = |rig: &Rig| lock(&rig.engine).stored_codex_work(SID);
    let end_at = Instant::now() + WAIT;
    // Asked again once the turn is over: end it, so the look that was unanswered is repeated.
    c.completed("t2");
    while !stored(&rig).iter().any(|w| w.id == "ours") {
        assert!(Instant::now() < end_at, "never looked");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    rig.send("third");
    let q = c.turn("t3").await;
    c.note(
        "item/started",
        json!({"threadId": THREAD, "turnId": "t3", "item": {"type": "commandExecution",
            "id": "ours", "command": "run ours", "status": "inProgress"}}),
    );
    let _ = p;
    rig.runs("t3", q["clientUserMessageId"].clone());
    tokio::time::sleep(Duration::from_millis(100)).await;
    let w = stored(&rig).into_iter().find(|w| w.id == "ours").unwrap();
    assert_eq!((w.turn.as_str(), w.owner), ("t3", WorkOwner::Ours));
    end(&rig);
    rig.until_ended().await;
    assert_eq!(rig.work().ended, ["t3", "ours"]);
    rig.driver.abort();
}

/// An idle subagent not seen to start, whose own subagent runs: told once, the next End ends
/// what runs under it, whatever was read of the thread between the two.
#[tokio::test]
async fn end_again_ends_what_runs_under_a_named_subagent() {
    let mut rig = Rig::new(Duration::from_secs(600));
    let (c, _) = rig.running("first", "t1").await;
    c.completed("t1");
    rig.until("the turn ends", |e| {
        e.session(SID).unwrap().turn == TurnState::Idle
    })
    .await;
    {
        let mut w = rig.work();
        w.answers = true;
        let kid = |id: &str, parent: &str, turn: Option<&str>| Kid {
            id: id.into(),
            parent: parent.into(),
            turn: turn.map(str::to_owned),
            root: "t?".into(),
            commands: 0,
        };
        w.kids.push(kid("top", THREAD, None));
        w.kids.push(kid("under", "top", Some("under-turn")));
    }
    let mut events = lock(&rig.engine).subscribe();
    end(&rig);
    let text = rig.until_left(&mut events).await;
    assert!(text.contains("`under`"), "{text}");
    // Read again after the End.
    rig.until_background(1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    end(&rig);
    rig.until_ended().await;
    assert_eq!(rig.work().ended, ["under-turn"]);
    rig.driver.abort();
}

mod tasks;

#[tokio::test]
async fn how_a_turn_ends_says_why_the_user_is_needed() {
    use crate::notify::tests::{listen, next};
    use denrei_proto::notify::Reason;
    let mut rig = Rig::new(Duration::from_secs(600));
    let mut told = listen(&rig.engine);
    let (mut c, _) = rig.running("plan it", "t1").await;
    let q = json!([{"id": "q1", "header": "Scope", "question": "Which part?",
        "options": [{"label": "API", "description": ""}]}]);
    c.ask(
        95,
        "item/tool/requestUserInput",
        json!({"threadId": THREAD, "turnId": "t1", "itemId": "i1", "questions": q, "isBlocking": true}),
    );
    c.error(95).await;
    c.completed("t1");
    assert_eq!(next(&mut told).await, Reason::Question);

    for (turn, status, reason) in [
        ("t2", "completed", Some(Reason::Done)),
        ("t3", "interrupted", None),
        ("t4", "failed", Some(Reason::Failed)),
    ] {
        rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
            .await;
        assert!(rig.send("go on").ok);
        c.turn(turn).await;
        rig.until("it runs", |e| {
            e.session(SID).unwrap().turn == TurnState::Running
        })
        .await;
        c.note(
            "turn/completed",
            json!({"threadId": THREAD, "turn": {"id": turn, "status": status}}),
        );
        match reason {
            Some(r) => assert_eq!(next(&mut told).await, r),
            None => {
                rig.until("idle", |e| e.session(SID).unwrap().turn == TurnState::Idle)
                    .await;
                assert!(told.try_recv().is_err());
            }
        }
    }
    rig.driver.abort();
}
