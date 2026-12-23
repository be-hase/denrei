//! What a Codex thread has running, and ending it
//! (docs/spec/02-agent-adapters.md#codex-1). `turn/interrupt` ends a turn and nothing else:
//! the commands it started stay as the thread's background terminals, and the subagents it
//! started run on in threads of their own. So a stop, and End, end those too, and an idle
//! thread is let go of only once it has none: Codex unloads a thread no client has open a
//! minute after its last turn, and ends its commands with it.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use denrei_proto::Text;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use super::{Conn, Connector, Event, initialize_params, rpc_error, user_client};

/// How long one request has for its answer.
#[cfg(not(test))]
const ASK_WAIT: Duration = Duration::from_secs(10);
#[cfg(test)]
const ASK_WAIT: Duration = Duration::from_millis(700);
/// How long the turns, commands and subagents have to be gone, on one connection.
#[cfg(not(test))]
const END_WAIT: Duration = Duration::from_secs(20);
#[cfg(test)]
const END_WAIT: Duration = Duration::from_millis(1500);
/// How long a connection of its own has to be made, the app-server's start included.
#[cfg(not(test))]
const CONNECT_WAIT: Duration = Duration::from_secs(30);
#[cfg(test)]
const CONNECT_WAIT: Duration = Duration::from_millis(1500);
/// Between two looks at what still runs.
const LOOK_EVERY: Duration = Duration::from_millis(200);
/// How many pages of a list are read.
const PAGES: usize = 20;

/// A request made beside the driver's loop.
pub(super) struct Ask {
    pub method: &'static str,
    pub params: Value,
    /// Dropped unanswered: the connection is lost.
    pub answer: oneshot::Sender<Result<Value, String>>,
}

/// Where a task beside the driver's loop sends its requests.
pub(super) enum Rpc {
    /// The driver's connection.
    Driver(mpsc::UnboundedSender<Event>),
    /// A connection of its own.
    Own(mpsc::UnboundedSender<Ask>),
}

/// Why a request has no result.
#[derive(Debug)]
enum Fault {
    /// Codex answered with an error.
    Refused(String),
    /// It didn't answer, or the connection was lost.
    Silent(Text),
}

impl From<Fault> for Text {
    fn from(f: Fault) -> Text {
        match f {
            Fault::Refused(why) => Text::plain(why),
            Fault::Silent(why) => why,
        }
    }
}

impl Fault {
    /// Codex has no such thread open: nothing of it runs.
    fn gone(&self) -> bool {
        matches!(self, Fault::Refused(why)
            if why.contains("thread not loaded")
                || why.contains("thread not found")
                || why.contains("no rollout found")
                || why.contains("not materialized yet"))
    }
}

impl Rpc {
    /// A connection of its own, initialized.
    async fn open(connector: &dyn Connector, cwd: &str) -> Result<Rpc, Text> {
        // The directory may be gone, and is only where the commands that connect run.
        let cwd = if std::path::Path::new(cwd).is_dir() {
            cwd
        } else {
            "/"
        };
        let Conn { tx, mut rx } =
            tokio::time::timeout(CONNECT_WAIT, connector.connect(cwd.to_owned()))
                .await
                .map_err(|_| Text::codex_no_answer())??;
        let (ask_tx, mut ask_rx) = mpsc::unbounded_channel::<Ask>();
        let started = tx.clone();
        tokio::spawn(async move {
            let mut waiting: HashMap<u64, oneshot::Sender<Result<Value, String>>> = HashMap::new();
            let mut id = 0u64;
            loop {
                tokio::select! {
                    a = ask_rx.recv() => {
                        let Some(a) = a else { break };
                        id += 1;
                        waiting.insert(id, a.answer);
                        let _ = tx.send(json!({"jsonrpc": "2.0", "id": id, "method": a.method,
                            "params": a.params}).to_string());
                    }
                    m = rx.recv() => {
                        let Some(m) = m else { break };
                        // Its notifications and requests are the clients' that have a thread open.
                        if let Ok(v) = serde_json::from_str::<Value>(&m)
                            && v.get("method").is_none()
                            && let Some(answer) = v
                                .get("id")
                                .and_then(Value::as_u64)
                                .and_then(|id| waiting.remove(&id))
                        {
                            let _ = answer.send(match v.get("error") {
                                Some(e) => Err(rpc_error(e)),
                                None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                            });
                        }
                    }
                }
            }
        });
        let rpc = Rpc::Own(ask_tx);
        rpc.call("initialize", initialize_params()).await?;
        let _ = started.send(json!({"jsonrpc": "2.0", "method": "initialized"}).to_string());
        Ok(rpc)
    }

    async fn call(&self, method: &'static str, params: Value) -> Result<Value, Fault> {
        let (answer, rx) = oneshot::channel();
        let ask = Ask {
            method,
            params,
            answer,
        };
        let sent = match self {
            Rpc::Driver(tx) => tx.send(Event::Ask(ask)).is_ok(),
            Rpc::Own(tx) => tx.send(ask).is_ok(),
        };
        if !sent {
            return Err(Fault::Silent(Text::codex_connection_lost()));
        }
        match tokio::time::timeout(ASK_WAIT, rx).await {
            Ok(Ok(r)) => r.map_err(Fault::Refused),
            Ok(Err(_)) => Err(Fault::Silent(Text::codex_connection_lost())),
            Err(_) => Err(Fault::Silent(Text::codex_no_answer())),
        }
    }

    /// Every entry of a list that comes in pages.
    async fn list(&self, method: &'static str, params: Value) -> Result<Vec<Value>, Fault> {
        let (mut out, mut cursor) = (Vec::new(), None::<Value>);
        for _ in 0..PAGES {
            let mut p = params.clone();
            if let Some(c) = cursor.take() {
                p["cursor"] = c;
            }
            let r = self.call(method, p).await?;
            out.extend(
                r.get("data")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .cloned(),
            );
            match r.get("nextCursor").filter(|c| !c.is_null()) {
                Some(c) => cursor = Some(c.clone()),
                None => return Ok(out),
            }
        }
        // More than denrei reads: what is left isn't known, so nothing is said to be over.
        Err(Fault::Silent(Text::it_failed()))
    }

    /// The commands thread `thread` has running.
    async fn terminals(&self, thread: &str) -> Result<Vec<Value>, Fault> {
        match self
            .list(
                "thread/backgroundTerminals/list",
                json!({"threadId": thread}),
            )
            .await
        {
            Err(f) if f.gone() => Ok(Vec::new()),
            r => r,
        }
    }

    /// The subagents of thread `thread`, at any depth, that Codex has open: their threads.
    async fn subagents(&self, thread: &str) -> Result<Vec<Value>, Fault> {
        let mut all = self
            .list(
                "thread/list",
                json!({"ancestorThreadId": thread, "limit": 100, "useStateDbOnly": true}),
            )
            .await?;
        all.retain(|t| status(t) != Some("notLoaded"));
        Ok(all)
    }

    /// The turn thread `thread` runs, if it runs one, with its first messages.
    async fn turn(&self, thread: &str) -> Result<Option<Value>, Fault> {
        let r = match self
            .call(
                "thread/turns/list",
                json!({"threadId": thread, "limit": 1, "sortDirection": "desc", "itemsView": "summary"}),
            )
            .await
        {
            Err(f) if f.gone() => return Ok(None),
            r => r?,
        };
        Ok(r.pointer("/data/0")
            .filter(|t| str_of(t, "status") == Some("inProgress"))
            .cloned())
    }

    /// Interrupts turn `turn` of `thread`. One that ended meanwhile is no error.
    async fn interrupt(&self, thread: &str, turn: &str) -> Result<(), Fault> {
        match self
            .call(
                "turn/interrupt",
                json!({"threadId": thread, "turnId": turn}),
            )
            .await
        {
            Err(Fault::Refused(why)) if why.contains("no active turn") => Ok(()),
            Err(f) if f.gone() => Ok(()),
            r => r.map(|_| ()),
        }
    }
}

fn str_of<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

/// The status a thread is listed or read with.
fn status(thread: &Value) -> Option<&str> {
    thread.pointer("/status/type").and_then(Value::as_str)
}

/// What the driver knows of whose the thread's work is.
#[derive(Debug, Clone, Default)]
pub(super) struct Whose {
    /// The thread.
    pub thread: String,
    /// The instruction the daemon sent last: a turn whose first message names it is the
    /// session's.
    pub sent: Option<String>,
    /// The turn each command (by its item) and each subagent (by its thread) was started in,
    /// of those the daemon saw start.
    pub started: HashMap<String, String>,
    /// The turns known to be the Mac's.
    pub macs: HashSet<String>,
}

/// What stands for the turn of what ran before the daemon opened a thread in which nothing of
/// the session's did: the Mac's (`Whose::started`, `Whose::macs`).
pub(super) const BEFORE: &str = "before";

/// What is ended.
enum Scope {
    /// Everything but what is the Mac's.
    All,
    /// A turn was stopped: what is running as it ended, but for what is the Mac's or of a
    /// later turn. What the stopped turn started is included, also when the turn was the
    /// Mac's: a device stopped it.
    Stopped {
        turn: String,
        /// What ran at the first look: what starts later isn't the stopped turn's.
        seen: Option<HashSet<String>>,
    },
}

/// What one look did.
#[derive(Default)]
struct Look {
    /// Something still ran, and was told to end.
    ended: bool,
    /// Something of the Mac's was left as it is.
    left: bool,
}

/// Ends all that runs of the session in its thread: its turn, its commands and its
/// subagents, until a look finds nothing of them. What is known to be the Mac's is left:
/// whether there is any. Asked over `rpc` first, if there is a connection, and once more
/// over a connection of its own if that fails.
pub(super) async fn end(
    rpc: Option<Rpc>,
    connector: &dyn Connector,
    cwd: &str,
    whose: Whose,
) -> Result<bool, Text> {
    if let Some(rpc) = rpc {
        match until_over(&rpc, whose.clone(), Scope::All).await {
            Ok(left) => return Ok(left),
            Err(why) => {
                tracing::warn!(thread = whose.thread, %why, "Codex's work isn't known to have ended; asking on a new connection");
            }
        }
    }
    let rpc = Rpc::open(connector, cwd).await?;
    until_over(&rpc, whose, Scope::All).await
}

/// Ends what stopped turn `turn` leaves running: the session's commands and subagents.
pub(super) async fn after_stop(rpc: Rpc, whose: Whose, turn: String) -> Result<(), Text> {
    until_over(&rpc, whose, Scope::Stopped { turn, seen: None })
        .await
        .map(|_| ())
}

async fn until_over(rpc: &Rpc, mut whose: Whose, mut scope: Scope) -> Result<bool, Text> {
    let by = Instant::now() + END_WAIT;
    loop {
        let look = look(rpc, &mut whose, &mut scope).await?;
        if !look.ended {
            return Ok(look.left);
        }
        if Instant::now() >= by {
            return Err(Text::codex_still_runs());
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
}

/// One look at what runs: what is to end is told to.
async fn look(rpc: &Rpc, whose: &mut Whose, scope: &mut Scope) -> Result<Look, Fault> {
    let thread = whose.thread.clone();
    let mut look = Look::default();
    let read = rpc
        .call(
            "thread/read",
            json!({"threadId": thread, "includeTurns": false}),
        )
        .await;
    let active = match &read {
        Ok(r) => r.get("thread").and_then(status) == Some("active"),
        Err(f) if f.gone() => false,
        Err(_) => return read.map(|_| look),
    };
    // Whether the Mac runs a turn: a command or subagent the daemon didn't see start may be
    // that turn's, and is left then.
    let mut mac_runs = false;
    if active {
        match rpc.turn(&thread).await? {
            Some(t) => {
                let id = str_of(&t, "id").unwrap_or_default().to_owned();
                if whose.is_macs(&t) {
                    whose.macs.insert(id);
                    mac_runs = true;
                } else if matches!(scope, Scope::All) {
                    rpc.interrupt(&thread, &id).await?;
                    look.ended = true;
                }
            }
            // It began or ended just now: looked at again.
            None => look.ended |= matches!(scope, Scope::All),
        }
    }
    let kids = rpc.subagents(&thread).await?;
    let terminals = rpc.terminals(&thread).await?;
    if let Scope::Stopped {
        seen: seen @ None, ..
    } = scope
    {
        *seen = Some(
            kids.iter()
                .filter_map(|k| str_of(k, "id"))
                .chain(terminals.iter().filter_map(|t| str_of(t, "itemId")))
                .map(str::to_owned)
                .collect(),
        );
    }
    let parents: HashMap<&str, &str> = kids
        .iter()
        .filter_map(|k| Some((str_of(k, "id")?, str_of(k, "parentThreadId")?)))
        .collect();
    for kid in &kids {
        let Some(id) = str_of(kid, "id") else {
            continue;
        };
        let commands = rpc.terminals(id).await?;
        let runs = status(kid) == Some("active");
        if !runs && commands.is_empty() {
            continue;
        }
        // Whose a subagent is goes by the one the thread itself started, above it.
        let mut top = id;
        for _ in 0..kids.len() {
            match parents.get(top) {
                Some(p) if *p != thread => top = p,
                _ => break,
            }
        }
        if !whose.to_end(top, scope, mac_runs) {
            look.left = true;
            continue;
        }
        look.ended = true;
        if runs && let Some(turn) = rpc.turn(id).await? {
            rpc.interrupt(id, str_of(&turn, "id").unwrap_or_default())
                .await?;
        }
        match rpc
            .call("thread/backgroundTerminals/clean", json!({"threadId": id}))
            .await
        {
            Err(f) if !f.gone() => return Err(f),
            _ => {}
        }
    }
    for t in &terminals {
        let (Some(item), Some(process)) = (str_of(t, "itemId"), str_of(t, "processId")) else {
            continue;
        };
        if !whose.to_end(item, scope, mac_runs) {
            look.left = true;
            continue;
        }
        look.ended = true;
        // `terminated` is false for one that ended meanwhile.
        match rpc
            .call(
                "thread/backgroundTerminals/terminate",
                json!({"threadId": thread, "processId": process}),
            )
            .await
        {
            Err(f) if !f.gone() => return Err(f),
            _ => {}
        }
    }
    look.left |= mac_runs;
    Ok(look)
}

impl Whose {
    /// Whether turn `t`, which runs, is the Mac's: the message that opened it names another
    /// client than the daemon, or none; or the driver saw so. One with no message (as Codex
    /// lists it) and not known isn't told, and is taken for the session's.
    fn is_macs(&self, t: &Value) -> bool {
        if str_of(t, "id").is_some_and(|id| self.macs.contains(id)) {
            return true;
        }
        user_client(t).is_some_and(|client| client.is_none() || client != self.sent)
    }

    /// Whether the command or subagent `key` is to end.
    fn to_end(&self, key: &str, scope: &Scope, mac_runs: bool) -> bool {
        let turn = self.started.get(key).map(String::as_str);
        if let Scope::Stopped {
            turn: stopped,
            seen,
        } = scope
        {
            if seen.as_ref().is_some_and(|s| !s.contains(key)) {
                return false;
            }
            if turn == Some(stopped) {
                return true;
            }
            // Codex's turn ids are UUIDv7: one that sorts after began after.
            if turn.is_some_and(|t| t != BEFORE && t > stopped.as_str()) {
                return false;
            }
        }
        match turn {
            Some(t) => !self.macs.contains(t),
            None => !mac_runs,
        }
    }
}

/// What thread `thread` has running besides its turn, as a list of background tasks
/// (`Engine::owned_background`): its commands, and the subagents that run a turn or a
/// command, with the ids `Whose::started` knows them by.
pub(super) async fn running(rpc: &Rpc, thread: &str) -> Result<Vec<Value>, Text> {
    let mut out: Vec<Value> = rpc
        .terminals(thread)
        .await?
        .iter()
        .filter_map(|t| {
            Some(json!({
                "id": str_of(t, "itemId")?,
                "type": "shell",
                "status": "running",
                "description": str_of(t, "command").unwrap_or_default(),
            }))
        })
        .collect();
    for kid in rpc.subagents(thread).await? {
        let Some(id) = str_of(&kid, "id") else {
            continue;
        };
        if status(&kid) != Some("active") && rpc.terminals(id).await?.is_empty() {
            continue;
        }
        let spawn = |k: &str| {
            kid.pointer(&format!("/source/subAgent/thread_spawn/{k}"))
                .and_then(Value::as_str)
        };
        // The agent's name for its task is the last part of its path (`/root/tests`).
        let name = spawn("agent_path").and_then(|p| p.rsplit('/').next());
        out.push(json!({
            "id": id,
            "type": "subagent",
            "status": "running",
            "description": name.or(str_of(&kid, "name")).unwrap_or_default(),
            "agent_type": spawn("agent_role").unwrap_or_default(),
        }));
    }
    Ok(out)
}
