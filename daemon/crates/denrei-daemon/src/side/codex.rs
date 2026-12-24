//! A side chat of a Codex session (docs/spec/02-agent-adapters.md#side-chats): an ephemeral
//! fork of its thread, on an app-server of its own (`Server`). Codex keeps no file of it and
//! lists it nowhere. It may read files with commands in a read-only sandbox without network,
//! and that is all: a fork has the thread's tools otherwise, so its MCP servers, connectors,
//! web search, subagents and hooks are turned off (`limits`), and nothing is asked of a fork
//! unless Codex confirms each of these (`confirmed`, `Fork::limited`).
//!
//! A fork doesn't see what the thread does after it. So once the conversation has gone on,
//! the next question gets a new fork, with the earlier questions before it.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use denrei_proto::Text;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::{Ask, Chat, HISTORY, earlier, lock};
use crate::control::SharedEngine;
use crate::owned::codex::{Conn, Connector};

/// How long the fork is kept after an answer, for the next question.
const KEEP: Duration = Duration::from_secs(3 * 60);
/// How long connecting to the app-server has, its start included.
const CONNECT_WAIT: Duration = Duration::from_secs(30);
/// How long a request has for its answer.
#[cfg(not(test))]
const CALL_WAIT: Duration = Duration::from_secs(30);
#[cfg(test)]
const CALL_WAIT: Duration = Duration::from_millis(500);
/// How long what a fork runs has to end, on one connection.
#[cfg(not(test))]
const END_WAIT: Duration = Duration::from_secs(10);
#[cfg(test)]
const END_WAIT: Duration = Duration::from_secs(1);
/// Between two looks at what still runs.
const LOOK_EVERY: Duration = Duration::from_millis(100);
/// The time between two parts of an answer shown.
const PARTIAL_EVERY: Duration = Duration::from_millis(300);

/// How many questions one fork answers, and how many tokens more than the first question's its
/// prompt may have: what was asked before goes with the next fork's first question, within the
/// limits of `trim`, and what was read for it doesn't.
const FORK_QUESTIONS: usize = HISTORY;
const FORK_TOKENS: u64 = 50_000;

/// The permission profile of a fork.
const PROFILE: &str = "denrei-side";
/// What the profile denies reading; there is nothing. Codex runs a command that one of the
/// user's rules allows (`.rules`) outside the sandbox, whatever the sandbox is, but for a
/// profile that denies reading something: that one it always keeps.
const DENIED: &str = "/private/var/empty/denrei-side";
/// The features that give a turn more than its commands, or run something beside it.
const FEATURES: &[&str] = &[
    "apps",
    "browser_use",
    "browser_use_external",
    "computer_use",
    "goals",
    "hooks",
    "image_generation",
    "in_app_browser",
    "memories",
    "multi_agent",
    "multi_agent_v2",
    "plugins",
    "remote_plugin",
    "standalone_web_search",
    "tool_suggest",
];
/// The items a turn of a side chat may have. Another is of a tool that was to be off.
const ITEMS: &[&str] = &[
    "agentMessage",
    "commandExecution",
    "contextCompaction",
    "enteredReviewMode",
    "exitedReviewMode",
    "fileChange",
    "functionCallOutput",
    "imageView",
    "plan",
    "reasoning",
    "sleep",
    "userMessage",
];

/// The configuration that leaves a fork nothing but commands in its sandbox, with `servers`
/// (its MCP servers) off. What a plugin or a connector adds goes with its feature.
/// `profile`: the user's own permission profile, made to read only.
fn limits(servers: &BTreeSet<String>, profile: Option<&Value>) -> Value {
    let mut files = profile
        .and_then(|p| p.get("filesystem"))
        .cloned()
        .unwrap_or_else(|| json!({":root": "read"}));
    files[DENIED] = json!("deny");
    let mut c = json!({
        "agents": {"enabled": false},
        "default_permissions": PROFILE,
        "mcp_servers": servers
            .iter()
            .map(|s| (s.clone(), json!({"enabled": false})))
            .collect::<serde_json::Map<_, _>>(),
        // The program the user has run after each turn.
        "notify": [],
        "permissions": {
            PROFILE: {
                "filesystem": files,
                "network": {"enabled": false},
            }
        },
        // Codex lets go of the fork as soon as nobody has it open, not after a minute.
        "thread_unload_delay_secs": 1,
        "web_search": "disabled",
    });
    for f in FEATURES {
        c[format!("features.{f}")] = json!(false);
    }
    c
}

/// `limits` as the arguments of `codex app-server`, but for the MCP servers, whose names aren't
/// known yet: over every configuration file, and read back with them (`confirmed`).
pub(crate) fn arguments() -> Vec<String> {
    let denied = format!(r#"{{":root"="read","{DENIED}"="deny"}}"#);
    let mut out: Vec<String> = [
        r#"web_search="disabled""#.to_owned(),
        "notify=[]".to_owned(),
        "agents.enabled=false".to_owned(),
        r#"approval_policy="never""#.to_owned(),
        format!(r#"default_permissions="{PROFILE}""#),
        format!("permissions.{PROFILE}.filesystem={denied}"),
        format!("permissions.{PROFILE}.network={{enabled=false}}"),
    ]
    .into_iter()
    .flat_map(|c| ["-c".to_owned(), c])
    .collect();
    out.extend(
        FEATURES
            .iter()
            .flat_map(|f| ["--disable".to_owned(), (*f).to_owned()]),
    );
    out
}

/// Whether the app-server's configuration `c` (`config/read`, for the fork's directory) has
/// each limit there is no other word of. One it doesn't name isn't confirmed.
fn confirmed(c: &Value) -> bool {
    let is = |p: &str, v: Value| c.pointer(p) == Some(&v);
    // What the profile says of the file system, no more and no less.
    let files = c
        .pointer(&format!("/permissions/{PROFILE}/filesystem"))
        .and_then(Value::as_object)
        .map(|m| {
            let mut m = m.clone();
            m.retain(|_, v| !v.is_null());
            Value::Object(m)
        });
    is("/web_search", json!("disabled"))
        && is("/notify", json!([]))
        && is("/agents/enabled", json!(false))
        && is("/default_permissions", json!(PROFILE))
        && files == Some(json!({":root": "read", DENIED: "deny"}))
        && is(
            &format!("/permissions/{PROFILE}/network/enabled"),
            json!(false),
        )
        && FEATURES
            .iter()
            .all(|f| is(&format!("/features/{f}"), json!(false)))
}

/// What Codex is told before the first question.
const PREAMBLE: &str = "This is a side chat beside the main conversation, which doesn't see it. \
     Answer briefly from the conversation. You may read files with commands; you have no other \
     tools here, whatever was said above. Leave no command running. A turn shown as interrupted may still be running in \
     the main conversation.\n\n";

/// What a side chat's task hears.
pub enum Say {
    Ask(Box<Ask>),
    /// Give question `command_id` up.
    Cancel {
        command_id: String,
    },
}

/// Answers the questions of one side chat, one at a time, until nothing more comes for a
/// while, or nothing can. What it runs at Codex ends with it. Returns the questions that came
/// as it ended, which another is to answer.
pub async fn chat(
    engine: SharedEngine,
    connector: Arc<dyn Connector>,
    mut rx: mpsc::UnboundedReceiver<Say>,
) -> Vec<Ask> {
    let mut fork: Option<Fork> = None;
    loop {
        let keep = Instant::now() + KEEP;
        let say = loop {
            tokio::select! {
                s = rx.recv() => break s,
                () = tokio::time::sleep_until(keep) => break None,
                () = async { fork.as_mut().expect("there").idle().await }, if fork.is_some() => {
                    // Its app-server is gone, and it with that.
                    fork = None;
                }
            }
        };
        // A cancel here is of a question that was answered meanwhile.
        let ask = match say {
            Some(Say::Ask(ask)) => ask,
            Some(Say::Cancel { .. }) => continue,
            None => break,
        };
        let r = answer(&engine, &*connector, &mut fork, &mut rx, &ask).await;
        if let Err(Stop::Failed(why)) = &r {
            tracing::warn!(sid = %ask.sid, %why, "Codex didn't answer a side question");
        }
        match r {
            Ok(text) => lock(&engine).side_done(&ask.command_id, Ok(text)),
            Err(Stop::Failed(why)) => lock(&engine).side_done(&ask.command_id, Err(why)),
            Err(Stop::GivenUp) => {}
        }
        if matches!(ask.chat, Chat::Once(_)) {
            break;
        }
        // Nothing of a question goes on once it is answered or given up. A fork that can't be
        // told to have stopped, or that had what it was not to, isn't asked again.
        if let Some(mut f) = fork.take()
            && !f.unfit
            && f.end_work().await.is_ok()
            && !f.unfit
        {
            fork = Some(f);
        }
    }
    // Nothing more is taken from here on: what came until now is given back.
    rx.close();
    let mut left: Vec<Ask> = Vec::new();
    while let Ok(say) = rx.try_recv() {
        match say {
            Say::Ask(ask) => left.push(*ask),
            Say::Cancel { command_id } => left.retain(|a| a.command_id != command_id),
        }
    }
    if let Some(f) = fork {
        f.close().await;
    }
    left
}

/// Why a question has no answer.
enum Stop {
    /// Nobody waits for it any more.
    GivenUp,
    Failed(Text),
}

impl From<Text> for Stop {
    fn from(why: Text) -> Self {
        Stop::Failed(why)
    }
}

/// Whether question `id` was given up, or its side chat is over.
fn given_up(rx: &mut mpsc::UnboundedReceiver<Say>, id: &str) -> bool {
    use mpsc::error::TryRecvError;
    match rx.try_recv() {
        Ok(Say::Cancel { command_id }) => command_id == id,
        Err(TryRecvError::Disconnected) => true,
        // No other question comes before this one is over.
        Ok(Say::Ask(_)) | Err(TryRecvError::Empty) => false,
    }
}

async fn answer(
    engine: &SharedEngine,
    connector: &dyn Connector,
    fork: &mut Option<Fork>,
    rx: &mut mpsc::UnboundedReceiver<Say>,
    ask: &Ask,
) -> Result<String, Stop> {
    let by = Instant::now() + super::LIMIT;
    if crate::launch::resolve_dir(&ask.cwd).as_deref() != Ok(ask.cwd.as_str()) {
        return Err(Text::session_moved().into());
    }
    // One whose connection was lost, that is behind the conversation, or that has grown.
    if fork
        .as_ref()
        .is_some_and(|f| f.moved != ask.moved || f.tx.is_closed() || f.unfit || f.grown())
        && let Some(f) = fork.take()
    {
        f.close().await;
    }
    let fresh = fork.is_none();
    let f = match fork {
        Some(f) => f,
        None => fork.insert(Fork::open(connector, ask).await?),
    };
    if given_up(rx, &ask.command_id) {
        return Err(Stop::GivenUp);
    }
    let text = if fresh {
        format!("{PREAMBLE}{}{}", earlier(&ask.history), ask.question)
    } else {
        ask.question.clone()
    };
    f.quiet = false;
    f.questions += 1;
    let started = f
        .call(
            "turn/start",
            json!({
                "threadId": f.thread,
                "input": [{"type": "text", "text": text, "text_elements": []}],
                "cwd": ask.cwd,
                "effort": f.effort,
                "approvalPolicy": "never",
                "permissions": PROFILE,
            }),
        )
        .await;
    // One that went unanswered may have begun a turn: it is ended with the rest (`chat`).
    let started = started?;
    let Some(turn) = started.pointer("/turn/id").and_then(Value::as_str) else {
        return Err(Text::it_failed().into());
    };
    f.turns.insert(turn.to_owned());
    f.follow(engine, rx, ask, turn, by).await
}

/// An ephemeral fork of a session's thread, on a connection of its own.
struct Fork {
    tx: mpsc::UnboundedSender<String>,
    rx: mpsc::UnboundedReceiver<String>,
    last_id: u64,
    /// Codex's id of it (empty until it is made).
    thread: String,
    /// `Ask::moved` as it was made.
    moved: i64,
    /// What came while an answer was waited for.
    held: VecDeque<Value>,
    /// The turns it began, by Codex's ids.
    turns: HashSet<String>,
    /// The subagents its turns started, by their threads. Codex lists them nowhere, since
    /// they are ephemeral as it is.
    kids: HashSet<String>,
    /// The turn that runs in it and in each subagent, by thread.
    running: HashMap<String, String>,
    /// The effort the thread's turns run with: a fork has its model, but not that.
    effort: Value,
    /// How many questions it was asked, and the tokens of the first and the latest prompt.
    questions: usize,
    prompt: Option<(u64, u64)>,
    /// It reported something it was not to have: nothing more is asked of it.
    unfit: bool,
    /// Nothing has begun in it since it was seen to run nothing (`end_work`).
    quiet: bool,
}

/// Whether Codex refused a request because what it was for is over, or was never there.
fn is_over(why: &Text) -> bool {
    [
        "no active turn",
        "thread not loaded",
        "thread not found",
        "no rollout found",
    ]
    .iter()
    .any(|w| why.english().contains(w))
}

impl Fork {
    /// A connection to Codex's app-server, initialized.
    async fn connect(connector: &dyn Connector, cwd: &str) -> Result<Fork, Text> {
        // The directory may be gone, and is only where the commands that connect run.
        let cwd = if std::path::Path::new(cwd).is_dir() {
            cwd
        } else {
            "/"
        };
        let Conn { tx, rx } = tokio::time::timeout(CONNECT_WAIT, connector.connect(cwd.to_owned()))
            .await
            .map_err(|_| Text::codex_no_answer())??;
        let mut f = Fork {
            tx,
            rx,
            last_id: 0,
            thread: String::new(),
            moved: 0,
            held: VecDeque::new(),
            turns: HashSet::new(),
            kids: HashSet::new(),
            running: HashMap::new(),
            effort: Value::Null,
            questions: 0,
            prompt: None,
            unfit: false,
            quiet: true,
        };
        f.call(
            "initialize",
            json!({
                "clientInfo": crate::launch::codex::client(),
                "capabilities": {"experimentalApi": true},
            }),
        )
        .await?;
        f.send(json!({"jsonrpc": "2.0", "method": "initialized"}));
        Ok(f)
    }

    /// Whether the next question gets a new fork, since this one has had enough of them.
    fn grown(&self) -> bool {
        self.questions >= FORK_QUESTIONS
            || self
                .prompt
                .is_some_and(|(first, last)| last > first + FORK_TOKENS)
    }

    async fn open(connector: &dyn Connector, ask: &Ask) -> Result<Fork, Text> {
        let began = Instant::now();
        let mut f = Self::connect(connector, &ask.cwd).await?;
        f.moved = ask.moved;
        // The model and effort the thread runs with: a fork made with settings of its own has
        // the configuration's otherwise.
        let of = json!({"threadId": ask.conversation, "includeTurns": false});
        let read = f.call("thread/read", of).await;
        let thread = read.as_ref().ok().and_then(|r| r.get("thread"));
        let model = thread.and_then(|t| t.get("model")).cloned();
        f.effort = thread
            .and_then(|t| t.get("reasoningEffort"))
            .cloned()
            .unwrap_or_default();
        // The MCP servers configured where it runs, turned off by name.
        let of = json!({"cwd": ask.cwd, "excludeOrigins": true, "includeLayers": true});
        let config = f.call("config/read", of).await?;
        let profile = crate::launch::codex::reading_profile(&config, PROFILE);
        let (true, Ok(profile)) = (config.get("config").is_some_and(confirmed), profile) else {
            tracing::warn!(sid = %ask.sid, "Codex doesn't confirm a side chat's limits");
            return Err(Text::side_not_limited());
        };
        let mut servers: BTreeSet<String> = config
            .pointer("/config/mcp_servers")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|m| m.keys().cloned())
            .collect();
        for last in [false, true] {
            f.fork(ask, model.as_ref(), &servers, profile.as_ref())
                .await?;
            let on = f.limited(&servers).await?;
            if on.is_empty() {
                let ms = began.elapsed().as_millis() as u64;
                tracing::info!(sid = %ask.sid, ms, "forked the thread for a side chat");
                return Ok(f);
            }
            // Nothing has run in it.
            let thread = f.thread.clone();
            let _ = f
                .call("thread/unsubscribe", json!({"threadId": thread}))
                .await;
            if last {
                tracing::warn!(sid = %ask.sid, ?on, "MCP servers stay on in a side chat");
                break;
            }
            // One the configuration read doesn't name: turned off by the name it is listed by.
            servers.extend(on);
        }
        Err(Text::side_not_limited())
    }

    /// Makes the fork, with `servers` and all else but commands off.
    async fn fork(
        &mut self,
        ask: &Ask,
        model: Option<&Value>,
        servers: &BTreeSet<String>,
        profile: Option<&Value>,
    ) -> Result<(), Text> {
        let mut p = json!({"cwd": ask.cwd, "ephemeral": true, "approvalPolicy": "never",
            "config": limits(servers, profile)});
        if let Some(m) = model.filter(|m| m.is_string()) {
            p["model"] = m.clone();
        }
        let mut forked = p.clone();
        forked["threadId"] = json!(ask.conversation);
        forked["excludeTurns"] = json!(true);
        let r = match self.call("thread/fork", forked).await {
            // Nothing was said in the conversation yet.
            Err(why) if why.english().contains("no rollout found") => {
                self.call("thread/start", p).await
            }
            r => r,
        };
        let r = r.map_err(|why| {
            // A configuration it doesn't take (one an administrator requires, say): it can't
            // be limited.
            if why.english().contains("configuration") {
                tracing::warn!(sid = %ask.sid, %why, "Codex doesn't take a side chat's limits");
                Text::side_not_limited()
            } else {
                why
            }
        })?;
        let id = r.pointer("/thread/id").and_then(Value::as_str);
        // Never the session's own thread, nor one that is kept, nor one that may do more.
        let Some(id) = id.filter(|id| {
            *id != ask.conversation && r.pointer("/thread/ephemeral") == Some(&json!(true))
        }) else {
            return Err(Text::it_failed());
        };
        self.thread = id.to_owned();
        let limited = r.get("approvalPolicy") == Some(&json!("never"))
            && r.get("sandbox") == Some(&json!({"type": "readOnly", "networkAccess": false}))
            && r.pointer("/activePermissionProfile/id") == Some(&json!(PROFILE));
        if limited {
            Ok(())
        } else {
            Err(Text::side_not_limited())
        }
    }

    /// Asks Codex what the fork, in which nothing has run, has on: its MCP servers that aren't
    /// off. Anything else that is, or that isn't said to be off (each of `servers` too), is an
    /// error.
    async fn limited(&mut self, servers: &BTreeSet<String>) -> Result<BTreeSet<String>, Text> {
        let thread = self.thread.clone();
        let no = |why: Text| match why.code() {
            // Lost or unanswered, not refused.
            Some(_) => why,
            None => Text::side_not_limited(),
        };
        let of = json!({"threadId": thread, "names": FEATURES, "limit": 1000});
        let features = self
            .list("experimentalFeature/list", of)
            .await
            .map_err(no)?;
        let off = |name: &str| {
            features.iter().any(|f| {
                f.get("name") == Some(&json!(name)) && f.get("enabled") == Some(&json!(false))
            })
        };
        let on = FEATURES.iter().find(|f| !off(f));
        let hooks = self
            .list("hooks/list", json!({"threadId": thread}))
            .await
            .map_err(no)?;
        let hooked = hooks.is_empty()
            || hooks.iter().any(|h| {
                h.get("hooks")
                    .and_then(Value::as_array)
                    .is_none_or(|l| l.iter().any(|h| h.get("enabled") != Some(&json!(false))))
            });
        if on.is_some() || hooked {
            tracing::warn!(thread, ?on, hooked, "a side chat's fork isn't limited");
            return Err(Text::side_not_limited());
        }
        // Without their resources, which would start them to ask.
        let of = json!({"threadId": thread, "detail": "toolsAndAuthOnly", "limit": 1000});
        let listed = self.list("mcpServerStatus/list", of).await.map_err(no)?;
        let named = |s: &String| listed.iter().any(|l| l.get("name") == Some(&json!(s)));
        if !servers.iter().all(named) {
            return Err(Text::side_not_limited());
        }
        Ok(listed
            .iter()
            .filter(|s| s.get("runtimeStatus") != Some(&json!("disabled")))
            .map(|s| s.get("name").and_then(Value::as_str).unwrap_or_default())
            .map(str::to_owned)
            .collect())
    }

    /// All of a list, which must come whole.
    async fn list(&mut self, method: &str, params: Value) -> Result<Vec<Value>, Text> {
        let r = self.call(method, params).await?;
        match r.get("data") {
            Some(Value::Array(l)) if r.get("nextCursor").is_none_or(Value::is_null) => {
                Ok(l.clone())
            }
            _ => Err(Text::side_not_limited()),
        }
    }

    fn send(&self, m: Value) {
        let _ = self.tx.send(m.to_string());
    }

    fn request(&mut self, method: &str, params: Value) -> u64 {
        self.last_id += 1;
        self.send(
            json!({"jsonrpc": "2.0", "id": self.last_id, "method": method, "params": params}),
        );
        self.last_id
    }

    /// The next message off the connection, noted (`None`: the connection is lost).
    async fn receive(&mut self) -> Option<Value> {
        loop {
            if let Ok(v) = serde_json::from_str(&self.rx.recv().await?) {
                self.note(&v);
                return Some(v);
            }
        }
    }

    /// What message `m` says of what the fork and its subagents run. A request of Codex's is
    /// refused: nothing of a side chat asks anyone.
    fn note(&mut self, m: &Value) {
        let Some(method) = m.get("method").and_then(Value::as_str) else {
            return;
        };
        let p = m.get("params").unwrap_or(&Value::Null);
        let s = |k: &str| p.pointer(k).and_then(Value::as_str);
        let Some(thread) = s("/threadId").map(str::to_owned) else {
            return;
        };
        // A subagent's turn says which turn its work came of.
        if method == "turn/started"
            && s("/turn/rootTurnId").is_some_and(|t| self.turns.contains(t))
            && thread != self.thread
        {
            self.kids.insert(thread.clone());
        }
        let own = !self.thread.is_empty() && thread == self.thread;
        if !own && !self.kids.contains(&thread) {
            // Another client's: not looked at, let alone touched.
            return;
        }
        if let Some(id) = m.get("id") {
            self.send(json!({"jsonrpc": "2.0", "id": id,
                "error": {"code": -32000, "message": "a side chat asks for nothing"}}));
            return;
        }
        match (method, s("/turn/id")) {
            ("hook/started", _) => self.unfit = true,
            ("turn/started", Some(turn)) => {
                if own {
                    self.turns.insert(turn.to_owned());
                }
                self.running.insert(thread, turn.to_owned());
                self.quiet = false;
            }
            ("turn/completed", Some(turn)) => {
                if self.running.get(&thread).is_some_and(|t| t == turn) {
                    self.running.remove(&thread);
                }
            }
            ("item/started" | "item/completed", _) => {
                // Whoever's turn it is of: this fork isn't what it was to be.
                self.unfit |= !s("/item/type").is_some_and(|t| ITEMS.contains(&t));
                let started = match s("/item/type") {
                    Some("collabAgentToolCall") if s("/item/tool") == Some("spawnAgent") => p
                        .pointer("/item/receiverThreadIds")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default(),
                    Some("subAgentActivity") if s("/item/kind") == Some("started") => p
                        .pointer("/item/agentThreadId")
                        .cloned()
                        .into_iter()
                        .collect(),
                    _ => return,
                };
                let ids = started.iter().filter_map(Value::as_str);
                self.kids.extend(ids.map(str::to_owned));
            }
            _ => {}
        }
    }

    /// Asks `method`, and keeps what comes before the answer (`held`).
    async fn call(&mut self, method: &str, params: Value) -> Result<Value, Text> {
        let id = self.request(method, params);
        let by = Instant::now() + CALL_WAIT;
        loop {
            let v = match tokio::time::timeout_at(by, self.receive()).await {
                Ok(Some(v)) => v,
                Ok(None) => return Err(Text::codex_connection_lost()),
                Err(_) => return Err(Text::codex_no_answer()),
            };
            if v.get("method").is_some() {
                self.held.push_back(v);
                continue;
            }
            if v.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            return match v.get("error") {
                Some(e) => {
                    let why = e.get("message").and_then(Value::as_str);
                    Err(why.map_or_else(Text::it_failed, |w| {
                        Text::plain(crate::util::truncate_chars(w, 300))
                    }))
                }
                None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
            };
        }
    }

    /// The next message (`None`: the connection is lost).
    async fn next(&mut self) -> Option<Value> {
        match self.held.pop_front() {
            Some(v) => Some(v),
            None => self.receive().await,
        }
    }

    /// The answer turn `turn` gives, shown as it comes.
    async fn follow(
        &mut self,
        engine: &SharedEngine,
        rx: &mut mpsc::UnboundedReceiver<Say>,
        ask: &Ask,
        turn: &str,
        by: Instant,
    ) -> Result<String, Stop> {
        // The message being written, and the last one written.
        let (mut writing, mut item, mut said) = (String::new(), String::new(), None::<String>);
        let mut show_at: Option<Instant> = None;
        let mut shown_at = Instant::now() - PARTIAL_EVERY;
        // The tokens Codex says it took, for the log.
        let mut used = [0u64; 3];
        loop {
            let m = tokio::select! {
                m = self.next() => m.ok_or_else(Text::codex_connection_lost)?,
                s = rx.recv() => match s {
                    Some(Say::Cancel { command_id }) if command_id == ask.command_id => {
                        return Err(Stop::GivenUp);
                    }
                    None => return Err(Stop::GivenUp),
                    Some(_) => continue,
                },
                () = tokio::time::sleep_until(show_at.unwrap_or(by)), if show_at.is_some() => {
                    lock(engine).side_partial(&ask.command_id, &writing);
                    (shown_at, show_at) = (Instant::now(), None);
                    continue;
                }
                () = tokio::time::sleep_until(by) => return Err(Text::command_slow().into()),
            };
            let Some((method, p)) = self.heard(&m, turn) else {
                continue;
            };
            let s = |k: &str| p.pointer(k).and_then(Value::as_str);
            match method {
                "item/agentMessage/delta" => {
                    let id = s("/itemId").unwrap_or_default();
                    if id != item {
                        item = id.to_owned();
                        writing.clear();
                    }
                    writing.push_str(s("/delta").unwrap_or_default());
                    show_at.get_or_insert(shown_at + PARTIAL_EVERY);
                }
                "item/started" | "item/completed" if self.unfit => {
                    tracing::warn!(sid = %ask.sid, item = ?s("/item/type"), "a side chat used what is to be off");
                    return Err(Text::side_not_limited().into());
                }
                "item/completed" if s("/item/type") == Some("agentMessage") => {
                    said = s("/item/text").map(str::to_owned);
                }
                "thread/tokenUsage/updated" => {
                    let kinds = ["inputTokens", "cachedInputTokens", "outputTokens"];
                    let last = |k: &str| {
                        let u = p.pointer("/tokenUsage/last").and_then(|u| u.get(k));
                        u.and_then(Value::as_u64).unwrap_or(0)
                    };
                    for (n, k) in used.iter_mut().zip(kinds) {
                        *n += last(k);
                    }
                    let prompt = last("inputTokens");
                    self.prompt.get_or_insert((prompt, prompt)).1 = prompt;
                }
                "turn/completed" => {
                    let [input, cached, output] = used;
                    tracing::info!(sid = %ask.sid, input, cached, output, "a side question's turn ended");
                    if s("/turn/status") == Some("completed") {
                        return said
                            .filter(|t| !t.trim().is_empty())
                            .ok_or_else(|| Text::nothing_said().into());
                    }
                    let why = s("/turn/error/message").map_or_else(Text::it_failed, |w| {
                        Text::plain(crate::util::truncate_chars(w, 300))
                    });
                    return Err(why.into());
                }
                "thread/closed" => return Err(Text::codex_connection_lost().into()),
                _ => {}
            }
        }
    }

    /// What message `m` says of turn `turn` of the fork. A turn of the fork's that nobody
    /// asked for (a goal's, or the word of a subagent that ended) is interrupted.
    fn heard<'a>(&mut self, m: &'a Value, turn: &str) -> Option<(&'a str, &'a Value)> {
        let method = m.get("method")?.as_str()?;
        let p = m.get("params").unwrap_or(&Value::Null);
        if m.get("id").is_some()
            || p.get("threadId").and_then(Value::as_str) != Some(self.thread.as_str())
        {
            return None;
        }
        let of = p
            .get("turnId")
            .or_else(|| p.pointer("/turn/id"))
            .and_then(Value::as_str);
        if of.is_some_and(|t| t != turn) {
            if method == "turn/started" {
                let thread = self.thread.clone();
                self.request("turn/interrupt", json!({"threadId": thread, "turnId": of}));
            }
            return None;
        }
        Some((method, p))
    }

    /// While nothing is asked: what the fork does by itself is ended. Resolves once the
    /// connection is lost.
    async fn idle(&mut self) {
        while let Some(m) = self.next().await {
            self.heard(&m, "");
        }
    }

    /// Ends all that the fork and its subagents run, until nothing of it is left: turns, and
    /// the commands that outlive them.
    async fn end_work(&mut self) -> Result<(), Text> {
        if self.quiet {
            return Ok(());
        }
        let by = Instant::now() + END_WAIT;
        loop {
            for (thread, turn) in self.running.clone() {
                let params = json!({"threadId": thread, "turnId": turn});
                match self.call("turn/interrupt", params).await {
                    Err(why) if is_over(&why) => {
                        self.running.remove(&thread);
                    }
                    // Another turn runs there by now, say: looked at again.
                    Err(why) if why.code().is_none() => {}
                    r => {
                        r?;
                    }
                }
            }
            let mut left = !self.running.is_empty();
            let mut threads: Vec<String> = self.kids.iter().cloned().collect();
            threads.push(self.thread.clone());
            for thread in threads {
                let of = json!({"threadId": thread});
                let list = match self
                    .call("thread/backgroundTerminals/list", of.clone())
                    .await
                {
                    Err(why) if is_over(&why) => continue,
                    r => r?,
                };
                if list
                    .get("data")
                    .and_then(Value::as_array)
                    .is_some_and(|l| !l.is_empty())
                {
                    left = true;
                    match self.call("thread/backgroundTerminals/clean", of).await {
                        Err(why) if is_over(&why) => {}
                        r => {
                            r?;
                        }
                    }
                }
            }
            // What came meanwhile may be a subagent more, or a turn that is over.
            if !left && self.running.is_empty() {
                self.quiet = true;
                return Ok(());
            }
            if Instant::now() >= by {
                return Err(Text::codex_still_runs());
            }
            if let Ok(Some(m)) = tokio::time::timeout(LOOK_EVERY, self.receive()).await {
                self.held.push_back(m);
            }
        }
    }

    /// Lets the fork go, with all that it runs: its app-server ends as the connection does, and
    /// what it runs with it.
    async fn close(mut self) {
        if let Err(why) = self.end_work().await {
            tracing::warn!(thread = self.thread, %why, "a side chat didn't say it ended; its app-server ends");
        }
    }
}
