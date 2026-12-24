//! What a Codex thread has running, and ending it
//! (docs/spec/02-agent-adapters.md#codex-1). `turn/interrupt` ends a turn and nothing else:
//! the commands it started stay as the thread's background terminals, and the subagents it
//! started run on in threads of their own. A stop leaves them, but for the command the turn was
//! waiting for; a device can stop each by itself. End ends them all, and an idle
//! thread is let go of only once it has none: Codex unloads a thread no client has open a
//! minute after its last turn, and ends its commands with it.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use denrei_proto::Text;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use super::{Conn, Connector, Event, initialize_params, rpc_error, user_client};
use crate::control::SharedEngine;
use crate::redact::Redactor;
use crate::store::{CodexWork, WorkOwner};
use crate::task_log::{Entry, ITEMS, Log, Page, What, page_of};
use crate::tasks::Raw;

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
/// How long what End finds, and can't tell whose it is, has to be told.
#[cfg(not(test))]
const UNSURE_WAIT: Duration = Duration::from_secs(2);
#[cfg(test)]
const UNSURE_WAIT: Duration = Duration::from_millis(400);
/// How long the driver has to say whose the work is.
const WHOSE_WAIT: Duration = Duration::from_millis(500);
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
    pub(super) async fn open(connector: &dyn Connector, cwd: &str) -> Result<Rpc, Text> {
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

    /// The subagents of thread `thread`, at any depth: their threads, those Codex doesn't have
    /// open included.
    async fn subagents(&self, thread: &str) -> Result<Vec<Value>, Fault> {
        self.list(
            "thread/list",
            json!({"ancestorThreadId": thread, "limit": 100, "useStateDbOnly": true}),
        )
        .await
    }

    /// The turn thread `thread` runs, if it runs one, with its first messages.
    async fn turn(&self, thread: &str) -> Result<Option<Value>, Fault> {
        let latest = self.latest(thread).await?;
        Ok(latest.filter(|t| str_of(t, "status") == Some("inProgress")))
    }

    /// The latest turn of thread `thread`, over or not, with its first messages.
    async fn latest(&self, thread: &str) -> Result<Option<Value>, Fault> {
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
        Ok(r.pointer("/data/0").cloned())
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

    /// Ends command `terminal` of `thread`, as listed. One that ended meanwhile is no error.
    async fn terminate(&self, thread: &str, terminal: &Value) -> Result<(), Fault> {
        let Some(process) = str_of(terminal, "processId") else {
            return Ok(());
        };
        match self
            .call(
                "thread/backgroundTerminals/terminate",
                json!({"threadId": thread, "processId": process}),
            )
            .await
        {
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
    /// The turn the thread runs, and whose it is, as far as the daemon knows.
    pub turn: Option<(String, WorkOwner)>,
    /// What the thread's turns started (`LaunchRec::codex_work`). What isn't here started
    /// while the daemon didn't follow the thread.
    pub work: Vec<CodexWork>,
}

/// What stands for the turn of what ran before the daemon opened a thread in which nothing of
/// the session's did: the Mac's.
pub(super) const BEFORE: &str = "before";

/// Whose the work is right now: what a turn begun meanwhile starts is told from the rest only
/// by asking again, right before each thing is ended.
pub(super) struct Known {
    /// The driver, which follows the thread. Without one, `last` is all there is to know.
    driver: Option<mpsc::UnboundedSender<Event>>,
    last: Whose,
    /// Knows which instructions devices sent.
    engine: SharedEngine,
}

impl Known {
    pub fn new(
        engine: SharedEngine,
        driver: Option<mpsc::UnboundedSender<Event>>,
        last: Whose,
    ) -> Self {
        Self {
            driver,
            last,
            engine,
        }
    }

    /// Whose turn `t` of the thread was, over or not (`Whose::of_turn`), also one the daemon sent
    /// long ago.
    fn of_turn(&self, t: &Value) -> WorkOwner {
        match user_client(t) {
            Some(Some(c)) if super::lock(&self.engine).is_devices_command(&c) => WorkOwner::Ours,
            _ => self.last.of_turn(t),
        }
    }

    async fn now(&mut self) -> &Whose {
        if let Some(driver) = &self.driver {
            let (tx, rx) = oneshot::channel();
            // One that doesn't answer is connecting: it hears of nothing new meanwhile.
            if driver.send(Event::Whose(tx)).is_ok()
                && let Ok(Ok(w)) = tokio::time::timeout(WHOSE_WAIT, rx).await
            {
                self.last = w;
            }
        }
        &self.last
    }
}

impl Whose {
    fn entry(&self, id: &str) -> Option<&CodexWork> {
        self.work.iter().find(|w| w.id == id)
    }

    /// Whose command or subagent `id` is, for End: one devices were told of is the session's to
    /// end by now.
    fn of(&self, id: &str) -> WorkOwner {
        match self.entry(id) {
            Some(w) if w.owner == WorkOwner::Unsure && w.told => WorkOwner::Ours,
            Some(w) => w.owner,
            None => WorkOwner::Unsure,
        }
    }

    /// Whose command or subagent `id` is, whatever devices were told.
    pub fn owner(&self, id: &str) -> WorkOwner {
        self.entry(id).map_or(WorkOwner::Unsure, |w| w.owner)
    }

    /// Whose turn `t`, which runs, is: the message that opened it says, by the client it names.
    /// One Codex lists no message of (yet) is whose the daemon knows it to be.
    fn of_turn(&self, t: &Value) -> WorkOwner {
        let id = str_of(t, "id").unwrap_or_default();
        match user_client(t) {
            Some(client) if client.is_some() && client == self.sent => WorkOwner::Ours,
            Some(_) => WorkOwner::Mac,
            None => match &self.turn {
                Some((known, owner)) if known == id && *owner != WorkOwner::Unsure => *owner,
                _ => self.of(id),
            },
        }
    }
}

/// What End couldn't tell whose it is, and left: a turn, or a command or subagent.
#[derive(Debug, Clone, PartialEq)]
pub struct Unsure {
    pub id: String,
    pub turn: bool,
    pub agent: bool,
    /// The command line, or the subagent's name.
    pub what: String,
}

/// What End left running.
#[derive(Debug, Default)]
pub(super) struct Left {
    /// Something of the Mac's.
    pub mac: bool,
    pub unsure: Vec<Unsure>,
}

/// How many commands and subagents one notice names.
const NAMED: usize = 3;

impl Left {
    /// What the notice of an End that left something names, and whether there is more: a turn
    /// alone, or a few of the commands and subagents. The next End ends these and no others;
    /// what is left then is named by its notice.
    pub fn named(&self) -> (&[Unsure], bool) {
        // The turn, if one is left, was found first.
        let n = match self.unsure.first() {
            Some(u) if u.turn => 1,
            _ => self.unsure.len().min(NAMED),
        };
        (&self.unsure[..n], self.unsure.len() > n)
    }
}

/// `work` as it is known once the thread was, or is, not followed for a time: whose work each
/// subagent does is to be asked for (`whose_kid`).
pub(super) fn missed(work: &mut [CodexWork]) {
    for w in work.iter_mut().filter(|w| w.agent) {
        w.missed = true;
    }
}

/// Devices are told of `unsure`: the next End ends it.
pub(super) fn tell(work: &mut Vec<CodexWork>, unsure: &[Unsure]) {
    for u in unsure {
        match work.iter_mut().find(|w| w.id == u.id) {
            Some(w) => w.told = true,
            None => work.push(CodexWork {
                id: u.id.clone(),
                turn: if u.turn { u.id.clone() } else { String::new() },
                owner: WorkOwner::Unsure,
                agent: u.agent,
                told: true,
                missed: false,
            }),
        }
    }
}

/// Ends all that runs of the session in its thread: its turn, its commands and its
/// subagents, until a look finds nothing of them. What is the Mac's, or may be, is left, and
/// said. Asked over `rpc` first, if there is a connection, and once more over a connection of
/// its own if that fails.
pub(super) async fn end(
    rpc: Option<Rpc>,
    connector: &dyn Connector,
    cwd: &str,
    known: &mut Known,
) -> Result<Left, Text> {
    if let Some(rpc) = rpc {
        match end_all(&rpc, known).await {
            Ok(left) => return Ok(left),
            Err(why) => {
                tracing::warn!(thread = known.last.thread, %why, "Codex's work isn't known to have ended; asking on a new connection");
            }
        }
    }
    let rpc = Rpc::open(connector, cwd).await?;
    end_all(&rpc, known).await
}

async fn end_all(rpc: &Rpc, known: &mut Known) -> Result<Left, Text> {
    let by = Instant::now() + END_WAIT;
    // Since when nothing but what isn't told was found.
    let mut only_unsure: Option<Instant> = None;
    loop {
        let (ended, left) = look(rpc, known).await?;
        if ended {
            only_unsure = None;
        } else if left.unsure.is_empty() {
            return Ok(left);
        } else if only_unsure.get_or_insert_with(Instant::now).elapsed() >= UNSURE_WAIT {
            // Codex lists a command a moment before it says that it started, and a turn
            // before its message: not told yet by now, it won't be.
            return Ok(left);
        }
        if Instant::now() >= by {
            return Err(Text::codex_still_runs());
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
}

/// A subagent that runs a turn or a command, as it was found.
struct Kid {
    id: String,
    /// It, then each subagent it is under, up to the one the thread itself started.
    line: Vec<String>,
    runs: bool,
    commands: Vec<Value>,
    name: String,
    /// `name` is one, and not its id.
    named: bool,
    role: String,
    /// When it was started (s since the epoch).
    started: Option<i64>,
}

impl Kid {
    /// The subagent the thread itself started, which it is or is under: it says whose.
    fn top(&self) -> &str {
        self.line.last().map_or(&self.id, |t| t)
    }
}

/// The subagents of `thread` that run something.
async fn busy_kids(rpc: &Rpc, thread: &str) -> Result<Vec<Kid>, Fault> {
    let all = rpc.subagents(thread).await?;
    let parents: HashMap<&str, &str> = all
        .iter()
        .filter_map(|k| Some((str_of(k, "id")?, str_of(k, "parentThreadId")?)))
        .collect();
    let mut out = Vec::new();
    for kid in &all {
        let Some(id) = str_of(kid, "id") else {
            continue;
        };
        // One that isn't open runs nothing, but one under it may.
        if status(kid) == Some("notLoaded") {
            continue;
        }
        let commands = rpc.terminals(id).await?;
        let runs = status(kid) == Some("active");
        if !runs && commands.is_empty() {
            continue;
        }
        let mut line = vec![id.to_owned()];
        while line.len() <= all.len()
            && let Some(p) = parents.get(line[line.len() - 1].as_str())
            && *p != thread
        {
            line.push((*p).to_owned());
        }
        out.push(Kid {
            id: id.to_owned(),
            line,
            started: kid.get("createdAt").and_then(Value::as_i64),
            runs,
            commands,
            named: name_of(kid).is_some(),
            name: name_of(kid).unwrap_or_else(|| id.to_owned()),
            role: kid
                .pointer("/source/subAgent/thread_spawn/agent_role")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        });
    }
    Ok(out)
}

/// Whose the work is that subagent `kid` does now. One the session's turn started may do work the
/// Mac gave it since. While the daemon follows the thread it hears of that. After a time it
/// didn't (`CodexWork::missed`), Codex is asked: whose turn the subagent's own came of
/// (`rootTurnId`), and whether a turn of another client's since gave it more, which goes into the
/// turn it runs. What Codex doesn't tell is unsure. Also the turn of the subagent's this was told
/// by, if it was asked for.
async fn whose_kid(
    rpc: &Rpc,
    known: &mut Known,
    kid: &Kid,
) -> Result<(WorkOwner, Option<String>), Fault> {
    let whose = known.now().await.clone();
    let by = whose.of(kid.top());
    if by != WorkOwner::Ours {
        return Ok((by, None));
    }
    // One on the way to it may be another's too.
    let others = |id: &String| whose.entry(id).is_some() && whose.of(id) != WorkOwner::Ours;
    if kid.line.iter().any(others) {
        return Ok((WorkOwner::Unsure, None));
    }
    if whose.entry(kid.top()).is_none_or(|w| w.told || !w.missed) {
        return Ok((by, None));
    }
    let of = |id: &str, n: usize| json!({"threadId": id, "limit": n, "sortDirection": "desc", "itemsView": "summary"});
    let r = rpc.call("thread/turns/list", of(&kid.id, 20)).await?;
    let none = Vec::new();
    let mut turns = &r.get("data").and_then(Value::as_array).unwrap_or(&none)[..];
    if kid.commands.is_empty() {
        // Else they may be of a turn before.
        turns = &turns[..turns.len().min(1)];
    }
    let latest = turns
        .first()
        .and_then(|t| str_of(t, "id"))
        .map(str::to_owned);
    let roots: Option<Vec<&str>> = turns.iter().map(|t| str_of(t, "rootTurnId")).collect();
    let Some(roots) = roots.filter(|r| !r.is_empty()) else {
        return Ok((WorkOwner::Unsure, latest));
    };
    // The thread's turns, newest first, back to the first of those the work came of.
    let mut left: HashSet<&str> = roots.iter().copied().collect();
    let (mut others, mut cursor) = (false, None::<Value>);
    for _ in 0..PAGES {
        let mut p = of(&whose.thread, 50);
        if let Some(c) = cursor.take() {
            p["cursor"] = c;
        }
        let r = rpc.call("thread/turns/list", p).await?;
        for t in r
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let id = str_of(t, "id").unwrap_or_default();
            let owner = known.of_turn(t);
            if left.remove(id) {
                if owner == WorkOwner::Mac && id == roots[0] && kid.commands.is_empty() {
                    return Ok((WorkOwner::Mac, latest));
                }
                others |= owner != WorkOwner::Ours;
            } else if !others && owner != WorkOwner::Ours {
                others = gave(rpc, &whose.thread, id, &kid.line).await?;
            }
            if left.is_empty() {
                let by = if others {
                    WorkOwner::Unsure
                } else {
                    WorkOwner::Ours
                };
                return Ok((by, latest));
            }
        }
        cursor = r.get("nextCursor").filter(|c| !c.is_null()).cloned();
        if cursor.is_none() {
            break;
        }
    }
    Ok((WorkOwner::Unsure, latest))
}

/// Whether turn `turn` of `thread` gave one of the subagents `kids` work, or may have.
async fn gave(rpc: &Rpc, thread: &str, turn: &str, kids: &[String]) -> Result<bool, Fault> {
    let p = json!({"threadId": thread, "turnId": turn, "limit": 100, "deferImages": true});
    let items = match rpc.list("thread/items/list", p).await {
        Err(Fault::Refused(_)) => return Ok(true),
        r => r?,
    };
    Ok(items.iter().filter_map(|i| i.get("item")).any(|i| {
        ["item/started", "item/completed"]
            .iter()
            .flat_map(|m| super::subagents_of(m, i))
            .any(|(id, _)| kids.contains(&id))
    }))
}

/// Ends subagent `kid`, the session's: its turn, and the commands it was found with. Asked
/// right before each request whether it still is. `by`: the turn that was told to be the
/// session's, if it was asked for: another begun since isn't ended.
async fn end_kid(rpc: &Rpc, known: &mut Known, kid: &Kid, by: Option<&str>) -> Result<(), Fault> {
    let still = |w: &Whose, id: &str| w.of(id) == WorkOwner::Ours;
    if kid.runs
        && let Some(turn) = rpc.turn(&kid.id).await?
        && by.is_none_or(|by| str_of(&turn, "id") == Some(by))
        && still(known.now().await, kid.top())
    {
        rpc.interrupt(&kid.id, str_of(&turn, "id").unwrap_or_default())
            .await?;
    }
    for c in &kid.commands {
        if still(known.now().await, kid.top()) {
            rpc.terminate(&kid.id, c).await?;
        }
    }
    Ok(())
}

/// One look at what runs: what is the session's is told to end (whether anything was), and
/// what is left is said.
async fn look(rpc: &Rpc, known: &mut Known) -> Result<(bool, Left), Fault> {
    let thread = known.last.thread.clone();
    let (mut ended, mut left) = (false, Left::default());
    let read = rpc
        .call(
            "thread/read",
            json!({"threadId": thread, "includeTurns": false}),
        )
        .await;
    let active = match &read {
        Ok(r) => r.get("thread").and_then(status) == Some("active"),
        Err(f) if f.gone() => false,
        Err(_) => return read.map(|_| (false, left)),
    };
    if active {
        match rpc.turn(&thread).await? {
            Some(t) => {
                let id = str_of(&t, "id").unwrap_or_default().to_owned();
                match known.now().await.of_turn(&t) {
                    WorkOwner::Ours => {
                        rpc.interrupt(&thread, &id).await?;
                        ended = true;
                    }
                    WorkOwner::Mac => left.mac = true,
                    WorkOwner::Unsure => left.unsure.push(Unsure {
                        id,
                        turn: true,
                        agent: false,
                        what: String::new(),
                    }),
                }
            }
            // It began or ended just now: looked at again.
            None => ended = true,
        }
    }
    for kid in busy_kids(rpc, &thread).await? {
        let (by, turn) = whose_kid(rpc, known, &kid).await?;
        match by {
            WorkOwner::Ours => {
                end_kid(rpc, known, &kid, turn.as_deref()).await?;
                ended = true;
            }
            WorkOwner::Mac => left.mac = true,
            // Said once, by the one the thread started.
            WorkOwner::Unsure if left.unsure.iter().any(|u| u.id == kid.top()) => {}
            WorkOwner::Unsure => left.unsure.push(Unsure {
                id: kid.top().to_owned(),
                turn: false,
                agent: true,
                what: kid.name,
            }),
        }
    }
    for t in rpc.terminals(&thread).await? {
        let Some(item) = str_of(&t, "itemId") else {
            continue;
        };
        match known.now().await.of(item) {
            WorkOwner::Ours => {
                rpc.terminate(&thread, &t).await?;
                ended = true;
            }
            WorkOwner::Mac => left.mac = true,
            WorkOwner::Unsure => left.unsure.push(Unsure {
                id: item.to_owned(),
                turn: false,
                agent: false,
                what: str_of(&t, "command").unwrap_or_default().to_owned(),
            }),
        }
    }
    Ok((ended, left))
}

/// Ends commands `items`, which a stopped turn was waiting for: nothing else is.
pub(super) async fn after_stop(rpc: Rpc, thread: &str, items: &[String]) -> Result<(), Text> {
    let by = Instant::now() + END_WAIT;
    loop {
        let mut found = false;
        for t in rpc.terminals(thread).await? {
            if str_of(&t, "itemId").is_some_and(|id| items.iter().any(|i| i == id)) {
                rpc.terminate(thread, &t).await?;
                found = true;
            }
        }
        if !found {
            return Ok(());
        }
        if Instant::now() >= by {
            return Err(Text::codex_still_runs());
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
}

/// What a device was shown of a subagent that runs: a stop ends that, and no work it is given
/// later.
#[derive(Debug, Clone, Default)]
pub(super) struct Shown {
    /// Its latest turn, over or not.
    pub turn: Option<String>,
    /// Its commands, by their items.
    pub items: Vec<String>,
}

/// Ends commands and subagents `ids` of `thread`, as the user asked: of each subagent, and of
/// those under it, the turn and commands it was `shown` with, and what that turn started since.
/// Asked again right before each is ended. With `known`, only what is the session's then: work
/// given to one at the Mac meanwhile makes it both's.
pub(super) async fn stop_tasks(
    rpc: &Rpc,
    thread: &str,
    ids: &[String],
    mut shown: HashMap<String, Shown>,
    mut known: Option<&mut Known>,
) -> Result<(), Text> {
    async fn ours(known: &mut Option<&mut Known>, id: &str) -> bool {
        match known {
            Some(k) => k.now().await.owner(id) == WorkOwner::Ours,
            None => true,
        }
    }
    let by = Instant::now() + END_WAIT;
    loop {
        let mut found = false;
        for kid in busy_kids(rpc, thread).await? {
            if !kid.line.iter().any(|k| ids.contains(k)) {
                continue;
            }
            // Read after its commands were listed: while its turn is the same one, they are of
            // that turn or an earlier one.
            let turn = rpc.latest(&kid.id).await?;
            let id = |t: &Option<Value>| {
                let id = t.as_ref().and_then(|t| str_of(t, "id"));
                id.map(str::to_owned)
            };
            if !shown.contains_key(&kid.id) {
                // Started since: it is of what is being ended while the one that started it does
                // the work it was shown with.
                let above = kid.line[1..].iter().find(|p| shown.contains_key(*p));
                if let Some(above) = above {
                    let still = id(&rpc.latest(above).await?) == shown[above].turn;
                    if !still {
                        continue;
                    }
                }
                let its = Shown {
                    turn: id(&turn),
                    items: Vec::new(),
                };
                shown.insert(kid.id.clone(), its);
            }
            let its = shown.get_mut(&kid.id).expect("there");
            let same = id(&turn) == its.turn;
            let item = |c: &Value| str_of(c, "itemId").unwrap_or_default().to_owned();
            if same {
                its.items.extend(kid.commands.iter().map(item));
            }
            let runs = turn.filter(|t| same && str_of(t, "status") == Some("inProgress"));
            let left: Vec<&Value> = kid
                .commands
                .iter()
                .filter(|c| its.items.contains(&item(c)))
                .collect();
            if runs.is_none() && left.is_empty() {
                continue;
            }
            if !ours(&mut known, kid.top()).await {
                return Err(Text::task_of_mac());
            }
            if let Some(k) = &mut known
                && whose_kid(rpc, k, &kid).await?.0 != WorkOwner::Ours
            {
                return Err(Text::task_of_mac());
            }
            found = true;
            if let Some(t) = &runs {
                // By its id: Codex ends no other.
                rpc.interrupt(&kid.id, str_of(t, "id").unwrap_or_default())
                    .await?;
            }
            for c in left {
                if ours(&mut known, kid.top()).await {
                    rpc.terminate(&kid.id, c).await?;
                }
            }
        }
        for t in rpc.terminals(thread).await? {
            if let Some(id) = str_of(&t, "itemId").filter(|id| ids.iter().any(|i| i == id)) {
                if !ours(&mut known, id).await {
                    return Err(Text::task_of_mac());
                }
                rpc.terminate(thread, &t).await?;
                found = true;
            }
        }
        if !found {
            return Ok(());
        }
        if Instant::now() >= by {
            return Err(Text::codex_still_runs());
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
}

/// What subagent `kid` did and said in its last turn. `None`: Codex doesn't say.
pub(super) async fn said(rpc: &Rpc, kid: &str, redactor: &Redactor) -> Option<Raw> {
    let r = rpc
        .call(
            "thread/turns/list",
            json!({"threadId": kid, "limit": 1, "sortDirection": "desc", "itemsView": "full"}),
        )
        .await
        .ok()?;
    Some(said_in(r.pointer("/data/0/items")?.as_array()?, redactor))
}

/// What a subagent did and said, by the items of its turn.
pub(super) fn said_in(items: &[Value], redactor: &Redactor) -> Raw {
    let (mut calls, mut said) = (Vec::new(), None);
    for item in items {
        if let Some((tool, mut input)) = super::tool_of(item) {
            // Whole: a cut would hide the start of a secret, or its end.
            redactor.value(&mut input);
            calls.push(crate::diff::tool_summary(&tool, &input));
        } else if str_of(item, "type") == Some("agentMessage") {
            said = str_of(item, "text").filter(|t| !t.trim().is_empty());
        }
    }
    Raw {
        text: crate::tasks::agent_page(&calls, said),
        cut: false,
    }
}

/// Page `page` of what subagent `kid` did and said, with what it does now (`doing`), which Codex
/// lists only once it is over. `None`: Codex doesn't say.
pub(super) async fn log(
    rpc: &Rpc,
    kid: &str,
    doing: Vec<Entry>,
    page: &Page,
    runs: bool,
    redactor: &Redactor,
) -> Option<Log> {
    // From the latest back, as far as the page needs.
    let mut back: Vec<Entry> = Vec::new();
    let mut cursor = Value::Null;
    // An earlier page is looked for from the end each time.
    let limit = match page {
        Page::Before(_) => 200,
        _ => ITEMS + 1,
    };
    for _ in 0..PAGES {
        let r = rpc
            .call(
                "thread/items/list",
                json!({"threadId": kid, "limit": limit, "sortDirection": "desc",
                       "cursor": cursor}),
            )
            .await
            .ok()?;
        back.extend(r.get("data")?.as_array()?.iter().filter_map(entry_of));
        cursor = r.get("nextCursor").cloned().unwrap_or(Value::Null);
        let found = |id: &str| back.iter().position(|e| e.id == id);
        let enough = match page {
            Page::Last => back.len() > ITEMS,
            Page::After(id) => back.len() > ITEMS || found(id).is_some(),
            Page::Before(id) => found(id).is_some_and(|n| back.len() - n > ITEMS + 1),
        };
        if enough || cursor.is_null() {
            break;
        }
    }
    back.reverse();
    for e in doing {
        if !back.iter().any(|b| b.id == e.id) {
            // Where it began, so that it stays there once it is over.
            let later = |b: &Entry| e.at.is_some() && b.at > e.at;
            let at = back.iter().position(later).unwrap_or(back.len());
            back.insert(at, e);
        }
    }
    Some(page_of(&back, !cursor.is_null(), page, runs, redactor))
}

/// What item `e.item` of turn `e.turnId` says, as `thread/items/list` and `item/started` have
/// it.
pub(super) fn entry_of(e: &Value) -> Option<Entry> {
    let item = e.get("item")?;
    let s = |k: &str| str_of(item, k);
    let status = s("status").unwrap_or("completed");
    let tool = |name: &str, input: Value, given: Value| What::Tool {
        name: name.to_owned(),
        input,
        result: (status != "inProgress").then(|| {
            let ok = status == "completed" && crate::diff::tool_ok(name, &given);
            (ok, given)
        }),
    };
    let what = match s("type")? {
        "agentMessage" | "plan" => {
            What::Text(s("text").filter(|t| !t.trim().is_empty())?.to_owned())
        }
        "userMessage" => {
            let parts = item.get("content")?.as_array()?;
            let texts: Vec<&str> = parts.iter().filter_map(|p| str_of(p, "text")).collect();
            What::Prompt(Some(texts.join("\n")).filter(|t| !t.trim().is_empty())?)
        }
        "dynamicToolCall" => tool(
            s("tool").unwrap_or("tool"),
            item.get("arguments").cloned().unwrap_or(Value::Null),
            item.get("contentItems").cloned().unwrap_or(Value::Null),
        ),
        "collabAgentToolCall" => tool(
            s("tool").unwrap_or("agent"),
            json!({"prompt": s("prompt")}),
            Value::Null,
        ),
        "imageView" => tool("view_image", json!({"path": s("path")}), Value::Null),
        _ => {
            let (name, input) = super::tool_of(item)?;
            let given = super::tool_response(&name, item);
            tool(&name, input, given)
        }
    };
    let ms = |v: &Value| v.get("startedAtMs").and_then(Value::as_i64);
    Some(Entry {
        id: format!("{}/{}", str_of(e, "turnId")?, s("id")?),
        at: ms(e).or_else(|| ms(item)),
        what,
    })
}

/// What a subagent is called: the last part of its path (`/root/tests`) is the agent's name for
/// its task. One without a path is called by the first line of what it was told to do.
pub(super) fn name_of(kid: &Value) -> Option<String> {
    let path = kid.pointer("/source/subAgent/thread_spawn/agent_path");
    let told = str_of(kid, "preview").and_then(|t| t.lines().find(|l| !l.trim().is_empty()));
    path.and_then(Value::as_str)
        .and_then(|p| p.rsplit('/').next())
        .filter(|n| !n.is_empty())
        .or(str_of(kid, "name").filter(|n| !n.is_empty()))
        .or(told)
        .map(|n| n.trim().to_owned())
}

/// What thread `thread` has running besides its turn, as a list of background tasks
/// (`Engine::owned_background`): its commands, and the subagents that run a turn or a
/// command, with the ids `Whose::work` knows them by. One whose work wasn't followed for a time
/// comes with whose it is (`settled`).
pub(super) async fn running(
    rpc: &Rpc,
    thread: &str,
    known: &mut Known,
) -> Result<Vec<Value>, Text> {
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
                "command": str_of(t, "command"),
            }))
        })
        .collect();
    for kid in busy_kids(rpc, thread).await? {
        // What a stop of it is to end.
        let turn = rpc.latest(&kid.id).await?;
        let items: Vec<_> = kid.commands.iter().map(|c| c.get("itemId")).collect();
        let missed = known.now().await.entry(kid.top()).is_some_and(|w| w.missed);
        // Not told now, it is asked for again.
        let settled = match missed {
            true => whose_kid(rpc, known, &kid).await.ok().map(|(by, _)| by),
            false => None,
        };
        out.push(json!({
            "settled": settled,
            "id": kid.id,
            "turn": turn.as_ref().and_then(|t| t.get("id")),
            "items": items,
            // The one the thread started, which it is or is under (`Whose::work` knows that one).
            "top": kid.top(),
            "started_at": kid.started.map(|s| s * 1000),
            "type": "subagent",
            "status": "running",
            // One just started may have no name yet: its id says nothing.
            "description": if kid.named { &kid.name } else { "" },
            "agent_type": kid.role,
        }));
    }
    Ok(out)
}
