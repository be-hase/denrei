//! Codex threads the daemon runs for sessions launched from a device
//! (docs/spec/02-agent-adapters.md#codex-1). The thread is on the user's resident Codex
//! app-server, which a terminal at the Mac uses too: the daemon is one more JSON-RPC client of
//! it, over `codex app-server proxy`. One driver task per run opens the thread
//! (`thread/start` or `thread/resume`), turns what Codex reports into the hook calls the
//! engine knows (`control::run_hook`), and what the engine decides into
//! requests: instructions as `turn/start` with the settings of the launch, approvals as
//! answers to Codex's requests, a stop as `turn/interrupt`, `/compact` as
//! `thread/compact/start`. A thread the daemon no longer needs is unsubscribed from, and
//! stays Codex's; what the session left running in it is ended first (`work`).

mod tasks;
mod work;
mod worktree;

pub use work::Unsure;

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::process::Stdio;
use std::time::{Duration, Instant};

use denrei_proto::text::UnsafeMode;
use denrei_proto::{Agent, LaunchSettings, Text};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

use super::{DENIED_CLOSED, ToDriver, dir_unchanged, lock, sleep_until};
use crate::control::{SharedEngine, run_hook};
use crate::engine::{
    AllowCheck, CodexStart, Delivery, HookReply, PermOutcome, StopPoll, StopWait, WaitSignal,
    permission_output,
};
use crate::store::{CodexWork, WorkOwner};

/// The oldest Codex the driver is known to work with: its app-server's requests and
/// notifications as docs/spec/02-agent-adapters.md#codex-1 describes them.
pub const CODEX_MINIMUM: &str = "0.179.0";

/// A connection to Codex's app-server: JSON-RPC messages out and in. It closes when `tx` is
/// dropped; `rx` ends when the app-server closes it.
pub struct Conn {
    pub tx: mpsc::UnboundedSender<String>,
    pub rx: mpsc::UnboundedReceiver<String>,
}

/// Opens connections to Codex's app-server (a fake one in tests).
pub trait Connector: Send + Sync {
    fn connect(&self, cwd: String) -> Pin<Box<dyn Future<Output = Result<Conn, Text>> + Send>>;
}

/// The user's resident Codex app-server, started if it doesn't run
/// (`codex app-server daemon start`), reached through `codex app-server proxy`, which
/// bridges its control socket to a pipe.
pub struct AppServer {
    pub bins: crate::launch::Bins,
}

impl Connector for AppServer {
    fn connect(&self, cwd: String) -> Pin<Box<dyn Future<Output = Result<Conn, Text>> + Send>> {
        let bin = self.bins.get(Agent::Codex);
        Box::pin(async move {
            let Some(bin) = bin else {
                return Err(Text::command_not_found("codex"));
            };
            crate::launch::codex::start_local(&bin, &cwd).await?;
            let mut proxy = tokio::process::Command::new(&bin);
            proxy
                .args(["app-server", "proxy"])
                .current_dir(&cwd)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            crate::agent_env::give(&mut proxy);
            crate::paths::user_umask(&mut proxy);
            let mut child = proxy.spawn().map_err(|e| Text::plain(e.to_string()))?;
            let (Some(out), Some(input)) = (child.stdout.take(), child.stdin.take()) else {
                return Err(Text::it_failed());
            };
            let (ws, _) =
                tokio_tungstenite::client_async("ws://localhost/", tokio::io::join(out, input))
                    .await
                    .map_err(|e| Text::plain(format!("codex app-server proxy: {e}")))?;
            let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
            let (in_tx, in_rx) = mpsc::unbounded_channel::<String>();
            tokio::spawn(async move {
                // The proxy lives as long as the connection: killed when this ends.
                let _child = child;
                let (mut sink, mut stream) = ws.split();
                loop {
                    tokio::select! {
                        m = stream.next() => match m {
                            Some(Ok(Message::Text(t))) => {
                                if in_tx.send(t.to_string()).is_err() {
                                    break;
                                }
                            }
                            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                            Some(Ok(_)) => {}
                        },
                        line = out_rx.recv() => match line {
                            Some(line) => {
                                if sink.send(Message::text(line)).await.is_err() {
                                    break;
                                }
                            }
                            None => {
                                let _ = sink.send(Message::Close(None)).await;
                                break;
                            }
                        },
                    }
                }
            });
            Ok(Conn {
                tx: out_tx,
                rx: in_rx,
            })
        })
    }
}

/// How long connecting to the app-server has (its start included).
const CONNECT_WAIT: Duration = Duration::from_secs(30);
/// How long a request of the driver's waits for its answer.
#[cfg(not(test))]
const CALL_WAIT: Duration = Duration::from_secs(60);
#[cfg(test)]
const CALL_WAIT: Duration = Duration::from_millis(1500);
/// How long the client that gave a thread a tool of its own (the ChatGPT app) has to answer a call
/// of it in a turn of the daemon's: it may not be there.
#[cfg(not(test))]
const TOOL_WAIT: Duration = Duration::from_secs(60);
#[cfg(test)]
const TOOL_WAIT: Duration = Duration::from_millis(700);
/// And once a call wasn't answered, or in a copy, which the app doesn't have: one after the other
/// would hold a turn up for minutes.
#[cfg(not(test))]
const TOOL_WAIT_AGAIN: Duration = Duration::from_secs(5);
#[cfg(test)]
const TOOL_WAIT_AGAIN: Duration = Duration::from_millis(100);
/// How long a thread has been idle when it is let go of for the ChatGPT app.
const WANTED_AFTER: Duration = Duration::from_millis(300);
/// How long Codex has to unload a thread it was told to free at once (after a second).
const UNLOAD_WAIT: Duration = Duration::from_millis(1500);
/// How long `thread/unsubscribe` has when the daemon lets a thread go.
const CLOSE_WAIT: Duration = Duration::from_secs(5);
/// The waits between tries to connect again after the connection was lost.
const RECONNECT: [Duration; 5] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(16),
];

/// Reads of which turn runs that may fail in a row before the run goes.
const RECONCILE_TRIES: u32 = 3;

/// How many of the latest turns a read of which turn runs lists: the latest is the one that
/// runs, if one does, and the others tell what Codex sent meanwhile of a turn before it.
const READ_TURNS: u64 = 8;

/// How many times the turns are read again for the message that opened a turn whose owner
/// isn't settled (`Call::Opening`): once more if the first read lists none of its messages yet.
const OPENING_READS: u8 = 2;

/// How many commands and subagents a launch keeps whose they are.
const MAX_WORK: usize = 200;

/// How long an instruction being started has to be answered before End goes on without.
#[cfg(not(test))]
const STARTING_WAIT: Duration = Duration::from_secs(5);
#[cfg(test)]
const STARTING_WAIT: Duration = Duration::from_millis(300);
/// The wait between End's two tries when no run follows the thread.
#[cfg(not(test))]
const END_AGAIN: Duration = Duration::from_secs(2);
#[cfg(test)]
const END_AGAIN: Duration = Duration::from_millis(50);

/// What the driver hears from its helpers.
enum Event {
    /// A request a helper makes on the driver's connection.
    Ask(work::Ask),
    /// What the thread has running besides its turn was read (`Thread::ask_work`). `first`:
    /// the first time since the thread was opened; `idle`: to let go of the thread if
    /// nothing is.
    Work {
        first: bool,
        idle: bool,
        /// `Thread::turns` when it was asked.
        turns: u64,
        r: Result<Vec<Value>, Text>,
    },
    /// A helper asks whose the thread's work is now.
    Whose(oneshot::Sender<work::Whose>),
    /// The command a stopped turn waited for has ended, or not.
    Stopped(Result<(), Text>),
    /// The background tasks a device stopped were ended (`Some`: who asked), or weren't.
    TasksStopped(tasks::Stop, Option<oneshot::Sender<()>>),
    /// What the thread ran of the session has ended (with what was left), or not.
    Ended(Result<work::Left, Text>),
    /// The `Stop` waiter's signal.
    Wake(u64),
    Released(u64),
    /// A device's decision on approval `key`, for Codex's request `request` (`None`: closed
    /// without one).
    Decided {
        request: String,
        key: u64,
        outcome: Option<PermOutcome>,
    },
}

/// A request of the driver's, by what it is for.
#[derive(Debug, Clone)]
enum Call {
    Init,
    Read,
    Start,
    /// `config/read` before the thread is opened again: the permission profile the user's
    /// configuration starts conversations with.
    Config,
    /// `thread/start` of a thread nothing keeps, for the sandbox that profile makes.
    Own,
    /// A copy: `thread/read` of the original, for what it runs with and its name.
    Source,
    /// A copy: `thread/turns/list` of the original, for what was said in it and whether a turn
    /// runs.
    SourceTurns,
    /// A copy: `thread/start` of a thread nothing keeps, for the approval policy and sandbox
    /// a new thread has.
    Defaults,
    Resume,
    Name,
    /// One whose answer nothing waits for.
    Other,
    /// `thread/read` right before an instruction is sent: for offer `offer`
    /// (`Thread::offers`), with `turns` turns begun or ended as it was sent.
    Check {
        offer: u64,
        turns: u64,
    },
    /// The settings of the launch, set on the thread before `/compact`.
    Prepare {
        command_id: String,
    },
    Turn {
        command_id: String,
    },
    /// `thread/turns/list` to find the user message that opened turn `turn`, unsure, a later
    /// message of which names the instruction.
    Opening {
        turn: String,
    },
    Compact {
        command_id: String,
    },
    /// `thread/read` right before `thread/compact/start`, after the settings were set.
    Verify {
        command_id: String,
    },
    /// `thread/read` after `turn/start` or `thread/compact/start` went unanswered.
    /// `turns`: `Thread::turns` when it was sent.
    Recover {
        command_id: String,
        turns: u64,
    },
    /// `thread/turns/list` for the turn that runs: which one it is, and whose. `turns`:
    /// `Thread::turns` when it was sent.
    Running {
        /// The daemon's instruction it may be (a `turn/start` that went unanswered).
        command_id: Option<String>,
        turns: u64,
    },
    Interrupt {
        turn_gen: i64,
    },
    Unsubscribe,
    /// `thread/resume` of a thread let go of, for Codex to unload it sooner.
    Rejoin,
}

impl Owner {
    fn as_str(self) -> &'static str {
        match self {
            Owner::Ours => "ours",
            Owner::Mac => "mac",
            Owner::Unknown => "unknown",
            Owner::Unsure => "unsure",
        }
    }

    fn of_work(self) -> WorkOwner {
        match self {
            Owner::Ours => WorkOwner::Ours,
            Owner::Mac => WorkOwner::Mac,
            Owner::Unknown | Owner::Unsure => WorkOwner::Unsure,
        }
    }

    fn parse(s: &str) -> Owner {
        match s {
            "ours" => Owner::Ours,
            "mac" => Owner::Mac,
            "unknown" => Owner::Unknown,
            _ => Owner::Unsure,
        }
    }
}

/// Who started a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    /// The daemon (an instruction or `/compact`): its `turn/start` named this turn.
    Ours,
    /// Another client of the thread (a terminal at the Mac). Its turn runs with the
    /// settings that client gave it; the daemon mirrors it.
    Mac,
    /// Started while the daemon's `turn/start` was unanswered: not told yet. Requests
    /// of it wait (`Thread::parked`).
    Unknown,
    /// Maybe the instruction's, maybe a turn of the Mac's the instruction was folded into:
    /// not told by the message that opened it (it ended, or was read, before one came). Its
    /// requests are shown, and nothing is answered for anyone. The requests of any turn
    /// whose owner isn't settled (`Turn::verified`) are handled so.
    Unsure,
}

/// A turn of the thread the driver follows.
struct Turn {
    /// Codex's id of it (`None`: found running as the thread was opened again, until a
    /// notification of it names it).
    id: Option<String>,
    owner: Owner,
    /// The engine shows it running already (it was given its prompt).
    shown: bool,
    /// The last reply Codex gave in it.
    last_text: Option<String>,
    /// The text of its first user message, once it came.
    prompt: Option<String>,
    /// The driver had its start on the connection it has now, so the first user message of
    /// it that comes is the one that opened it: only that one tells whose it is.
    opened: bool,
    /// How many times the turns were read again to find the message that opened it
    /// (`Call::Opening`): at most `OPENING_READS`.
    reads: u8,
    /// Whose it is was settled by a fact, not a guess: the message that opened it (as it
    /// came after its start on this connection, or as Codex lists it), its compaction item,
    /// or Codex's answer to the daemon's `turn/start` naming it before any other turn
    /// started. Until then its generation is provisional: a device's stop of it isn't sent,
    /// and none of its requests is answered for anyone (`Thread::owner_of`).
    verified: bool,
    /// It shows under a generation of its own, begun with its prompt (`ensure_shown`), not
    /// under the instruction's.
    own: bool,
    /// It ran already as the thread was opened for the first time: what it said until then is
    /// read from the rollout, after its prompt.
    joined: bool,
}

/// An approval Codex asked for, shown on devices.
struct Asking {
    key: u64,
    /// The JSON-RPC id to answer.
    id: Value,
    /// The item it is for.
    item: Option<String>,
    /// Whose turn asked.
    owner: Owner,
    /// The turn it is of, by Codex's id.
    turn: Option<String>,
    /// It is a subagent's: its thread, and its own turn, which the request ends with.
    agent: Option<(String, String)>,
}

/// A call of a tool that another client gave the thread (`item/tool/call`), which Codex asks every
/// client for: the first answer counts.
struct ToolCall {
    /// The JSON-RPC id to answer.
    id: Value,
    /// Its item, which ends once it is answered.
    item: String,
    /// The thread it is of, a subagent's maybe, and the turn.
    thread: String,
    turn: String,
    due: Instant,
}

/// A device's decision sent to Codex, until Codex's item says which answer counted.
struct Answered {
    key: u64,
    item: Option<String>,
    accepted: bool,
}

/// The permission profile the user's configuration starts conversations with, one of the user's
/// own (`launch::codex::users_profile`).
struct Own {
    id: String,
    /// The sandbox Codex says it makes: where it writes, and whether it has network, but not what
    /// it denies.
    sandbox: Value,
}

/// What a copy needs of the thread it is made of (`Call::Source` and after).
struct Source {
    thread: String,
    title_of: Option<String>,
    path: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    exchanges: Vec<crate::engine::CopiedTurn>,
    earlier: bool,
    /// A turn runs in it, which isn't in the copy.
    running: bool,
    /// The last turn the copy has, so that none begun meanwhile is in it. None when that one was
    /// left unfinished: Codex takes only one that ended.
    last: Option<String>,
    /// The turn that runs in it, for the copy to stop before when there is no `last`.
    before: Option<String>,
    /// The approval policy and sandbox of a new thread.
    defaults: (Value, Value),
}

struct Thread {
    engine: SharedEngine,
    /// `$CODEX_HOME`.
    codex: std::path::PathBuf,
    /// The session's key (`launch:<id>` until a new thread is bound).
    sid: String,
    launch: String,
    run: u64,
    /// Codex's thread id (empty until a new one is started).
    thread: String,
    bound: bool,
    /// A new thread made as a copy of this one, until it is bound.
    source: Option<Source>,
    /// Why a copy that was made isn't used, while it is deleted again.
    failed_copy: Option<Text>,
    cwd: String,
    title: Option<String>,
    settings: LaunchSettings,
    allow_unsafe: bool,
    check_idle: bool,
    /// A thread opened again: what its rollout has that the session didn't mirror is caught
    /// up as it first opens (`super::catch_up`).
    catch_up: bool,
    /// The thread's rollout.
    path: Option<String>,
    /// What the thread runs with, as Codex last said.
    model: String,
    effort: Option<String>,
    approval: Value,
    sandbox: Value,
    /// The user's own permission profile the thread runs with, as Codex said when it opened it.
    active: Option<String>,
    /// The one the user's configuration starts conversations with, read as the thread is opened.
    own: Option<Own>,
    /// What the session's directory is (`launch::dir_identity`): as the launch keeps it from
    /// when it was bound, or for a new worktree as made. Each instruction is sent only while
    /// it is still that directory.
    dir: Option<crate::launch::DirId>,
    /// The connection's sending side, while it is up.
    tx: Option<mpsc::UnboundedSender<String>>,
    /// Codex closed the thread: the connection is let go of, as when it is lost.
    gone: bool,
    next_id: u64,
    calls: HashMap<u64, (Call, Instant)>,
    /// Requests made for a helper, by id.
    asks: HashMap<u64, oneshot::Sender<Result<Value, String>>>,
    turn: Option<Turn>,
    /// An instruction given to Codex (`turn/start` or `thread/compact/start` sent), until
    /// Codex answered it.
    starting: Option<String>,
    /// The id of the turn Codex last answered a `turn/start` of the daemon's with.
    ours_turn: Option<String>,
    /// The instruction of the daemon's last `turn/start` (a user message of it names it).
    sent: Option<String>,
    /// `/compact` taken, from when its settings are set until its turn has ended. Codex's
    /// answer to `thread/compact/start` names no turn, so the turn is taken for the
    /// daemon's once it shows a compaction item, but isn't settled by it.
    compacting: Option<String>,
    /// `thread/compact/start` was sent for `compacting` (not only its settings set): only
    /// a turn that starts after it may be the compaction's.
    compact_sent: bool,
    /// The instruction offered, while the thread is read right before it is sent.
    offered: Option<Delivery>,
    /// Offers made: a read's answer is for the offer it was sent for, never a later one.
    offers: u64,
    /// Turns begun or ended: a read sent before the last of them tells of a thread that
    /// has changed since.
    turns: u64,
    /// The thread's environments, as Codex last named them (`None`: never). Each turn gives
    /// each of them the session's directory.
    environments: Option<Vec<String>>,
    /// The settings `/compact` set on the thread, until it is sent.
    prepared: Option<Value>,
    /// The thread's settings as Codex last gave them on this connection: as it opened the thread,
    /// and each time they changed since. It says nothing when they are set as they are.
    reported: Option<Value>,
    /// It reported them since `prepared` was sent.
    reported_since: bool,
    waiter: Option<u64>,
    /// Codex's requests on devices, by request id.
    asking: HashMap<String, Asking>,
    /// Decisions sent to Codex, by request id, until the item they are for has ended.
    answered: HashMap<String, Answered>,
    /// Calls of another client's tools, until that one answers.
    tool_calls: Vec<ToolCall>,
    /// Nobody seems to be there for them (`TOOL_WAIT_AGAIN`), until one is answered or the Mac
    /// starts a turn.
    tools_unanswered: bool,
    /// Requests of a turn whose owner isn't told yet: handled once it is.
    parked: Vec<(Value, String, Value)>,
    /// Requests left to the Mac in an unsure turn (its id, method and turn), until Codex
    /// resolves them or the turn ends: answered as the daemon's if the turn turns out to be.
    left: Vec<(Value, String, Option<String>)>,
    /// The turns that ended last, by Codex's id: a late word of one (its completion, or the
    /// answer to the `turn/start` that began it) brings none of them back.
    ended: std::collections::VecDeque<String>,
    /// A read of which turn runs (`Call::Running`) is under way: what Codex sends meanwhile
    /// (`held`) is handled once it is answered, so the turn the read names is known first.
    reconciling: bool,
    held: Vec<Value>,
    /// Reads of which turn runs that failed in a row: past `RECONCILE_TRIES` the run goes.
    reads_failed: u32,
    /// A stop that came while the turn wasn't known yet (`reconciling`), or the thread wasn't
    /// open (the connection lost): sent once it is, if the turn is known then by its id and
    /// whose it is; else, or if the run ends first, told to have failed.
    pending_stop: Option<i64>,
    /// The id and owner of the turn the engine was last told the session shows (`None`:
    /// not told yet in this run).
    told_turn: Option<Option<(String, Owner)>>,
    /// A turn is known to have run in the thread: the launch stores so, Codex resumed it,
    /// or one was seen. Only this tells the engine (`told_ran`), and a refusal to open the
    /// thread for no rollout ends the launch only without it.
    ran_known: bool,
    /// The engine was told a turn has run in the thread.
    told_ran: bool,
    /// Tool items under way: the tool and input their `PreToolUse` named.
    items: HashMap<String, (String, Value)>,
    /// Patches of file changes, by item id (an approval of one shows it).
    patches: HashMap<String, String>,
    ev_tx: mpsc::UnboundedSender<Event>,
    idle_since: Option<Instant>,
    /// What the thread's turns started that may outlive them, and whose it is
    /// (`LaunchRec::codex_work`), and as the engine was last told of it. Codex's lists don't
    /// say: each is known from when it started.
    work: Vec<CodexWork>,
    told_work: Vec<CodexWork>,
    /// The turn the engine stored for the session, until the thread is open.
    stored_turn: Option<(String, Owner)>,
    /// The turn of a command typed at the Mac (`!make`), which has no message.
    typed: Option<String>,
    /// Something the session started may have run in the thread before this run opened it
    /// (`Spawn::known`). If not, what runs as it opens is the Mac's.
    known: bool,
    /// What ran besides the turn, as last read: id, and the command if it is one.
    running: HashMap<String, Option<String>>,
    /// It wasn't read yet since this run opened the thread.
    first_work: bool,
    /// A read of it is under way; it is read once more after it.
    asking_work: bool,
    work_again: bool,
    /// ...and lets go of the thread if nothing runs in it.
    again_idle: bool,
    /// The turn a stop's interrupt was sent for: the command it waits for is ended once it is
    /// over. What it has in the background goes on.
    stopped: Option<String>,
    /// How many stopped turns' commands are being ended.
    stopping_work: u32,
    tasks: tasks::Tasks,
    /// Where devices' questions about the background tasks come.
    door: crate::tasks::Door,
    /// The session is being ended (`ToDriver::End`), with `end_by` the time an instruction
    /// still being started has.
    ending: bool,
    end_by: Option<Instant>,
    /// What the thread runs is being ended, for End or before the thread is let go of.
    end_runs: bool,
    /// Let go of only once what the thread runs of the session was ended.
    close_ends: bool,
    /// A turn has run on the thread: Codex has its rollout. One with none can't be resumed
    /// (Codex refuses it, "no rollout found"), so it isn't let go of when idle.
    ran: bool,
    /// The thread is open: initialized, and started or resumed.
    open: bool,
    closing: bool,
    close_by: Option<Instant>,
    /// The user tried to open it in the ChatGPT app, and no device has sent anything since.
    wanted: bool,
    /// It is let go of for that, or for good: Codex is to free it at once.
    free_soon: bool,
    /// It was opened once more for that, and unloads a second after the run lets go.
    rejoined: bool,
    /// Why the run ended, when it did for a fault: reported as its end.
    failure: Option<Text>,
}

/// Runs the Codex thread of `spec` until the engine lets it go, it fails, or the daemon
/// stops.
pub(super) async fn drive(
    engine: SharedEngine,
    connector: std::sync::Arc<dyn Connector>,
    spec: super::Spawn,
    mut rx: mpsc::UnboundedReceiver<ToDriver>,
    release_after: Duration,
) {
    if spec.ending {
        return end_only(engine, connector, spec, rx).await;
    }
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let (door, mut asks) = mpsc::unbounded_channel();
    let mut t = Thread {
        engine: engine.clone(),
        codex: lock(&engine).launch_locations().codex,
        sid: spec.sid.clone(),
        launch: spec.launch.clone(),
        run: spec.run,
        thread: spec.conversation.clone(),
        bound: spec.resume,
        source: spec.copy_of.clone().map(|thread| Source {
            thread,
            title_of: None,
            path: None,
            model: None,
            effort: None,
            exchanges: Vec::new(),
            earlier: false,
            running: false,
            last: None,
            before: None,
            defaults: Default::default(),
        }),
        failed_copy: None,
        cwd: spec.cwd.clone(),
        title: spec.name.clone(),
        settings: spec.settings.clone(),
        allow_unsafe: spec.allow_unsafe,
        check_idle: spec.check_idle,
        catch_up: spec.resume,
        path: None,
        model: String::new(),
        effort: None,
        approval: Value::Null,
        sandbox: Value::Null,
        active: None,
        own: None,
        dir: None,
        tx: None,
        gone: false,
        next_id: 0,
        calls: HashMap::new(),
        asks: HashMap::new(),
        turn: None,
        starting: None,
        ours_turn: None,
        sent: spec.sent.clone(),
        compacting: None,
        compact_sent: false,
        offered: None,
        offers: 0,
        turns: 0,
        environments: None,
        prepared: None,
        reported: None,
        reported_since: false,
        waiter: None,
        asking: HashMap::new(),
        answered: HashMap::new(),
        tool_calls: Vec::new(),
        tools_unanswered: false,
        parked: Vec::new(),
        left: Vec::new(),
        ended: std::collections::VecDeque::new(),
        reconciling: false,
        held: Vec::new(),
        reads_failed: 0,
        pending_stop: None,
        told_turn: None,
        ran_known: spec.ran,
        told_ran: spec.ran,
        items: HashMap::new(),
        patches: HashMap::new(),
        ev_tx,
        idle_since: None,
        work: spec.work.clone(),
        told_work: spec.work.clone(),
        stored_turn: spec
            .turn
            .as_ref()
            .map(|(t, o)| (t.clone(), Owner::parse(o))),
        typed: None,
        known: spec.known,
        running: HashMap::new(),
        first_work: true,
        asking_work: false,
        work_again: false,
        again_idle: false,
        stopped: None,
        stopping_work: 0,
        tasks: tasks::Tasks::default(),
        door,
        ending: false,
        end_by: None,
        end_runs: false,
        close_ends: false,
        ran: spec.resume,
        open: false,
        closing: false,
        close_by: None,
        wanted: false,
        free_soon: false,
        rejoined: false,
        failure: None,
    };
    // Loaded: the daemon followed none of it since it was stored.
    work::missed(&mut t.work);
    work::missed(&mut t.told_work);
    if spec.worktree {
        let home = lock(&engine).launch_locations().codex;
        match worktree::make(&home, &spec, &mut rx, worktree::LIMIT).await {
            Ok(worktree::Made::At(dir)) => t.cwd = dir,
            Ok(worktree::Made::LetGo) => {
                t.closing = true;
                return t.end();
            }
            Err(why) => {
                t.failure = Some(why);
                return t.end();
            }
        }
    }
    if let Err(why) = dir_unchanged(&t.cwd) {
        t.failure = Some(why);
        return t.end();
    }
    // The directory the launch was bound in, never one found at its path since: one put in
    // its place while no run had the thread (let go of when idle, or a restart) isn't it. A
    // worktree just made is the one Git made, checked in `worktree::make`.
    t.dir = if spec.worktree {
        crate::launch::dir_identity(&t.cwd)
    } else {
        spec.dir
            .as_ref()
            .filter(|mark| mark.holds(&t.cwd))
            .map(|mark| mark.id)
    };
    if t.dir.is_none() {
        t.failure = Some(Text::dir_changed(&t.cwd));
        return t.end();
    }
    let mut tries = 0usize;
    let mut reconnect_at: Option<Instant> = None;
    let mut conn_rx: Option<mpsc::UnboundedReceiver<String>> = None;
    // Connects at once, then again after a loss, while the engine still wants the run.
    let mut connect_now = true;
    // The daemon stops: nothing is waited for.
    let mut stopping = false;
    loop {
        if connect_now {
            connect_now = false;
            // Connected again in place too only while the directory is the one checked.
            if let Some(why) = t.dir_moved() {
                t.failure = Some(why);
                break;
            }
            match t.connect(&connector, &mut rx, &mut stopping).await {
                Ok(Some(r)) => {
                    conn_rx = Some(r);
                    t.initialize();
                }
                Ok(None) => break,
                Err(why) => {
                    tracing::warn!(sid = %t.sid, %why, "Codex's app-server can't be reached");
                    if t.open_once() && tries < RECONNECT.len() {
                        reconnect_at = Some(Instant::now() + RECONNECT[tries]);
                        tries += 1;
                    } else {
                        t.failure.get_or_insert(Text::codex_not_started(&why));
                        break;
                    }
                }
            }
        }
        let idle_at = t
            .idle_since
            .filter(|_| t.open && t.ran && !t.busy() && !t.leaving())
            .map(|at| {
                at + if t.wanted {
                    WANTED_AFTER
                } else {
                    release_after
                }
            });
        let end_by = t.end_by;
        let tool_at = t.tool_calls.iter().map(|c| c.due).min();
        let call_at = t.calls.values().map(|(_, at)| *at).min();
        let connected = conn_rx.is_some();
        let mut lost = false;
        tokio::select! {
            m = recv(&mut conn_rx) => match m {
                Some(text) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&text) {
                        t.message(v).await;
                    }
                }
                None => lost = true,
            },
            Some(e) = ev_rx.recv() => t.event(e).await,
            Some(ask) = asks.recv() => t.task_ask(ask),
            m = rx.recv() => match m {
                Some(ToDriver::Close { interrupt }) => t.close(interrupt),
                Some(ToDriver::End) => t.end_asked(),
                Some(ToDriver::Wanted) => t.wanted = true,
                // Claude Code's: a side chat of a Codex thread has a fork of its own.
                Some(ToDriver::Side(_)) => {}
                Some(ToDriver::Interrupt { turn_gen }) => t.interrupt(turn_gen),
                Some(ToDriver::Settings { settings, prev, seq }) => {
                    // Codex takes settings with each turn: what is asked is what the next turn
                    // runs with.
                    let mut e = lock(&t.engine);
                    for s in super::Setting::ALL {
                        if s.get(&settings) != s.get(&prev) {
                            e.owned_settings_taken(&t.sid, t.run, s, seq, s.get(&settings));
                        }
                    }
                }
                Some(ToDriver::Shutdown) | None => {
                    // The daemon stops: the thread stays on Codex's app-server, a turn under
                    // way included; the next start follows it again.
                    stopping = true;
                    t.closing = true;
                    break;
                }
            },
            () = sleep_until(reconnect_at), if reconnect_at.is_some() && !connected => {
                reconnect_at = None;
                connect_now = true;
            }
            () = sleep_until(idle_at), if idle_at.is_some() => {
                // Let go of once Codex says that nothing runs in it (`Event::Work`).
                // With something running it stays, until the user tries again there.
                t.free_soon |= std::mem::take(&mut t.wanted);
                t.idle_since = None;
                t.ask_work(true);
            }
            () = sleep_until(end_by), if end_by.is_some() => t.end_by = None,
            () = sleep_until(tool_at), if tool_at.is_some() => t.tools_due(),
            () = sleep_until(call_at), if call_at.is_some() => t.calls_timed_out().await,
            () = sleep_until(t.close_by), if t.close_by.is_some() => break,
        }
        t.end_work(&connector);
        // The tries start again once the thread is open, and the turn it runs known, not as
        // a connection is made.
        if t.open && !t.reconciling && !lost && !t.gone {
            tries = 0;
        }
        if lost || t.gone {
            t.gone = false;
            conn_rx = None;
            tracing::warn!(sid = %t.sid, "the connection to Codex's app-server was lost");
            if t.reconciling {
                // The read of which turn runs is lost with it: a failed read, so a thread
                // whose connection drops each time it is read never holds the queue.
                t.reads_failed += 1;
                if t.reads_failed >= RECONCILE_TRIES {
                    t.failure.get_or_insert_with(Text::codex_no_answer);
                }
            }
            t.lost();
            if t.closing {
                break;
            }
            if !t.open_once() || tries >= RECONNECT.len() {
                t.failure.get_or_insert_with(Text::codex_connection_lost);
                break;
            }
            reconnect_at = Some(Instant::now() + RECONNECT[tries]);
            tries += 1;
        }
        if t.failure.is_some() {
            break;
        }
    }
    if !stopping {
        t.finish(&connector, &mut rx, &mut ev_rx).await;
        if t.rejoined {
            // The connection was lost, or an answer didn't come: unloaded all the same
            // (`Thread::let_go`).
            tokio::time::sleep(UNLOAD_WAIT).await;
        }
    }
    t.end();
}

/// A run that only ends what the session's thread runs (`Spawn::ending`): asked twice, each
/// time on a connection of its own.
async fn end_only(
    engine: SharedEngine,
    connector: std::sync::Arc<dyn Connector>,
    spec: super::Spawn,
    mut rx: mpsc::UnboundedReceiver<ToDriver>,
) {
    let (sid, run) = (spec.sid.as_str(), spec.run);
    let whose = work::Whose {
        thread: spec.conversation.clone(),
        sent: spec.sent.clone(),
        turn: spec
            .turn
            .as_ref()
            .map(|(t, o)| (t.clone(), Owner::parse(o).of_work())),
        work: {
            let mut work = spec.work.clone();
            work::missed(&mut work);
            work
        },
    };
    let mut known = work::Known::new(engine.clone(), None, whose);
    let ended = async {
        let first = work::end(None, &*connector, &spec.cwd, &mut known).await;
        let Err(why) = first else { return first };
        tracing::warn!(sid, %why, "Codex's work isn't known to have ended; asking again");
        tokio::time::sleep(END_AGAIN).await;
        work::end(None, &*connector, &spec.cwd, &mut known).await
    };
    tokio::pin!(ended);
    loop {
        tokio::select! {
            r = &mut ended => {
                let mut e = lock(&engine);
                match r {
                    Ok(left) if left.unsure.is_empty() => e.codex_ended(sid, run, left.mac),
                    Ok(left) => {
                        let mut work = spec.work.clone();
                        let (named, more) = left.named();
                        work::tell(&mut work, named);
                        e.codex_work(sid, run, &work);
                        e.codex_end_unsure(sid, run, named, more, false);
                    }
                    Err(why) => e.codex_end_failed(sid, run, why, false),
                }
                break;
            }
            m = rx.recv() => match m {
                // The daemon stops: its next start goes on with it.
                Some(ToDriver::Shutdown) | None => break,
                Some(_) => {}
            },
        }
    }
    lock(&engine).owned_exited(sid, run, None);
}

/// The next message of a connection, if there is one.
async fn recv(rx: &mut Option<mpsc::UnboundedReceiver<String>>) -> Option<String> {
    match rx {
        Some(r) => r.recv().await,
        None => std::future::pending().await,
    }
}

impl Thread {
    /// The engine's lock.
    fn e(&self) -> std::sync::MutexGuard<'_, crate::engine::Engine> {
        lock(&self.engine)
    }

    /// Whether the thread was open on a connection before (a lost one is opened again).
    fn open_once(&self) -> bool {
        self.bound && !self.thread.is_empty()
    }

    /// Something keeps the thread from being let go of.
    fn busy(&self) -> bool {
        self.turn.is_some()
            || self.starting.is_some()
            || self.compacting.is_some()
            || self.offered.is_some()
            || self.stopping_work > 0
            || !self.asking.is_empty()
    }

    /// The thread is being let go of, or the session ended: nothing new is started in it.
    fn leaving(&self) -> bool {
        self.closing || self.ending
    }

    /// Connects, unless the engine lets the run go meanwhile (`Ok(false)`).
    async fn connect(
        &mut self,
        connector: &std::sync::Arc<dyn Connector>,
        rx: &mut mpsc::UnboundedReceiver<ToDriver>,
        stopping: &mut bool,
    ) -> Result<Option<mpsc::UnboundedReceiver<String>>, Text> {
        let fut = tokio::time::timeout(CONNECT_WAIT, connector.connect(self.cwd.clone()));
        tokio::pin!(fut);
        loop {
            tokio::select! {
                r = &mut fut => {
                    let conn = match r {
                        Ok(r) => r?,
                        Err(_) => return Err(Text::codex_no_answer()),
                    };
                    self.tx = Some(conn.tx);
                    return Ok(Some(conn.rx));
                }
                m = rx.recv() => match m {
                    Some(ToDriver::Close { interrupt }) => {
                        self.closing = true;
                        self.close_ends = interrupt || self.pending_stop.is_some();
                        return Ok(None);
                    }
                    Some(ToDriver::Shutdown) | None => {
                        self.closing = true;
                        *stopping = true;
                        return Ok(None);
                    }
                    Some(ToDriver::End) => {
                        self.end_asked();
                        self.end_work(connector);
                    }
                    Some(ToDriver::Interrupt { turn_gen }) => self.interrupt(turn_gen),
                    Some(ToDriver::Settings { .. } | ToDriver::Side(_) | ToDriver::Wanted) => {}
                },
            }
        }
    }

    fn send(&mut self, msg: Value) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(msg.to_string());
        }
    }

    fn call(&mut self, method: &str, params: Value, what: Call) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.calls.insert(id, (what, Instant::now() + CALL_WAIT));
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        id
    }

    fn initialize(&mut self) {
        self.open = false;
        self.call("initialize", initialize_params(), Call::Init);
    }

    /// `initialize` was answered: a Codex denrei knows, which then opens the thread.
    fn initialized(&mut self, r: &Value) {
        // Let go of meanwhile (a launch cancelled as it connected): nothing is started.
        if self.closing {
            return;
        }
        let agent = r.get("userAgent").and_then(Value::as_str).unwrap_or("");
        match version_of(agent) {
            Some(v) if !version_ok(&v) => {
                return self.fail(Text::codex_too_old(&v, CODEX_MINIMUM));
            }
            Some(_) => {}
            None => tracing::warn!(agent, "Codex's version can't be read; going on"),
        }
        self.send(json!({"jsonrpc": "2.0", "method": "initialized"}));
        // Right before the thread is opened: the directory may have changed while Codex
        // answered.
        if let Some(why) = self.dir_moved() {
            return self.fail(why);
        }
        if let Some(s) = &self.source {
            let p = json!({"threadId": s.thread, "includeTurns": false});
            self.call("thread/read", p, Call::Source);
        } else if self.thread.is_empty() {
            if self.not_wanted() {
                return;
            }
            let mut p = json!({"cwd": self.cwd, "serviceName": "denrei"});
            if let Some(m) = &self.settings.model {
                p["model"] = json!(m);
            }
            self.call("thread/start", p, Call::Start);
        } else if self.check_idle {
            self.call(
                "thread/read",
                json!({"threadId": self.thread, "includeTurns": false}),
                Call::Read,
            );
        } else {
            self.resume();
        }
    }

    /// Whether the launch no longer wants its thread, asked right before one is made: a cancel
    /// the engine took meanwhile starts nothing, though its close may not have reached the
    /// driver yet. The run then goes.
    fn not_wanted(&mut self) -> bool {
        if self.e().codex_may_start(&self.launch, self.run) {
            return false;
        }
        self.closing = true;
        self.unsubscribe();
        true
    }

    /// The original a copy is made of was read (`thread/read`): what was said in it is next.
    fn source_read(&mut self, r: &Value) {
        // The copy runs where the original did, which is the directory checked.
        if let Some(why) = self.open_dir_refused(r) {
            return self.fail(why);
        }
        let text = |k: &str| {
            r.pointer(&format!("/thread/{k}"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let named = r
            .get("thread")
            .and_then(crate::launch::history::codex_title);
        let Some(s) = self.source.as_mut() else {
            return;
        };
        s.path = text("path");
        s.model = text("model");
        s.effort = text("reasoningEffort");
        let thread = s.thread.clone();
        let titles = self.e().codex_copy_title(&thread, named.as_deref());
        if let Some((title, of)) = titles {
            self.title = Some(title);
            self.source.as_mut().expect("there").title_of = Some(of);
        }
        self.call(
            "thread/turns/list",
            json!({
                "threadId": thread,
                "limit": COPY_SHOWS + 1,
                "sortDirection": "desc",
                "itemsView": "summary",
                "deferImages": true,
            }),
            Call::SourceTurns,
        );
    }

    /// The latest turns of the original, newest first: what the copy shows of it, and the turn
    /// that runs in it, which isn't in the copy.
    async fn source_turns(&mut self, r: &Value) {
        let turns = r
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let Some(s) = &self.source else { return };
        let (thread, path) = (s.thread.clone(), s.path.clone());
        let mut running = false;
        if let Some(t) = turns.first() {
            let status = t.get("status").and_then(Value::as_str);
            let open = t.get("completedAt").is_none_or(Value::is_null);
            // Codex says `interrupted` of a turn another Codex runs, and of one that was
            // left unfinished: it runs only in a process that was there as it began.
            running = match status {
                Some("inProgress") => true,
                Some("interrupted") if open => {
                    let started = t.get("startedAt").and_then(Value::as_i64);
                    self.held_by(&thread, path)
                        .await
                        .is_some_and(|e| e.may_run(started))
                }
                _ => false,
            };
        }
        let done = &turns[usize::from(running).min(turns.len())..];
        let Some(last) = done.first() else {
            return self.fail(Text::copy_nothing_yet());
        };
        let ended = last.get("completedAt").is_some_and(|c| !c.is_null());
        let last = last
            .get("id")
            .and_then(Value::as_str)
            .filter(|_| ended)
            .map(str::to_owned);
        let earlier = done.len() > COPY_SHOWS
            || r.get("nextCursor").is_some_and(|c| !c.is_null()) && turns.len() > COPY_SHOWS;
        let exchanges = done
            .iter()
            .take(COPY_SHOWS)
            .rev()
            .filter_map(exchange_of)
            .collect();
        let before = turns
            .first()
            .filter(|_| running)
            .and_then(|t| t.get("id"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        if running && last.is_none() && before.is_none() {
            // Nothing says where to stop: the copy would go on with the turn that runs.
            return self.fail(Text::copy_nothing_yet());
        }
        let s = self.source.as_mut().expect("there");
        s.running = running;
        s.last = last;
        s.before = before;
        s.earlier = earlier;
        s.exchanges = exchanges;
        // A copy has the original's approval policy and sandbox unless it is given others:
        // another app may let its threads do anything. A thread of denrei's has the user's
        // configuration, which only a new thread tells in full.
        self.start_unkept(Call::Defaults);
    }

    /// Starts a thread nothing keeps: it has what the user's configuration gives a new one.
    fn start_unkept(&mut self, what: Call) {
        let p = json!({"cwd": self.cwd, "serviceName": "denrei", "ephemeral": true});
        self.call("thread/start", p, what);
    }

    /// The thread nothing keeps was started (`r`): it is let go of, and says which permission
    /// profile of the user's a new thread has, if one.
    fn own_of(&mut self, r: &Value) -> Option<Own> {
        if let Some(t) = r.pointer("/thread/id").and_then(Value::as_str) {
            self.call("thread/unsubscribe", json!({"threadId": t}), Call::Other);
        }
        own_in(r)
    }

    /// Makes the copy, with the approval policy and sandbox of a new thread (`r`).
    fn copy(&mut self, r: &Value) {
        self.own = self.own_of(r);
        self.active = self.own.as_ref().map(|o| o.id.clone());
        self.approval = r.get("approvalPolicy").cloned().unwrap_or(Value::Null);
        self.sandbox = r.get("sandbox").cloned().unwrap_or(Value::Null);
        if let Some(s) = self.source.as_mut() {
            s.defaults = (self.approval.clone(), self.sandbox.clone());
        }
        // Refused as a new thread is, before anything is made.
        let policy = match self.policy() {
            Ok(p) => p,
            Err(why) => return self.fail(why),
        };
        if let Some(why) = self.dir_moved() {
            return self.fail(why);
        }
        if self.not_wanted() {
            return;
        }
        let Some(s) = &self.source else { return };
        let sandbox = policy.sandbox.as_ref().and_then(|s| {
            Some(match s.get("type")?.as_str()? {
                "readOnly" => "read-only",
                "workspaceWrite" => "workspace-write",
                "dangerFullAccess" => "danger-full-access",
                _ => return None,
            })
        });
        let (key, named) = if let Some(id) = &policy.permissions {
            ("permissions", id.as_str())
        } else if let Some(sandbox) = sandbox {
            ("sandbox", sandbox)
        } else {
            // None, or one that can't be named: the copy would have the original's, also where
            // `attach.allow_unsafe_modes` lets a new thread go without.
            return self.fail(Text::launch_sandbox_unverified());
        };
        let mut p = json!({
            "threadId": s.thread,
            "cwd": self.cwd,
            "excludeTurns": true,
            "approvalPolicy": policy.approval,
            "approvalsReviewer": policy.reviewer,
        });
        p[key] = json!(named);
        // The model isn't the original's unless it is named.
        if let Some(m) = self.settings.model.as_ref().or(s.model.as_ref()) {
            p["model"] = json!(m);
        }
        let effort = self
            .settings
            .effort
            .as_ref()
            .or(s.effort.as_ref().filter(|_| self.settings.model.is_none()));
        if let Some(e) = effort {
            p["config"] = json!({"model_reasoning_effort": e});
        }
        if let Some(t) = &s.last {
            p["lastTurnId"] = json!(t);
        } else if let Some(t) = &s.before {
            p["beforeTurnId"] = json!(t);
        }
        self.call("thread/fork", p, Call::Start);
    }

    /// The thread just made can't be the launch's (`why`): the launch fails, and a copy is taken away
    /// again.
    fn unmade(&mut self, why: Text) {
        if self.source.is_none() {
            return self.fail(why);
        }
        tracing::warn!(sid = %self.sid, %why, "deleting a copy that can't be used");
        self.failed_copy = Some(why);
        self.delete_copy();
    }

    /// Deletes the copy just made, which has nothing of its own, and lets go.
    fn delete_copy(&mut self) {
        let p = json!({"threadId": self.thread});
        self.call("thread/delete", p, Call::Unsubscribe);
        self.closing = true;
        self.close_by = Some(Instant::now() + CLOSE_WAIT);
    }

    /// Another Codex than the resident app-server that has thread `thread` open.
    async fn held_by(
        &self,
        thread: &str,
        path: Option<String>,
    ) -> Option<crate::launch::writers::Elsewhere> {
        let codex = self.e().launch_locations().codex;
        let wanted = [(thread.to_owned(), path)];
        tokio::task::spawn_blocking(move || {
            crate::launch::writers::look(&codex, &wanted)
                .into_values()
                .next()
        })
        .await
        .ok()
        .flatten()
    }

    /// Opens the thread again, once it is known which permission profile the user's configuration
    /// starts conversations with: one another client gave the thread isn't kept (`profile`).
    fn resume(&mut self) {
        let p = json!({"cwd": self.cwd});
        self.call("config/read", p, Call::Config);
    }

    fn reopen(&mut self) {
        // Right before, as in `initialized`.
        if let Some(why) = self.dir_moved() {
            return self.fail(why);
        }
        let p = json!({"threadId": self.thread, "excludeTurns": true});
        self.call("thread/resume", p, Call::Resume);
    }

    /// Reads which turn runs (the latest, with its first message): followed by its id, so
    /// it can be stopped, and told whose it is (`command_id`: the daemon's instruction it
    /// may be).
    fn read_running(&mut self, command_id: Option<String>) {
        self.reconciling = true;
        let turns = self.turns;
        self.call(
            "thread/turns/list",
            json!({"threadId": self.thread, "limit": READ_TURNS, "sortDirection": "desc", "itemsView": "summary"}),
            Call::Running { command_id, turns },
        );
    }

    /// An answer read before a turn started or ended (`turns` then): what it says is of
    /// before. A turn not told yet is read again; anything else is known already.
    fn stale_read(&mut self, turns: u64, command_id: Option<String>) -> bool {
        if turns == self.turns {
            return false;
        }
        if self
            .turn
            .as_ref()
            .is_some_and(|t| t.owner == Owner::Unknown)
        {
            self.read_running(command_id);
        }
        true
    }

    /// The read of which turn runs is answered (`r`; `command_id`: the instruction a turn
    /// not told yet may be). Whose the turn that runs is, and whether it is the one the
    /// session shows, is decided once, from all there is: the turns the read lists, the first
    /// message of the one that runs (listed, or among what Codex sent meanwhile, `held`), the
    /// turn kept by its id, and the instruction sent last. Then what was held is handled, in
    /// order, and a stop that waited for the turn is sent, or told to have failed.
    async fn reconciled(&mut self, r: &Value, command_id: Option<String>) {
        self.reconciling = false;
        let turns = r
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let id_of = |t: &Value| t.get("id").and_then(Value::as_str).map(str::to_owned);
        let latest = turns.first().cloned();
        let id = latest.as_ref().and_then(id_of);
        let kept = self.turn.as_ref().and_then(|t| t.id.clone());
        // The turns the read lists before the latest (but the one kept) are over: each is
        // taken as ended, and what Codex sent meanwhile of one is dropped, so neither a late
        // word nor anything held of it ever ends or replaces the one the read found. The turn
        // kept, if it isn't the latest, ended before it: what Codex sent of it meanwhile (its
        // last output, its end) is handled first, as it came. Anything else (the latest's, a
        // turn begun since) is handled after the read, as it came.
        let older: Vec<String> = turns
            .iter()
            .skip(1)
            .filter_map(id_of)
            .filter(|o| kept.as_ref() != Some(o))
            .collect();
        let (mut before, mut held) = (Vec::new(), Vec::new());
        for v in std::mem::take(&mut self.held) {
            match turn_of(&v) {
                Some(t) if kept.as_deref() == Some(t) && id.as_deref() != Some(t) => before.push(v),
                Some(t) if older.iter().any(|o| o == t) => {}
                _ => held.push(v),
            }
        }
        for o in &older {
            self.note_ended(o);
        }
        for v in before {
            Box::pin(self.message(v)).await;
        }
        if self.reconciling {
            // Read again meanwhile: what is left waits for that read, which decides.
            held.append(&mut self.held);
            self.held = held;
            return;
        }
        // Whose the latest turn is, and whether it is the one the session shows, decided
        // once. Its first message names the client that started it: as the read lists it, or
        // as Codex sent it meanwhile.
        let is_message = |i: &&Value| i.get("type").and_then(Value::as_str) == Some("userMessage");
        let listed = latest
            .as_ref()
            .and_then(|t| t.get("items"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(is_message)
            .cloned();
        // One that came meanwhile tells only if its start came first, on this connection:
        // then the first that followed opened it.
        let start = held.iter().position(|v| {
            v.get("method").and_then(Value::as_str) == Some("turn/started")
                && turn_of(v) == id.as_deref()
        });
        let came = held
            .iter()
            .skip(start.map_or(held.len(), |i| i + 1))
            .filter(|v| {
                matches!(
                    v.get("method").and_then(Value::as_str),
                    Some("item/started" | "item/completed")
                ) && turn_of(v) == id.as_deref()
            })
            .filter_map(|v| v.pointer("/params/item"))
            .find(is_message)
            .cloned();
        let first = listed.or(came);
        // That message settles whose the turn is, whatever it was taken to be before: the
        // daemon's if it names the instruction (the one a turn not told yet may be, or the
        // one sent last), else the Mac's.
        let names = |x: &str| command_id.as_deref() == Some(x) || self.sent.as_deref() == Some(x);
        let opener = first.as_ref().map(|i| {
            if i.get("clientId").and_then(Value::as_str).is_some_and(names) {
                Owner::Ours
            } else {
                Owner::Mac
            }
        });
        // With no message of it at all while an instruction may have started it, it isn't
        // told: its first message, still to come, tells (else it is unsure). With none and
        // no instruction it may be, it is taken for the Mac's, unsettled.
        let owner = match (opener, &command_id) {
            (Some(o), _) => Some(o),
            (None, Some(_)) => None,
            (None, None) => Some(Owner::Mac),
        };
        let prompt = first.as_ref().map(user_text);
        // The turn followed stays the one the session shows only on positive evidence that
        // it is this one: known by this id, or not known by any and its first message naming
        // the instruction.
        let same = id.is_some()
            && self.turn.as_ref().is_some_and(|t| match &t.id {
                Some(known) => id.as_ref() == Some(known),
                None => opener == Some(Owner::Ours),
            });
        let running = latest
            .as_ref()
            .is_some_and(|t| t.get("status").and_then(Value::as_str) == Some("inProgress"))
            && !id.as_ref().is_some_and(|i| self.ended.contains(i));
        let end_held = held.iter().any(|v| {
            v.get("method").and_then(Value::as_str) == Some("turn/completed")
                && turn_of(v) == id.as_deref()
        });
        // One joined as the thread was opened, which ended meanwhile: shown whole, by its prompt
        // and then its end as it came.
        let stood = self.turn.as_ref();
        let not_ours = self.sent.is_none() || opener == Some(Owner::Mac);
        let just_ended = end_held && not_ours && stood.is_some_and(|t| t.id.is_none() && !t.shown);
        if !running && !just_ended {
            if same && end_held {
                // The turn followed is the latest, and its end, with its last output, came
                // meanwhile: handled as it came.
                self.keep(id.clone(), prompt, owner, opener).await;
                return self.replay(held, None).await;
            }
            // None runs any more: the turn followed is over (how isn't known), and a late
            // word of the latest is past.
            if let Some(id) = &id {
                self.note_ended(id);
            }
            self.turn_is(Owner::Unsure).await;
            self.turn_over(None).await;
            return self.replay(held, None).await;
        }
        if same {
            self.keep(id.clone(), prompt, owner, opener).await;
        } else {
            // Another turn: the one followed ended (how isn't known), and this one is a turn
            // of its own, never under the one before's generation.
            // One that only stood for what might run, as the thread was opened, was none.
            let stands = |t: &Turn| t.id.is_none() && !t.shown;
            let not_ours = self.sent.is_none() || opener == Some(Owner::Mac);
            let joined = not_ours && self.turn.as_ref().is_some_and(stands);
            if joined {
                self.turn = None;
            } else {
                self.turn_over(None).await;
            }
            self.turn_started(id.clone());
            if let Some(t) = self.turn.as_mut() {
                t.joined = joined;
                t.owner = Owner::Unknown;
                t.shown = false;
                t.prompt = prompt.clone();
            }
            if let Some(owner) = owner {
                self.turn_is(owner).await;
            }
            if let Some(t) = self.turn.as_mut() {
                t.verified = opener.is_some();
            }
            if self.turn.as_ref().is_some_and(|t| !t.shown) {
                self.ensure_shown(prompt).await;
            }
        }
        self.replay(held, id).await;
    }

    /// The turn followed is turn `id` the read found. The message that opened it, if the
    /// read or what came meanwhile has it (`opener`: whose), settles whose it is, whatever
    /// it was taken to be (a turn found the Mac's that showed under the instruction's
    /// generation shows again under one of its own). Without it, a turn not told yet is
    /// `owner`'s, if that is told, and stays unsettled.
    async fn keep(
        &mut self,
        id: Option<String>,
        prompt: Option<String>,
        owner: Option<Owner>,
        opener: Option<Owner>,
    ) {
        if let Some(t) = self.turn.as_mut() {
            t.id = id;
            if t.prompt.is_none() {
                t.prompt = prompt;
            }
        }
        match (opener, owner) {
            (Some(o), _) => self.opener_is(o).await,
            (None, Some(o)) => self.turn_is(o).await,
            (None, None) => {}
        }
    }

    /// What was held while the turns were read is handled, in order; then a stop that
    /// waited for the turn is sent, if the turn is known by its id and whose it is is
    /// settled, or told to have failed. `running`: the turn the read found running.
    async fn replay(&mut self, held: Vec<Value>, running: Option<String>) {
        self.sync_turn();
        for v in held {
            Box::pin(self.message(v)).await;
        }
        if self.reconciling {
            // Read again meanwhile: the stop waits for that read.
            return;
        }
        // The turn the read found, with no message of it listed nor come since: unsure, so
        // nothing waits on it (its first message, if it names the instruction, still makes it
        // the daemon's).
        if let Some(id) = &running
            && self
                .turn
                .as_ref()
                .is_some_and(|t| t.owner == Owner::Unknown && t.id.as_ref() == Some(id))
        {
            self.turn_is(Owner::Unsure).await;
        }
        if let Some(turn_gen) = self.pending_stop.take() {
            // Sent only if the turn is known by its id and whose it is is settled; never on
            // a guess (`interrupt`).
            self.interrupt(turn_gen);
        }
    }

    /// The message that opened the turn the session shows is `owner`'s: that settles whose
    /// the turn is, whatever it was taken to be before (stored across a restart, guessed,
    /// or found otherwise by a message that came later). A turn found the Mac's shows as the
    /// Mac's; if it showed under the instruction's generation, it shows again under one of
    /// its own, so a stop or a decision for the instruction's reaches nothing of it.
    async fn opener_is(&mut self, owner: Owner) {
        let Some(t) = self.turn.as_mut() else {
            return;
        };
        t.verified = true;
        let was = t.owner;
        if was == Owner::Unknown {
            return self.turn_is(owner).await;
        }
        if owner == Owner::Ours {
            return self.make_ours();
        }
        t.owner = Owner::Mac;
        let (turn, own, prompt) = (t.id.clone(), t.own && t.shown, t.prompt.clone());
        // Its requests still open are the Mac's to answer from now on.
        for a in self.asking.values_mut() {
            if a.turn == turn {
                a.owner = Owner::Mac;
            }
        }
        if was == Owner::Mac {
            return;
        }
        tracing::info!(sid = %self.sid, ?was, "the message that opened the turn is the Mac's");
        if !own {
            if let Some(t) = self.turn.as_mut() {
                t.shown = false;
            }
            self.ensure_shown(prompt).await;
        }
    }

    /// The turn the session shows is the daemon's, as the message that opened it tells
    /// (taken to be so before or not: its requests may have waited for that).
    fn make_ours(&mut self) {
        let Some(t) = self.turn.as_mut() else {
            return;
        };
        t.owner = Owner::Ours;
        let turn = t.id.clone();
        // Its requests still open are the daemon's turn's from now on: one waiting for a
        // device is declined if its wait ends unanswered, and one left to the Mac is
        // answered as in a turn of the daemon's, so the turn waits on nobody.
        for a in self.asking.values_mut() {
            if a.owner != Owner::Ours && a.turn == turn {
                a.owner = Owner::Ours;
            }
        }
        let (mine, others): (Vec<_>, Vec<_>) = std::mem::take(&mut self.left)
            .into_iter()
            .partition(|(_, _, t)| *t == turn);
        self.left = others;
        for (id, method, _) in mine {
            if method == "item/tool/requestUserInput" {
                self.decline_question(id);
            } else {
                self.unshown(id, &method, Owner::Ours, turn.as_deref());
            }
        }
    }

    /// The read of which turn runs wasn't answered, or with an error: it is read again a few
    /// times, then the run goes, so a turn denrei can't tell never holds the queue.
    async fn reconcile_failed(&mut self, command_id: Option<String>) {
        self.reads_failed += 1;
        if self.reads_failed < RECONCILE_TRIES {
            return self.read_running(command_id);
        }
        self.reads_failed = 0;
        self.fail(Text::codex_no_answer());
    }

    /// The engine stores which turn the session shows, by Codex's id, and that a turn has run.
    fn sync_turn(&mut self) {
        if !self.bound {
            return;
        }
        if self.ran_known && !self.told_ran {
            self.told_ran = true;
            self.e().codex_ran(&self.sid);
        }
        if self.reconciling || !self.open {
            // Not known yet: what is stored stays until it is.
            return;
        }
        let now = self
            .turn
            .as_ref()
            .filter(|t| t.shown)
            .and_then(|t| Some((t.id.clone()?, t.owner)));
        let gone = self.turn.is_none();
        if now.is_none() && !gone {
            // Not known yet: what is stored stays until it is, or the turn is over.
            return;
        }
        if self.told_turn.as_ref() == Some(&now) {
            return;
        }
        self.told_turn = Some(now.clone());
        let (sid, run) = (self.sid.clone(), self.run);
        self.e().codex_turn_known(
            &sid,
            run,
            now.as_ref().map(|(i, o)| (i.as_str(), o.as_str())),
        );
    }

    /// Ends the run for a fault, reported as its end.
    fn fail(&mut self, why: Text) {
        tracing::warn!(sid = %self.sid, %why, "letting a Codex thread go");
        self.failure.get_or_insert(why);
    }

    /// What Codex said the thread runs with (`thread/start`, `thread/resume`).
    fn note_thread(&mut self, r: &Value) {
        if let Some(m) = r.get("model").and_then(Value::as_str) {
            self.model = m.to_owned();
        }
        self.effort = r
            .get("reasoningEffort")
            .and_then(Value::as_str)
            .map(str::to_owned);
        self.approval = r.get("approvalPolicy").cloned().unwrap_or(Value::Null);
        self.sandbox = r.get("sandbox").cloned().unwrap_or(Value::Null);
        self.active = own_in(r).map(|o| o.id);
        let of = |k: &str| r.pointer(k).cloned().unwrap_or(Value::Null);
        self.reported = Some(json!({
            "cwd": of("/cwd"),
            "approvalPolicy": of("/approvalPolicy"),
            "approvalsReviewer": of("/approvalsReviewer"),
            "sandboxPolicy": of("/sandbox"),
            "activePermissionProfile": of("/activePermissionProfile"),
            "model": of("/model"),
            "effort": of("/reasoningEffort"),
            "collaborationMode": of("/collaborationMode"),
            "environments": of("/thread/environments"),
        }));
        if let Some(p) = r.pointer("/thread/path").and_then(Value::as_str) {
            self.path = Some(p.to_owned());
        }
        self.note_environments(r);
        self.tell_runs();
    }

    /// Devices are told what the thread runs with.
    fn tell_runs(&self) {
        let of = |k: &str| self.reported.as_ref().and_then(|r| r.get(k));
        // One chosen is in the launch's settings; else it is the thread's own, unless that is a
        // profile of the user's.
        let own = self.settings.mode.is_none() && self.active.is_none() && self.own.is_none();
        let policy = of("approvalPolicy").and_then(Value::as_str);
        let mode = crate::launch::defaults::codex_mode(policy, of("sandboxPolicy")).filter(|_| own);
        let runs = LaunchSettings {
            model: Some(self.model.clone()).filter(|m| crate::launch::settings::valid_model(m)),
            effort: self
                .effort
                .clone()
                .filter(|e| crate::launch::models::valid_effort(e)),
            mode,
        };
        self.e().owned_runs(&self.sid, self.run, runs);
    }

    /// What a `thread/read` says the thread runs with now: its model, effort and
    /// environments.
    fn note_read(&mut self, r: &Value) {
        if let Some(m) = r.pointer("/thread/model").and_then(Value::as_str) {
            self.model = m.to_owned();
        }
        if let Some(e) = r.pointer("/thread/reasoningEffort") {
            self.effort = e.as_str().map(str::to_owned);
        }
        self.note_environments(r);
        self.tell_runs();
    }

    /// The thread's environments in `r` (a `thread/read`, `thread/start` or `thread/resume`
    /// answer), if it names them: kept until a later answer does.
    fn note_environments(&mut self, r: &Value) {
        if let Some(envs) = r.pointer("/thread/environments").and_then(Value::as_array) {
            self.environments = Some(
                envs.iter()
                    .filter_map(|e| e.get("environmentId").and_then(Value::as_str))
                    .map(str::to_owned)
                    .collect(),
            );
        }
    }

    async fn message(&mut self, v: Value) {
        let method = v.get("method").and_then(Value::as_str).map(str::to_owned);
        if self.reconciling && method.is_some() {
            // After the read of which turn runs.
            self.held.push(v);
            return;
        }
        self.dispatch(v, method).await;
        self.sync_work();
        self.sync_turn();
    }

    async fn dispatch(&mut self, v: Value, method: Option<String>) {
        match (v.get("id").cloned(), method) {
            (Some(id), Some(method)) => {
                let params = v.get("params").cloned().unwrap_or(Value::Null);
                self.request(id, &method, &params).await;
            }
            (Some(id), None) => {
                let Some(id) = id.as_u64() else {
                    return;
                };
                if let Some(answer) = self.asks.remove(&id) {
                    let _ = answer.send(match v.get("error") {
                        Some(e) => Err(rpc_error(e)),
                        None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                    });
                    return;
                }
                let Some((call, _)) = self.calls.remove(&id) else {
                    return;
                };
                let r = match v.get("error") {
                    Some(e) => Err(rpc_error(e)),
                    None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                };
                self.answer(call, r).await;
            }
            (None, Some(method)) => {
                let params = v.get("params").cloned().unwrap_or(Value::Null);
                self.notification(&method, &params).await;
            }
            (None, None) => {}
        }
    }

    async fn answer(&mut self, call: Call, r: Result<Value, String>) {
        match (call, r) {
            (Call::Init, Ok(r)) => self.initialized(&r),
            (Call::Init, Err(why)) => self.fail(Text::plain(format!("initialize: {why}"))),
            (Call::Read | Call::Resume, Ok(r)) if let Some(why) = self.open_dir_refused(&r) => {
                // Opened while the directory changed, or in another one: not the session's.
                self.fail(why);
            }
            (Call::Read, Ok(r)) => match r.pointer("/thread/status/type").and_then(Value::as_str) {
                s if at_rest(s) => self.resume(),
                // A turn of the Mac's: joined, and followed until it ends. What the device sent
                // waits for that.
                Some("active") => self.resume(),
                _ => self.fail(Text::history_unreadable()),
            },
            (Call::Config | Call::Own, _) if self.closing => {}
            (Call::Config, Ok(r)) => {
                self.own = None;
                let id = r.pointer("/config/default_permissions");
                if crate::launch::codex::users_profile(id).is_some() {
                    self.start_unkept(Call::Own);
                } else {
                    self.reopen();
                }
            }
            (Call::Config, Err(why)) => self.fail(Text::plain(format!("config/read: {why}"))),
            (Call::Own, Ok(r)) => {
                self.own = self.own_of(&r);
                self.reopen();
            }
            (Call::Own, Err(why)) => self.fail(Text::plain(format!("thread/start: {why}"))),
            (Call::Read, Err(why)) => self.fail(Text::plain(format!("thread/read: {why}"))),
            (Call::Resume, Ok(r)) => {
                // Codex has a rollout of it.
                self.ran = true;
                self.ran_known = true;
                self.note_thread(&r);
                let active =
                    r.pointer("/thread/status/type").and_then(Value::as_str) == Some("active");
                if let Err(why) = self.unsafe_thread() {
                    return self.fail(why);
                }
                self.opened(active).await;
            }
            (Call::Resume, Err(why)) if why.contains("no rollout found") && !self.ran_known => {
                // A thread no turn ran in: Codex has nothing of it to open again, now or later.
                tracing::warn!(sid = %self.sid, why, "Codex can't open a thread no turn ran in");
                self.e()
                    .owned_over(&self.sid, Text::codex_thread_never_ran());
                self.closing = true;
                self.close_by = Some(Instant::now());
            }
            (Call::Resume, Err(why)) if why.contains("active writer") => {
                // Another app-server (the Codex app's) has the thread: never fought over.
                let thread = self.thread.clone();
                let by = self.held_by(&thread, self.path.clone()).await;
                self.e().codex_seen_elsewhere(
                    &self.sid,
                    Some(self.run),
                    Some(by.unwrap_or_default()),
                );
                self.fail(Text::codex_open_in_app());
            }
            (Call::Resume, Err(why)) => {
                if why.contains("is archived") {
                    self.e()
                        .codex_seen_archived(&self.sid, Some(self.run), true);
                }
                self.fail(open_error("thread/resume", &why));
            }
            (Call::Source, Ok(r)) => self.source_read(&r),
            (Call::Source, Err(why)) => self.fail(open_error("thread/read", &why)),
            (Call::SourceTurns, Ok(r)) => self.source_turns(&r).await,
            (Call::SourceTurns, Err(why)) => self.fail(open_error("thread/turns/list", &why)),
            (Call::Defaults, Ok(r)) => self.copy(&r),
            (Call::Defaults, Err(why)) => {
                self.fail(Text::plain(format!("thread/start: {why}")));
            }
            (Call::Other, _) => {}
            (Call::Start, Ok(r)) => {
                self.note_thread(&r);
                let Some(thread) = r.pointer("/thread/id").and_then(Value::as_str) else {
                    return self.fail(Text::it_failed());
                };
                if self.source.as_ref().is_some_and(|s| s.thread == thread) {
                    return self.fail(Text::it_failed());
                }
                self.thread = thread.to_owned();
                if let Some(s) = &self.source {
                    // What its turns are given is the configuration's in full: the fork took
                    // only the sandbox's kind.
                    (self.approval, self.sandbox) = s.defaults.clone();
                    if self.active.as_ref() != self.own.as_ref().map(|o| &o.id) {
                        return self.unmade(Text::launch_sandbox_unverified());
                    }
                } else {
                    // Nothing was named: it has the configuration's.
                    self.own = own_in(&r);
                }
                // The directory Codex names (or the one asked for) must still be the one
                // checked, the same path or not.
                if let Some(why) = self.open_dir_refused(&r) {
                    return self.unmade(why);
                }
                if let Some(cwd) = r.get("cwd").and_then(Value::as_str) {
                    self.cwd = cwd.to_owned();
                }
                // A configuration denrei doesn't send instructions to fails the launch before
                // it binds.
                if let Err(why) = self.unsafe_thread() {
                    return self.unmade(why);
                }
                let title = self.title.clone();
                let Some(dir) = self.dir else {
                    return self.unmade(Text::dir_changed(&self.cwd));
                };
                let sid = self.e().codex_bound(
                    &self.launch,
                    self.run,
                    thread,
                    &self.cwd,
                    dir,
                    title.clone(),
                );
                let Some(sid) = sid else {
                    // Nobody wants the copy any more: it has nothing of its own.
                    if self.source.is_some() {
                        return self.delete_copy();
                    }
                    self.closing = true;
                    return self.unsubscribe();
                };
                tracing::info!(sid, run = self.run, "Codex started the thread");
                self.sid = sid;
                self.bound = true;
                self.tell_runs();
                if let Some(title) = title {
                    self.call(
                        "thread/name/set",
                        json!({"threadId": self.thread, "name": title}),
                        Call::Name,
                    );
                }
                if let Some(s) = self.source.take() {
                    // Codex has a rollout of it from the start.
                    self.ran = true;
                    self.ran_known = true;
                    self.tools_unanswered = true;
                    // Asked anew: the app may have let the original go since it was last looked for,
                    // and its session then goes on.
                    let original = format!("codex:{}", s.thread);
                    let by = self.held_by(&s.thread, s.path.clone()).await;
                    self.e().codex_seen_elsewhere(&original, None, by);
                    self.e().codex_copied(
                        &self.sid,
                        self.run,
                        crate::engine::Copied {
                            original: s.thread,
                            title_of: s.title_of,
                            model: s.model,
                            effort: s.effort,
                            exchanges: s.exchanges,
                            earlier: s.earlier,
                            before_turn: s.running,
                        },
                    );
                }
                self.opened(false).await;
            }
            (Call::Start, Err(why)) if self.source.is_some() => {
                self.fail(open_error("thread/fork", &why));
            }
            (Call::Start, Err(why)) => self.fail(Text::plain(format!("thread/start: {why}"))),
            (Call::Name, r) => {
                if let Err(why) = r {
                    tracing::warn!(sid = %self.sid, why, "Codex didn't take the thread's name");
                }
            }
            (Call::Check { offer, turns }, r) => {
                if offer != self.offers {
                    // For an offer a later one replaced.
                    return;
                }
                let Some(d) = self.offered.take() else {
                    return;
                };
                if !self.leaving() && r.is_ok() && turns != self.turns {
                    // A turn began or ended since it was sent: what it read is past.
                    if self.turn.is_some() {
                        tracing::info!(sid = %self.sid, "a turn runs; the instruction waits");
                        self.e().codex_offer_withdrawn(&self.sid, d.waiter);
                    } else {
                        self.check(d);
                    }
                    return;
                }
                if self.leaving() {
                    self.e().codex_offer_withdrawn(&self.sid, d.waiter);
                    return;
                }
                match r {
                    Ok(r) => {
                        let status = r.pointer("/thread/status/type").and_then(Value::as_str);
                        let idle = at_rest(status);
                        if idle && self.turn.is_none() {
                            self.note_read(&r);
                            return self.send_delivery(d).await;
                        }
                        if !idle && status != Some("active") {
                            self.e().codex_offer_withdrawn(&self.sid, d.waiter);
                            let status = status.unwrap_or("not told");
                            return self
                                .fail(Text::plain(format!("the thread's status: {status}")));
                        }
                        // A turn of the Mac's runs: the instruction waits for its end.
                        tracing::info!(sid = %self.sid, "the thread runs a turn; the instruction waits");
                        self.e().codex_offer_withdrawn(&self.sid, d.waiter);
                        if self.turn.is_none() {
                            self.turn = Some(Turn {
                                id: None,
                                owner: Owner::Mac,
                                shown: false,
                                last_text: None,
                                prompt: None,
                                opened: false,
                                reads: 0,
                                verified: false,
                                own: false,
                                joined: false,
                            });
                        }
                    }
                    Err(why) => {
                        self.e().codex_offer_withdrawn(&self.sid, d.waiter);
                        self.fail(Text::plain(format!("thread/read: {why}")));
                    }
                }
            }
            (Call::Prepare { command_id }, r) => {
                if self.starting.as_deref() != Some(command_id.as_str()) {
                    return;
                }
                match r {
                    Ok(_) if self.leaving() => {
                        self.starting = None;
                        self.compacting = None;
                        self.e().owned_unwritten(&self.sid, &command_id);
                    }
                    Ok(_) => {
                        // The thread is read again right before `/compact`: settings another
                        // client changed since aren't compacted with.
                        self.call(
                            "thread/read",
                            json!({"threadId": self.thread, "includeTurns": false}),
                            Call::Verify { command_id },
                        );
                    }
                    Err(why) => {
                        self.starting = None;
                        self.compacting = None;
                        self.prepared = None;
                        self.refused(&command_id, Text::plain(why)).await;
                    }
                }
            }
            (Call::Verify { command_id }, r) => {
                if self.starting.as_deref() != Some(command_id.as_str()) {
                    return;
                }
                let changed = match &r {
                    Ok(r) if !self.leaving() => self.settings_changed(r),
                    Ok(_) => None,
                    Err(why) => Some(Text::plain(why.clone())),
                };
                self.prepared = None;
                if self.leaving() {
                    self.starting = None;
                    self.compacting = None;
                    self.e().owned_unwritten(&self.sid, &command_id);
                    return;
                }
                // The directory too, right before: it may have changed during the round trips.
                let changed = changed.or_else(|| self.dir_moved());
                if let Some(why) = changed {
                    self.starting = None;
                    self.compacting = None;
                    return self.refused(&command_id, why).await;
                }
                self.compact_sent = true;
                self.call(
                    "thread/compact/start",
                    json!({"threadId": self.thread}),
                    Call::Compact { command_id },
                );
            }
            (Call::Turn { command_id }, r) => {
                if self.starting.as_deref() == Some(command_id.as_str()) {
                    self.starting = None;
                }
                match r {
                    Ok(r) => {
                        let id = r
                            .pointer("/turn/id")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        self.e().owned_written(&self.sid, &command_id);
                        self.turn_named(id).await;
                    }
                    Err(why) => self.refused(&command_id, Text::plain(why)).await,
                }
            }
            (Call::Compact { command_id }, r) => {
                if self.starting.as_deref() == Some(command_id.as_str()) {
                    self.starting = None;
                }
                match r {
                    // Its turn is told by its compaction item (`Thread::compacting`).
                    Ok(_) => self.e().owned_written(&self.sid, &command_id),
                    Err(why) => {
                        self.compacting = None;
                        self.refused(&command_id, Text::plain(why)).await;
                    }
                }
            }
            (Call::Recover { .. } | Call::Running { .. }, _) if self.closing => {}
            (Call::Recover { command_id, turns }, _)
                if self.stale_read(turns, Some(command_id.clone())) => {}
            (Call::Recover { command_id, .. }, r) => match r {
                Ok(r) => {
                    let status = r.pointer("/thread/status/type").and_then(Value::as_str);
                    if status == Some("active") {
                        // A turn runs, the instruction's or not: which one, and whose, is
                        // read next. Its requests wait for that, no longer.
                        if self.turn.is_none() {
                            self.turn = Some(Turn {
                                id: None,
                                owner: Owner::Unknown,
                                shown: true,
                                last_text: None,
                                prompt: None,
                                opened: false,
                                reads: 0,
                                verified: false,
                                own: false,
                                joined: false,
                            });
                        }
                        self.read_running(Some(command_id));
                    } else if self.turn.is_none() {
                        // No turn runs: whatever became of the instruction, the session is
                        // idle again, and the queue goes on.
                        self.turn = Some(Turn {
                            id: None,
                            owner: Owner::Ours,
                            shown: true,
                            last_text: None,
                            prompt: None,
                            opened: false,
                            reads: 0,
                            verified: false,
                            own: false,
                            joined: false,
                        });
                        self.turn_over(None).await;
                    } else {
                        // Its turn ended meanwhile (its end is on its way): what waits on it
                        // is let go of.
                        self.turn_is(Owner::Unsure).await;
                    }
                }
                Err(why) => self.fail(Text::plain(format!("thread/read: {why}"))),
            },
            (Call::Running { command_id, turns }, _)
                if self.stale_read(turns, command_id.clone()) => {}
            (Call::Running { command_id, .. }, r) => {
                let Ok(r) = r else {
                    return self.reconcile_failed(command_id).await;
                };
                self.reads_failed = 0;
                self.reconciled(&r, command_id).await;
            }
            (Call::Opening { turn }, r) => {
                // The turn's first user message, as Codex lists it, is the one that opened
                // it: it settles whose the turn is, the daemon's if it names the instruction,
                // else the Mac's. None listed, or an error, leaves the turn as it is (a later
                // message of it reads again). A read of which turn runs, under way, settles
                // it instead.
                let Ok(r) = r else { return };
                if self.reconciling {
                    return;
                }
                let opening = r
                    .get("data")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .find(|t| t.get("id").and_then(Value::as_str) == Some(turn.as_str()))
                    .and_then(|t| t.get("items"))
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .find(|i| i.get("type").and_then(Value::as_str) == Some("userMessage"))
                    .map(|i| i.get("clientId").and_then(Value::as_str).map(str::to_owned));
                let Some(client) = opening else { return };
                if !self
                    .turn
                    .as_ref()
                    .is_some_and(|t| t.id.as_deref() == Some(turn.as_str()))
                {
                    return;
                }
                let ours = client.is_some() && client == self.sent;
                self.opener_is(if ours { Owner::Ours } else { Owner::Mac })
                    .await;
            }
            (Call::Interrupt { turn_gen }, r) => {
                if let Err(why) = r {
                    self.stopped = None;
                    self.not_ended();
                    self.e()
                        .owned_interrupt_failed(&self.sid, turn_gen, Text::plain(why));
                }
            }
            (Call::Unsubscribe, Ok(_))
                if std::mem::take(&mut self.free_soon) && self.dir_moved().is_none() =>
            {
                // Codex keeps a thread nobody has open for a minute. The shorter time is taken only
                // as the thread is opened, so it is once more, and let go of again. It loads the
                // thread anew, MCP servers included, so only for someone who waits for it.
                let p = json!({
                    "threadId": self.thread,
                    "excludeTurns": true,
                    "config": {"thread_unload_delay_secs": 1},
                });
                self.rejoined = true;
                self.call("thread/resume", p, Call::Rejoin);
            }
            (Call::Rejoin, Ok(_)) => {
                let p = json!({"threadId": self.thread});
                self.call("thread/unsubscribe", p, Call::Unsubscribe);
            }
            (Call::Unsubscribe | Call::Rejoin, _) => self.let_go(),
        }
    }

    /// Requests whose answer didn't come in time.
    async fn calls_timed_out(&mut self) {
        let now = Instant::now();
        let late: Vec<u64> = self
            .calls
            .iter()
            .filter(|(_, (_, at))| *at <= now)
            .map(|(id, _)| *id)
            .collect();
        for id in late {
            let Some((call, _)) = self.calls.remove(&id) else {
                continue;
            };
            match call {
                // A read sent before a turn began or ended since is past, its running out of
                // time too: what came since says more.
                Call::Recover { command_id, turns }
                    if self.stale_read(turns, Some(command_id.clone())) => {}
                Call::Running { command_id, turns }
                    if self.stale_read(turns, command_id.clone()) => {}
                Call::Init
                | Call::Read
                | Call::Resume
                | Call::Start
                | Call::Config
                | Call::Own
                | Call::Source
                | Call::SourceTurns
                | Call::Defaults
                | Call::Recover { .. } => self.fail(Text::codex_no_answer()),
                Call::Running { command_id, .. } => self.reconcile_failed(command_id).await,
                // A later offer's read has the say.
                Call::Check { offer, .. } if offer != self.offers => {}
                Call::Check { .. } => {
                    if let Some(d) = self.offered.take() {
                        self.e().codex_offer_withdrawn(&self.sid, d.waiter);
                    }
                    self.fail(Text::codex_no_answer());
                }
                Call::Prepare { command_id } | Call::Verify { command_id } => {
                    // Nothing was started for it.
                    if self.starting.as_deref() == Some(command_id.as_str()) {
                        self.starting = None;
                        self.compacting = None;
                        self.prepared = None;
                        self.refused(&command_id, Text::codex_no_answer()).await;
                    }
                }
                Call::Turn { command_id } | Call::Compact { command_id } => {
                    // It may have started: not known. What the thread does now is read, so
                    // the session follows a turn that runs, and the queue goes on if none
                    // does.
                    if self.starting.as_deref() == Some(command_id.as_str()) {
                        self.starting = None;
                    }
                    self.e().owned_unwritten(&self.sid, &command_id);
                    let turns = self.turns;
                    self.call(
                        "thread/read",
                        json!({"threadId": self.thread, "includeTurns": false}),
                        Call::Recover { command_id, turns },
                    );
                }
                Call::Interrupt { turn_gen } => {
                    self.not_ended();
                    self.e()
                        .owned_interrupt_failed(&self.sid, turn_gen, Text::codex_no_answer());
                }
                // Unanswered: the turn stays as it is.
                Call::Name | Call::Other | Call::Opening { .. } => {}
                Call::Unsubscribe | Call::Rejoin => self.let_go(),
            }
        }
    }

    /// The thread is open (`active`: it runs a turn): what it does first.
    async fn opened(&mut self, active: bool) {
        self.open = true;
        self.stored_turn = None;
        if !active {
            // A turn followed before the connection was lost is over: a late word of it is
            // past.
            self.settle_work();
            self.pending_stop = None;
            if let Some(id) = self.turn.take().and_then(|t| t.id) {
                self.note_ended(&id);
            }
        }
        // A stop lost with the connection, of a turn that runs on, was told to have failed.
        // One whose turn is over reached it: the command it waited for is ended.
        if self.stopped.take().is_some_and(|_| !active) {
            self.after_stop();
        }
        let door = self.door.clone();
        self.e().tasks_door(&self.sid, self.run, door);
        self.ask_work(false);
        self.idle_since = Some(Instant::now());
        let path = self.path.clone();
        // What was written while the daemon wasn't connected comes first. A turn the thread
        // runs, or starts meanwhile, is followed as it goes, from what Codex reports of it:
        // the catch-up stops before it.
        if std::mem::take(&mut self.catch_up) && path.is_some() {
            let ended = super::catch_up(&self.engine, &self.sid, self.run, path.as_deref()).await;
            // Shown as caught up: what is still heard of them live isn't shown again.
            for id in ended {
                self.note_ended(&id);
            }
        }
        let first = self
            .e()
            .codex_started(&self.sid, self.run, path.as_deref(), active);
        // Read from its end on: that end is settled now, so what the Mac writes while the
        // daemon doesn't follow the thread is caught up later.
        super::settle_end(&self.engine, &self.sid, self.run).await;
        if !matches!(first, CodexStart::Gone) {
            // Opened: a connection made again in place resumes it at once, as the engine
            // stores (`owned_started`).
            self.check_idle = false;
        }
        match first {
            CodexStart::Gone => {
                self.closing = true;
                self.unsubscribe();
            }
            CodexStart::Wait(reply) => self.take(reply).await,
            CodexStart::EndTurn { known } => {
                // Its id, if stored, so a late word of it is past.
                self.turn = Some(Turn {
                    id: known,
                    owner: Owner::Mac,
                    shown: true,
                    last_text: None,
                    prompt: None,
                    opened: false,
                    reads: 0,
                    verified: false,
                    own: false,
                    joined: false,
                });
                self.turn_over(None).await;
            }
            CodexStart::Mirror { shown, known, sent } => {
                // The instruction sent last, as stored, after a restart.
                if self.sent.is_none() {
                    self.sent = sent;
                }
                self.idle_since = None;
                // The turn followed before (as this run knew it, or as the engine stored it
                // across a restart) stays the one the session shows only if the read of the
                // turn that runs names it by its id; one known by none is the instruction's
                // only if its first message names it. Anything else is a turn of its own.
                // One stored across a restart is only taken to be whose it was stored as: the
                // message that opened it settles that.
                let kept = self.turn.take().or_else(|| {
                    known.map(|(id, owner)| Turn {
                        id: Some(id),
                        owner: Owner::parse(&owner),
                        shown,
                        last_text: None,
                        prompt: None,
                        opened: false,
                        reads: 0,
                        verified: false,
                        own: Owner::parse(&owner) == Owner::Mac,
                        joined: false,
                    })
                });
                let turn = match kept {
                    // What came while the connection was lost isn't known: the message
                    // that opened it may have been among it.
                    Some(t) => Turn {
                        shown,
                        opened: false,
                        ..t
                    },
                    None => Turn {
                        id: None,
                        owner: Owner::Unknown,
                        shown,
                        last_text: None,
                        prompt: None,
                        opened: false,
                        reads: 0,
                        verified: false,
                        own: false,
                        joined: false,
                    },
                };
                // Whose a turn not told yet is, its first message tells: by the instruction
                // sent last, whether or not the turn's id is known.
                let command = if matches!(turn.owner, Owner::Unknown | Owner::Unsure) {
                    self.sent.clone()
                } else {
                    None
                };
                self.turn = Some(turn);
                self.read_running(command);
            }
        }
    }

    /// Why the thread's own settings aren't ones denrei sends instructions to, if they
    /// aren't (`policy`).
    fn unsafe_thread(&self) -> Result<(), Text> {
        self.policy().map(|_| ())
    }

    /// The base of each hook input made from what Codex reports.
    fn input(&self, event: &str) -> Value {
        json!({
            "session_id": self.thread,
            "hook_event_name": event,
            "cwd": self.cwd,
            "transcript_path": self.path,
            // Which run it is: a run being let go of may still report as the next one starts.
            "denrei_run": self.run,
        })
    }

    async fn hook(&self, event: &str, input: Value) -> HookReply {
        run_hook(&self.engine, Agent::Codex, event.to_owned(), input).await
    }

    /// What the thread does after a turn (or as it opens): wait, or take an instruction.
    async fn take(&mut self, reply: HookReply) {
        match reply {
            HookReply::StopWait(w) => self.wait_for(w),
            HookReply::Deliver(d) => self.deliver(d).await,
            HookReply::Done(_) | HookReply::PermWait(_) => {}
        }
    }

    fn wait_for(&mut self, w: StopWait) {
        self.waiter = Some(w.waiter);
        let (tx, id, mut rx) = (self.ev_tx.clone(), w.waiter, w.rx);
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Some(WaitSignal::Wake) => {
                        if tx.send(Event::Wake(id)).is_err() {
                            return;
                        }
                    }
                    Some(WaitSignal::Release) | None => {
                        let _ = tx.send(Event::Released(id));
                        return;
                    }
                }
            }
        });
    }

    /// Instruction `d` is offered: the thread is read first, so one that runs a turn of
    /// the Mac's isn't given it (Codex folds a `turn/start` into a running turn, under that
    /// turn's settings). What is left is the time between the read and the `turn/start`.
    async fn deliver(&mut self, d: Delivery) {
        self.waiter = None;
        if self.turn.is_some() || self.leaving() {
            // A turn runs already: the instruction waits for its end. One offered as the
            // session ends isn't sent.
            self.e().codex_offer_withdrawn(&self.sid, d.waiter);
            return;
        }
        self.idle_since = None;
        self.check(d);
    }

    /// Reads the thread for offer `d`, which replaces any offer before it.
    fn check(&mut self, d: Delivery) {
        self.offers += 1;
        self.offered = Some(d);
        let (offer, turns) = (self.offers, self.turns);
        self.call(
            "thread/read",
            json!({"threadId": self.thread, "includeTurns": false}),
            Call::Check { offer, turns },
        );
    }

    /// The thread was found idle right before instruction `d`: it is claimed, and sent with
    /// the launch's settings.
    async fn send_delivery(&mut self, mut d: Delivery) {
        loop {
            self.waiter = None;
            if self.e().confirm_delivery(&d) {
                break;
            }
            let again = self.e().owned_rewait(&self.sid, self.run);
            match again {
                HookReply::Deliver(next) => d = next,
                HookReply::StopWait(w) => return self.wait_for(w),
                HookReply::Done(_) | HookReply::PermWait(_) => return,
            }
        }
        let settings = self.e().codex_settings(&self.sid);
        let Some((settings, allow_unsafe)) = settings else {
            self.e().owned_unwritten(&self.sid, &d.command_id);
            return;
        };
        self.settings = settings;
        self.allow_unsafe = allow_unsafe;
        // The directory is checked again as when the run started: the same path, with no
        // link on the way, and the same directory (a project moved, and a link or another
        // directory left at its path, isn't where the session runs).
        if let Some(why) = self.dir_moved() {
            return self.refused(&d.command_id, why).await;
        }
        // `/compact` runs with the launch's settings too: they are set on the thread first.
        let policy = match self.policy() {
            Ok(p) => p,
            Err(why) => return self.refused(&d.command_id, why).await,
        };
        let pinned = match self.pinned(&policy) {
            Ok(p) => p,
            Err(why) => return self.refused(&d.command_id, why).await,
        };
        if d.compact {
            let mut p = pinned;
            p["threadId"] = json!(self.thread);
            self.prepared = Some(p.clone());
            self.reported_since = false;
            self.call(
                "thread/settings/update",
                p,
                Call::Prepare {
                    command_id: d.command_id.clone(),
                },
            );
            self.compacting = Some(d.command_id.clone());
            self.compact_sent = false;
        } else {
            let params = self.turn_params(&d, pinned);
            // Right before it is sent.
            if let Some(why) = self.dir_moved() {
                return self.refused(&d.command_id, why).await;
            }
            // Stored first, so the turn it begins is told by its first message whatever
            // happens to the daemon meanwhile.
            if self.bound {
                let (sid, run) = (self.sid.clone(), self.run);
                self.e().codex_sent(&sid, run, &d.command_id);
            }
            self.call(
                "turn/start",
                params,
                Call::Turn {
                    command_id: d.command_id.clone(),
                },
            );
            self.sent = Some(d.command_id.clone());
        }
        self.starting = Some(d.command_id);
        self.idle_since = None;
        (self.wanted, self.free_soon) = (false, false);
    }

    /// Why an answer that opens the thread (`r`) doesn't open it in the session's directory,
    /// if it doesn't: the directory checked must still be there, and each directory Codex
    /// names the thread's (its answer's `cwd` and the thread's) must be that one, by identity.
    fn open_dir_refused(&self, r: &Value) -> Option<Text> {
        if let Some(why) = self.dir_moved() {
            return Some(why);
        }
        [r.get("cwd"), r.pointer("/thread/cwd")]
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .find(|cwd| self.dir.is_none() || crate::launch::dir_identity(cwd) != self.dir)
            .map(Text::dir_changed)
    }

    /// Why the session's directory is no longer the one the run checked, if it isn't: the
    /// same path, with no link on the way, and the same directory (a project moved, and a
    /// link or another directory left at its path, isn't where the session runs).
    fn dir_moved(&self) -> Option<Text> {
        (self.dir.is_none() || crate::launch::dir_identity(&self.cwd) != self.dir)
            .then(|| Text::dir_changed(&self.cwd))
    }

    /// Instruction `command_id` wasn't started (Codex refused it, or denrei doesn't send
    /// instructions to the thread's settings): it is dropped with why, and the thread waits
    /// for the next one, unless a turn of the Mac's runs.
    async fn refused(&mut self, command_id: &str, why: Text) {
        self.e()
            .codex_turn_refused(&self.sid, self.run, command_id, why);
        if self
            .turn
            .as_ref()
            .is_some_and(|t| t.owner == Owner::Unknown)
        {
            // It was the Mac's.
            self.turn_is(Owner::Mac).await;
        }
        if self.turn.is_some() {
            return;
        }
        self.after_turn();
        let again = self.e().owned_rewait(&self.sid, self.run);
        Box::pin(self.take(again)).await;
    }

    /// What a turn the daemon starts runs with: computed from the launch's mode, never
    /// taken from what the thread has (a terminal at the Mac can change that at any time).
    /// Every turn names its approval policy, reviewer and sandbox. A mode the device chose
    /// (ADR-0022) asks on request, of the device (`manual`, `plan`) or of Codex's automatic
    /// review (`auto`), in a read-only sandbox if the thread has one, else the workspace
    /// one. With no mode chosen, the thread's own approval policy and sandbox are checked
    /// and named again: a policy that asks (`untrusted`, `on-request`), a read-only
    /// sandbox, or a workspace one whose extra writable places are all inside the session's
    /// directory; anything else, absent or not known included, isn't one denrei sends
    /// instructions to, unless `attach.allow_unsafe_modes` allows it.
    ///
    /// Where the user's configuration starts conversations with a permission profile of their
    /// own, the turn names that one in place of a sandbox, which would drop what the profile
    /// denies (`profile`).
    fn policy(&self) -> Result<Policy, Text> {
        if self.active.is_some() {
            // It says more than its sandbox does of why it is refused.
            self.profile()?;
        }
        let mut p = self.policy_of_mode()?;
        p.permissions = self.profile()?;
        if p.permissions.is_some() {
            p.sandbox = None;
        }
        Ok(p)
    }

    /// The permission profile a turn names: the one the user's configuration starts conversations
    /// with, if it is one of their own. Never another that a client gave the thread, whose
    /// restrictions can't be told: such a thread is refused. So is, with no mode chosen, one that
    /// a client gave a sandbox that lets it do less than the profile does.
    fn profile(&self) -> Result<Option<String>, Text> {
        let unkept = Text::launch_permissions_unkept;
        let Some(own) = &self.own else {
            return self.active.is_none().then_some(None).ok_or_else(unkept);
        };
        let chosen = self.settings.mode.is_some();
        match &self.active {
            Some(id) if *id != own.id => return Err(unkept()),
            Some(_) => {}
            None if chosen || no_wider(&own.sandbox, &self.sandbox) => {}
            None if self.allow_unsafe => return Ok(None),
            None => return Err(unkept()),
        }
        if chosen || !self.allow_unsafe {
            // A mode chosen changes nothing of it.
            self.sandbox_checked(&own.sandbox)
                .map_err(|_| Text::launch_profile_outside())?;
        }
        Ok(Some(own.id.clone()))
    }

    /// The approval policy, reviewer and sandbox of the mode chosen, or the thread's own.
    fn policy_of_mode(&self) -> Result<Policy, Text> {
        match self.settings.mode.as_deref() {
            Some(mode) => {
                let auto = mode == "auto";
                let kind = self.sandbox.get("type").and_then(Value::as_str);
                let sandbox = if !auto && kind == Some("readOnly") {
                    read_only(&self.sandbox)
                } else {
                    workspace(&self.sandbox, Vec::new())
                };
                Ok(Policy {
                    approval: json!("on-request"),
                    reviewer: if auto { "auto_review" } else { "user" },
                    sandbox: Some(sandbox),
                    permissions: None,
                })
            }
            None if self.allow_unsafe => Ok(Policy {
                approval: if self.approval.is_null() {
                    json!("on-request")
                } else {
                    self.approval.clone()
                },
                reviewer: "user",
                sandbox: (!self.sandbox.is_null()).then(|| self.sandbox.clone()),
                permissions: None,
            }),
            None => {
                let approval = match self.approval.as_str() {
                    Some(a @ ("untrusted" | "on-request")) => a.to_owned(),
                    Some("never") => return Err(Text::launch_never_asks()),
                    _ => return Err(Text::launch_approval_unknown()),
                };
                Ok(Policy {
                    approval: json!(approval),
                    reviewer: "user",
                    sandbox: Some(self.sandbox_checked(&self.sandbox)?),
                    permissions: None,
                })
            }
        }
    }

    /// Sandbox `sandbox` as a turn names it, if it is one denrei sends instructions to.
    fn sandbox_checked(&self, sandbox: &Value) -> Result<Value, Text> {
        match sandbox.get("type").and_then(Value::as_str) {
            Some("readOnly") => Ok(read_only(sandbox)),
            Some("workspaceWrite") => Ok(workspace(sandbox, self.writable_roots(sandbox)?)),
            Some("dangerFullAccess") => Err(Text::session_unsafe(UnsafeMode::DangerFullAccess)),
            _ => Err(Text::launch_sandbox_unverified()),
        }
    }

    /// The extra writable places of `sandbox`, each checked to be inside the session's
    /// directory (`/`, the home directory and anything outside it aren't), or to be the folder the
    /// ChatGPT app gives a thread for what it draws (`drawings`).
    fn writable_roots(&self, sandbox: &Value) -> Result<Vec<String>, Text> {
        let Some(roots) = sandbox.get("writableRoots") else {
            return Ok(Vec::new());
        };
        let roots = roots
            .as_array()
            .ok_or_else(Text::launch_sandbox_unverified)?;
        let mut out = Vec::new();
        for r in roots {
            let r = r.as_str().ok_or_else(Text::launch_sandbox_unverified)?;
            match inside(r, &self.cwd) {
                Some(true) => out.push(r.to_owned()),
                _ if drawings(r, &self.codex) => out.push(r.to_owned()),
                Some(false) if normal(r).as_deref() == Some("/") => {
                    return Err(Text::session_unsafe(UnsafeMode::WritesAnywhere));
                }
                _ => return Err(Text::launch_writes_outside()),
            }
        }
        Ok(out)
    }

    /// Why `/compact` isn't sent after its settings were set (`prepared`), if it isn't. Read
    /// `r` must find the thread idle, with the model and effort set; and the thread's settings as
    /// Codex last reported them must be the ones set, each one as it was set (the
    /// directory, the approval policy and reviewer, every field of the sandbox, the model,
    /// effort and collaboration mode, and environments that name only the directory).
    /// Anything missing, or not as set, refuses it.
    fn settings_changed(&self, r: &Value) -> Option<Text> {
        let Some(p) = self.prepared.as_ref() else {
            return Some(Text::compact_settings_changed());
        };
        let status = r.pointer("/thread/status/type").and_then(Value::as_str);
        if !at_rest(status) || self.turn.is_some() {
            return Some(Text::compact_settings_changed());
        }
        let t = r.get("thread").cloned().unwrap_or(Value::Null);
        // The read names the thread's directory and environments too: both must be told,
        // and be the session's.
        let (Some(read_cwd), Some(read_envs)) = (
            t.get("cwd").and_then(Value::as_str),
            t.get("environments").and_then(Value::as_array),
        ) else {
            return Some(Text::compact_settings_unverified());
        };
        let read_ok = p.get("model").is_none_or(|m| t.get("model") == Some(m))
            && p.get("effort")
                .is_none_or(|e| t.get("reasoningEffort") == Some(e))
            && self.is_session_dir(read_cwd)
            && self.envs_as_set(p, read_envs);
        let Some(now) = &self.reported else {
            return Some(Text::compact_settings_unverified());
        };
        let same = |k: &str| p.get(k).is_none_or(|v| now.get(k) == Some(v));
        let cwd = now
            .get("cwd")
            .and_then(Value::as_str)
            .is_some_and(|c| self.is_session_dir(c));
        // Every field set, as it was set.
        let fields = |want: Option<&Value>, got: Option<&Value>| {
            want.is_none_or(|w| {
                w.as_object()
                    .is_some_and(|w| w.iter().all(|(k, v)| got.and_then(|g| g.get(k)) == Some(v)))
            })
        };
        let sandbox = fields(p.get("sandboxPolicy"), now.get("sandboxPolicy"))
            && p.get("permissions")
                .is_none_or(|id| now.pointer("/activePermissionProfile/id") == Some(id));
        let mode = p.get("collaborationMode").is_none_or(|m| {
            let got = now.get("collaborationMode");
            got.and_then(|g| g.get("mode")) == m.get("mode")
                && fields(
                    m.get("settings")
                        .map(|s| json!({"model": s["model"], "reasoning_effort": s["reasoning_effort"]}))
                        .as_ref(),
                    got.and_then(|g| g.get("settings")),
                )
        });
        let envs = now
            .get("environments")
            .and_then(Value::as_array)
            .is_some_and(|envs| self.envs_as_set(p, envs));
        let ok = read_ok
            && cwd
            && sandbox
            && mode
            && envs
            && same("approvalPolicy")
            && same("approvalsReviewer")
            && same("model")
            && same("effort");
        match (ok, self.reported_since) {
            (true, _) => None,
            (false, true) => Some(Text::compact_settings_changed()),
            (false, false) => Some(Text::compact_settings_unverified()),
        }
    }

    /// Whether `cwd` is the session's directory: its path, and the directory checked.
    fn is_session_dir(&self, cwd: &str) -> bool {
        normal(cwd).is_some()
            && normal(cwd) == normal(&self.cwd)
            && self.dir.is_some()
            && crate::launch::dir_identity(cwd) == self.dir
    }

    /// Whether environments `got` are the ones settings `p` set: the same ids, each in the
    /// session's directory with it as its only workspace root.
    fn envs_as_set(&self, p: &Value, got: &[Value]) -> bool {
        let id = |e: &Value| {
            e.get("environmentId")
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let mut want: Vec<Option<String>> = p
            .get("environments")
            .and_then(Value::as_array)
            .map(|w| w.iter().map(id).collect())
            .unwrap_or_default();
        let mut have: Vec<Option<String>> = got.iter().map(id).collect();
        want.sort();
        have.sort();
        want == have
            && have.iter().all(Option::is_some)
            && got.iter().all(|e| {
                let cwd = e.get("cwd").and_then(Value::as_str);
                let roots = e.get("runtimeWorkspaceRoots").and_then(Value::as_array);
                cwd.is_some_and(|c| self.is_session_dir(c))
                    && roots.is_some_and(|rs| {
                        !rs.is_empty()
                            && rs.iter().all(|r| {
                                r.as_str().and_then(normal).is_some()
                                    && r.as_str().and_then(normal) == normal(&self.cwd)
                            })
                    })
            })
    }

    /// The settings each instruction the daemon sends names, so none is left to what
    /// another client of the thread set last (they all hold for later turns too): the
    /// session's directory, `policy`, and the model, effort and collaboration mode of the
    /// launch (the thread's own model and effort where the launch chose none).
    fn pinned(&self, policy: &Policy) -> Result<Value, Text> {
        let s = &self.settings;
        let mut p = json!({"cwd": self.cwd});
        policy.put(&mut p);
        let model = s.model.clone().unwrap_or_else(|| self.model.clone());
        let effort = s.effort.clone().or_else(|| self.effort.clone());
        if !model.is_empty() {
            p["model"] = json!(model);
        }
        if let Some(e) = &effort {
            p["effort"] = json!(e);
        }
        // The collaboration mode is always named (`default` but for `plan`), and needs its
        // model named.
        if model.is_empty() {
            return Err(Text::plain("Codex didn't say which model the thread uses"));
        }
        let kind = if s.mode.as_deref() == Some("plan") {
            "plan"
        } else {
            "default"
        };
        p["collaborationMode"] = json!({"mode": kind, "settings": {
            "model": model, "reasoning_effort": effort, "developer_instructions": null}});
        // Each environment the thread has, as last told, works in the directory alone.
        let Some(envs) = &self.environments else {
            return Err(Text::launch_sandbox_unverified());
        };
        p["environments"] = envs
            .iter()
            .map(|id| json!({"environmentId": id, "cwd": self.cwd, "runtimeWorkspaceRoots": [self.cwd]}))
            .collect();
        Ok(p)
    }

    /// `turn/start` for instruction `d`, with the `pinned` settings. The turn's workspace is
    /// the session's directory alone: its runtime workspace roots, and each environment the
    /// thread has, name only it.
    fn turn_params(&self, d: &Delivery, pinned: Value) -> Value {
        let mut p = pinned;
        p["threadId"] = json!(self.thread);
        p["input"] = json!([{"type": "text", "text": d.text, "text_elements": []}]);
        p["clientUserMessageId"] = json!(d.command_id);
        p["runtimeWorkspaceRoots"] = json!([self.cwd]);
        p
    }

    async fn event(&mut self, e: Event) {
        match e {
            Event::Wake(id) if self.waiter == Some(id) => {
                if !self.open || self.tx.is_none() {
                    // Taken once the thread is open again.
                    return;
                }
                let poll = self.e().stop_poll(&self.sid, id);
                match poll {
                    StopPoll::Deliver(d) => self.deliver(d).await,
                    StopPoll::Wait => {}
                    StopPoll::Release => self.waiter = None,
                }
            }
            Event::Released(id) if self.waiter == Some(id) => self.waiter = None,
            Event::Wake(_) | Event::Released(_) => {}
            Event::Ask(ask) => {
                // Unanswered (dropped) with no connection.
                if self.tx.is_some() {
                    self.next_id += 1;
                    self.asks.insert(self.next_id, ask.answer);
                    self.send(
                        json!({"jsonrpc": "2.0", "id": self.next_id, "method": ask.method,
                        "params": ask.params}),
                    );
                }
            }
            Event::Whose(tx) => {
                let _ = tx.send(self.whose());
            }
            Event::Work {
                first,
                idle,
                turns,
                r,
            } => self.work_read(first, idle, turns, r),
            Event::Stopped(r) => {
                self.stopping_work = self.stopping_work.saturating_sub(1);
                if r.is_err() {
                    self.not_ended();
                }
                if let Err(why) = r
                    && !self.leaving()
                {
                    tracing::warn!(sid = %self.sid, %why, "the command a stopped turn waited for may still run");
                    self.e().owned_notice(
                        &self.sid,
                        "turn.stop_failed",
                        Text::codex_work_left(&why),
                    );
                }
                self.ask_work(false);
            }
            Event::TasksStopped(ids, answer) => self.tasks_stopped(ids, answer),
            Event::Ended(r) => self.ended(r).await,
            Event::Decided {
                request,
                key,
                outcome,
            } => {
                let Some(a) = self.asking.remove(&request) else {
                    return;
                };
                if a.key != key {
                    self.asking.insert(request, a);
                    return;
                }
                let allow = outcome.as_ref().is_some_and(|o| {
                    permission_output(o)
                        .pointer("/hookSpecificOutput/decision/behavior")
                        .and_then(Value::as_str)
                        == Some("allow")
                });
                // An allow reaches Codex only after the same final check, and the same
                // record (`owned_finish_allow`): a stop or rc off since the
                // tap withholds it.
                let sent = if allow {
                    match self.e().owned_finish_allow(&self.sid, key) {
                        AllowCheck::Allow => Some(true),
                        AllowCheck::Deny(_) => Some(false),
                        AllowCheck::HandBack => None,
                    }
                } else if outcome.is_some() {
                    Some(false)
                } else {
                    tracing::info!(sid = %self.sid, "{DENIED_CLOSED}");
                    None
                };
                match sent {
                    Some(accepted) => {
                        let decision = if accepted { "accept" } else { "decline" };
                        self.send(
                            json!({"jsonrpc": "2.0", "id": a.id, "result": {"decision": decision}}),
                        );
                        // Which answer counted is told by the item's end.
                        self.answered.insert(
                            request,
                            Answered {
                                key,
                                item: a.item,
                                accepted,
                            },
                        );
                    }
                    // No device's answer: a turn of the daemon's doesn't wait on nobody.
                    None if a.owner == Owner::Ours => {
                        self.send(
                            json!({"jsonrpc": "2.0", "id": a.id, "result": {"decision": "decline"}}),
                        );
                    }
                    // A turn of the Mac's: its request stays the Mac's to answer.
                    None => {}
                }
                if !self.busy() {
                    self.idle_since.get_or_insert_with(Instant::now);
                }
            }
        }
    }

    /// Who started the turn request `p` is of. A request of a turn not followed (begun
    /// before the thread was opened) starts following it.
    fn owner_of(&mut self, p: &Value) -> Owner {
        let turn = p.get("turnId").and_then(Value::as_str);
        if let Some(id) = turn {
            self.note_turn(id);
        }
        match &self.turn {
            // Whose a turn is isn't settled until the message that opened it tells: until
            // then nothing of it is answered for anyone.
            Some(t) if (turn.is_none() || t.id.as_deref() == turn) && !t.verified => {
                match t.owner {
                    Owner::Unknown => Owner::Unknown,
                    _ => Owner::Unsure,
                }
            }
            Some(t) if turn.is_none() || t.id.as_deref() == turn => t.owner,
            _ => Owner::Mac,
        }
    }

    /// A request of Codex's to the client.
    async fn request(&mut self, id: Value, method: &str, p: &Value) {
        if method == "item/tool/call" {
            let s = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
            self.tool_calls.push(ToolCall {
                id,
                item: s("callId"),
                thread: s("threadId"),
                turn: s("turnId"),
                due: Instant::now()
                    + if self.tools_unanswered {
                        TOOL_WAIT_AGAIN
                    } else {
                        TOOL_WAIT
                    },
            });
            return;
        }
        let thread = p.get("threadId").and_then(Value::as_str);
        if let Some(agent) = thread.filter(|t| *t != self.thread) {
            let agent = agent.to_owned();
            return self.subagent_request(id, method, p, &agent).await;
        }
        let turn = p.get("turnId").and_then(Value::as_str);
        if turn.is_some_and(|t| self.ended.iter().any(|e| e == t)) {
            // Of a turn that is over (Codex resolves its requests with it): the other
            // clients' to answer, if it still waits.
            return;
        }
        let owner = if p.get("turnId").is_some() {
            self.owner_of(p)
        } else {
            Owner::Mac
        };
        if owner == Owner::Unknown {
            // Handled once Codex has said whose turn it is.
            self.parked.push((id, method.to_owned(), p.clone()));
            return;
        }
        let key = request_key(&id);
        let s = |k: &str| p.get(k).and_then(Value::as_str);
        let set = |k: &str| p.get(k).is_some_and(|v| !v.is_null());
        match method {
            "item/commandExecution/requestApproval" => {
                // Only what a device can be shown in full, and answer with allow or deny. Codex
                // takes `decline` whether or not it lists it: it lists the choices its own
                // terminal offers, whose way to refuse is `cancel`, which ends the turn too.
                let command = s("command").filter(|c| !c.trim().is_empty());
                let decisions = p.get("availableDecisions").and_then(Value::as_array);
                let allowable = decisions.is_none_or(|ds| ds.iter().any(|x| x == "accept"));
                let shown = command.is_some()
                    && s("kind").is_none_or(|k| k == "command")
                    && !set("additionalPermissions")
                    && !set("networkApprovalContext")
                    && allowable;
                let Some(command) = command.filter(|_| shown) else {
                    return self.unshown(id, method, owner, turn);
                };
                let mut tool_input = json!({"command": command});
                if let Some(r) = s("reason") {
                    tool_input["description"] = json!(r);
                }
                let cwd = s("cwd").map(str::to_owned);
                self.ask(id, key, "Bash", tool_input, p, cwd, owner).await;
            }
            "item/fileChange/requestApproval" => {
                // The change as its item showed it; one not seen, or one that asks for more
                // places to write, isn't shown.
                let item = s("itemId").unwrap_or("");
                let patch = self
                    .patches
                    .get(item)
                    .filter(|patch| patch.contains("\n*** "))
                    .cloned();
                let Some(patch) = patch.filter(|_| !set("grantRoot")) else {
                    return self.unshown(id, method, owner, turn);
                };
                self.ask(
                    id,
                    key,
                    "apply_patch",
                    json!({"command": patch}),
                    p,
                    None,
                    owner,
                )
                .await;
            }
            "item/tool/requestUserInput" => {
                // Shown as text. In a turn of the daemon's it is declined, so the model goes
                // on and the next instruction is the answer; one of the Mac's is the Mac's
                // to answer.
                self.ensure_shown(None).await;
                let text = questions_text(p);
                self.e().owned_text(&self.sid, &text);
                match owner {
                    Owner::Ours => self.decline_question(id),
                    Owner::Unsure => self.left_to_mac(id, method, turn),
                    _ => {}
                }
            }
            _ if thread.is_some() => self.unshown(id, method, owner, turn),
            _ => {}
        }
    }

    /// Calls of tools nobody answered in time: in a turn of the daemon's they are declined, so it
    /// doesn't wait on nobody. In any other they stay the Mac's to answer.
    fn tools_due(&mut self) {
        let now = Instant::now();
        let (due, wait) = std::mem::take(&mut self.tool_calls)
            .into_iter()
            .partition(|c| c.due <= now);
        self.tool_calls = wait;
        let due: Vec<ToolCall> = due;
        for c in due {
            let ours = if c.thread == self.thread {
                self.turn.as_ref().is_some_and(|t| {
                    t.id.as_ref() == Some(&c.turn) && t.verified && t.owner == Owner::Ours
                })
            } else {
                self.whose().owner(&c.thread) == WorkOwner::Ours
            };
            if ours {
                self.unshown(c.id, "item/tool/call", Owner::Ours, None);
                self.tools_unanswered = true;
            }
        }
        if self.tools_unanswered {
            for c in &mut self.tool_calls {
                c.due = c.due.min(now + TOOL_WAIT_AGAIN);
            }
        }
    }

    /// A request of subagent `agent`, whose thread is its own. It is of the turn that started
    /// the subagent: while that one runs, it is handled as a request of it, which waits for it.
    /// Once it is over there is no turn to show it in, and it is never shown as another turn's:
    /// one the session's turn started is declined, so the subagent waits on nobody, and one the
    /// Mac's did, or that may be the Mac's, is the Mac's to answer.
    async fn subagent_request(&mut self, id: Value, method: &str, p: &Value, agent: &str) {
        let Some(began) = self.work.iter().find(|w| w.id == agent).cloned() else {
            // It started while the daemon didn't follow the thread.
            return self.unshown(id, method, Owner::Unsure, None);
        };
        if self
            .turn
            .as_ref()
            .is_some_and(|t| t.id.as_ref() == Some(&began.turn))
        {
            let mut p = p.clone();
            p[ASKED_BY] = json!([agent, p.get("turnId")]);
            p["threadId"] = json!(self.thread);
            p["turnId"] = json!(began.turn);
            return Box::pin(self.request(id, method, &p)).await;
        }
        let owner = match began.owner {
            WorkOwner::Ours => Owner::Ours,
            WorkOwner::Mac => Owner::Mac,
            WorkOwner::Unsure => Owner::Unsure,
        };
        self.unshown(id, method, owner, None);
    }

    /// What Codex says of subagent `agent`'s thread, as far as its requests and the subagents
    /// it starts itself go. Its turns and tool calls aren't the session's.
    fn subagent_said(&mut self, method: &str, p: &Value, agent: &str) {
        let item = p.get("item").cloned().unwrap_or(Value::Null);
        let s = |k: &str| item.get(k).and_then(Value::as_str);
        // One it started itself is of the turn that started it.
        let turn = self
            .work
            .iter()
            .find(|w| w.id == agent)
            .map(|w| w.turn.clone());
        if let Some(turn) = turn {
            for (kid, _) in subagents_of(method, &item)
                .into_iter()
                .filter(|(_, started)| *started)
            {
                self.began(&kid, &turn, true);
            }
        }
        if method == "item/started" {
            self.subagent_calls(agent, p);
        }
        match (method, s("type")) {
            ("item/started", Some("fileChange")) => {
                if let (Some(id), Some(patch)) = (s("id"), patch_of(&item)) {
                    self.patches.insert(id.to_owned(), patch);
                }
            }
            ("turn/completed", _) => {
                let turn = p.pointer("/turn/id").and_then(Value::as_str);
                self.subagent_turn_over(agent, p.get("turn").unwrap_or(&Value::Null));
                self.subagent_over(agent, turn);
            }
            ("thread/closed", _) => self.subagent_over(agent, None),
            ("item/completed", Some(_)) => {
                let id = s("id").unwrap_or_default();
                self.subagent_called(agent, id);
                self.patches.remove(id);
                self.settle_answers(id, s("status"));
                // Idle, it was still listed for this command.
                if s("type") == Some("commandExecution") {
                    self.ask_work(false);
                }
            }
            ("serverRequest/resolved", _) => self.resolved(p),
            ("thread/status/changed", _) => self.ask_work(false),
            _ => {}
        }
    }

    /// Turn `turn` of subagent `agent` is over (`None`: any it ran), and its requests with it:
    /// those open on devices expire.
    fn subagent_over(&mut self, agent: &str, turn: Option<&str>) {
        let its = |by: &Option<(String, String)>| {
            by.as_ref()
                .is_some_and(|(a, t)| a == agent && turn.is_none_or(|turn| t == turn))
        };
        self.parked.retain(|(_, _, p)| !its(&asked_by(p)));
        let over: Vec<String> = self
            .asking
            .iter()
            .filter(|(_, a)| its(&a.agent))
            .map(|(k, _)| k.clone())
            .collect();
        for k in over {
            let a = self.asking.remove(&k).expect("listed");
            self.e().owned_approval_cancelled(&self.sid, a.key);
        }
    }

    /// The session's turn is over, and a subagent it started still waits for an answer: its
    /// request has no turn to be shown in any more. Declined, so it waits on nobody, but for the
    /// Mac's to answer.
    fn decline_subagents(&mut self) {
        let waiting: Vec<Value> = self
            .asking
            .values()
            .filter(|a| a.agent.is_some() && a.owner == Owner::Ours)
            .map(|a| a.id.clone())
            .collect();
        for id in waiting {
            self.send(json!({"jsonrpc": "2.0", "id": id, "result": {"decision": "decline"}}));
        }
    }

    /// Codex says that one of its requests was answered.
    fn resolved(&mut self, p: &Value) {
        let key = p.get("requestId").map(request_key).unwrap_or_default();
        if let Some(a) = self.asking.remove(&key) {
            // Answered by another client: closed on devices.
            self.e().owned_approval_elsewhere(&self.sid, a.key);
        } else if self.answered.get(&key).is_some_and(|a| a.item.is_none()) {
            // Resolved, but by whose answer isn't told: not known to be the device's.
            let a = self.answered.remove(&key).expect("checked");
            self.e().decision_undelivered(&self.sid, a.key);
        }
        self.parked.retain(|(id, _, _)| request_key(id) != key);
        self.left.retain(|(id, _, _)| request_key(id) != key);
    }

    /// A request denrei doesn't show (or can't show in full): in a turn of the daemon's it
    /// is declined, so the turn doesn't wait on nobody; in one of the Mac's it is left to
    /// the Mac. Devices get a notice either way.
    fn unshown(&mut self, id: Value, method: &str, owner: Owner, turn: Option<&str>) {
        tracing::info!(sid = %self.sid, method, ?owner, "a Codex request Denrei doesn't show");
        if owner == Owner::Unsure {
            return self.left_to_mac(id, method, turn);
        }
        let text = if owner == Owner::Ours {
            let msg = match method {
                "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                    json!({"jsonrpc": "2.0", "id": id, "result": {"decision": "decline"}})
                }
                _ => json!({"jsonrpc": "2.0", "id": id, "error": {
                    "code": -32000,
                    "message": "Denrei can't show this request to the user, so it is declined.",
                }}),
            };
            self.send(msg);
            Text::codex_unshown_declined(method)
        } else {
            Text::codex_unshown_request(method)
        };
        self.e().owned_notice(&self.sid, "approval.unshown", text);
    }

    /// A request of a turn that may be the Mac's (`Owner::Unsure`) isn't answered for the
    /// Mac: it is left there, and devices are told.
    fn left_to_mac(&mut self, id: Value, method: &str, turn: Option<&str>) {
        let text = Text::codex_left_to_mac(method);
        self.e().owned_notice(&self.sid, "approval.unshown", text);
        self.left
            .push((id, method.to_owned(), turn.map(str::to_owned)));
    }

    /// The daemon's answer to question `id` in a turn of its own: the user answers with
    /// the next message.
    fn decline_question(&mut self, id: Value) {
        self.e().owned_asked(&self.sid);
        self.send(json!({"jsonrpc": "2.0", "id": id, "error": {
            "code": -32000,
            "message": "The user isn't at this terminal: Denrei showed them the questions, and their next message answers them.",
        }}));
    }

    #[allow(clippy::too_many_arguments)]
    async fn ask(
        &mut self,
        id: Value,
        key: String,
        tool: &str,
        tool_input: Value,
        p: &Value,
        cwd: Option<String>,
        owner: Owner,
    ) {
        if self.asking.contains_key(&key) {
            return;
        }
        self.ensure_shown(None).await;
        let item = p.get("itemId").and_then(Value::as_str).map(str::to_owned);
        let mut input = self.input("PermissionRequest");
        input["tool_name"] = json!(tool);
        input["tool_input"] = tool_input;
        if let Some(item) = &item {
            input["tool_use_id"] = json!(item);
        }
        if let Some(cwd) = cwd {
            input["cwd"] = json!(cwd);
        }
        if owner != Owner::Ours {
            // One devices can't be shown is left to the Mac, not denied.
            input["denrei_mac_answers"] = json!(true);
        }
        match self.hook("PermissionRequest", input).await {
            HookReply::PermWait(w) => {
                self.asking.insert(
                    key.clone(),
                    Asking {
                        key: w.key,
                        id,
                        item,
                        owner,
                        turn: p.get("turnId").and_then(Value::as_str).map(str::to_owned),
                        agent: asked_by(p),
                    },
                );
                self.idle_since = None;
                let tx = self.ev_tx.clone();
                let approval = w.key;
                let (engine, sid) = (self.engine.clone(), self.sid.clone());
                tokio::spawn(async move {
                    let mut rx = w.rx;
                    let outcome = tokio::select! {
                        r = &mut rx => r.ok(),
                        () = tokio::time::sleep_until(w.deadline.into()) => {
                            lock(&engine).approval_wait_ended(&sid, approval);
                            rx.await.ok()
                        }
                    };
                    let _ = tx.send(Event::Decided {
                        request: key,
                        key: approval,
                        outcome,
                    });
                });
            }
            HookReply::Done(Some(out)) => {
                // Answered at once (rc off, a denial of the daemon's): never an allow of a
                // device's, which waits.
                let allow = out
                    .pointer("/hookSpecificOutput/decision/behavior")
                    .and_then(Value::as_str)
                    == Some("allow");
                if allow || owner == Owner::Ours {
                    let decision = if allow { "accept" } else { "decline" };
                    self.send(
                        json!({"jsonrpc": "2.0", "id": id, "result": {"decision": decision}}),
                    );
                }
            }
            _ => {
                // Couldn't be shown: declined in a turn of the daemon's, so it doesn't wait on
                // a device; the Mac's to answer otherwise.
                if owner == Owner::Ours {
                    self.send(
                        json!({"jsonrpc": "2.0", "id": id, "result": {"decision": "decline"}}),
                    );
                }
            }
        }
    }

    async fn notification(&mut self, method: &str, p: &Value) {
        // A call of a tool is over with its item, or its turn.
        let over = |c: &ToolCall| match method {
            "item/completed" => p.pointer("/item/id") == Some(&json!(c.item)),
            "turn/completed" => p.pointer("/turn/id") == Some(&json!(c.turn)),
            _ => false,
        };
        let waiting = self.tool_calls.len();
        self.tool_calls.retain(|c| !over(c));
        // (one declined for it is no longer here)
        if method == "item/completed" && self.tool_calls.len() < waiting {
            self.tools_unanswered = false;
        }
        let thread = p.get("threadId").and_then(Value::as_str);
        if thread.is_some_and(|t| t != self.thread) || (!self.open && method != "thread/closed") {
            if let Some(t) = thread
                && self.open
                && (self.work.iter().any(|w| w.id == t) || self.running.contains_key(t))
            {
                self.subagent_said(method, p, t);
            }
            return;
        }
        self.track(method, p);
        self.note_output(method, p);
        let turn = p
            .get("turnId")
            .or_else(|| p.pointer("/turn/id"))
            .and_then(Value::as_str);
        if turn.is_some_and(|t| self.ended.iter().any(|e| e == t)) {
            // Of a turn that is over: past.
            return;
        }
        if let Some(turn) = p.get("turnId").and_then(Value::as_str) {
            self.note_turn(turn);
        }
        match method {
            "turn/started" => {
                let id = p
                    .pointer("/turn/id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                if id.is_some()
                    && self
                        .turn
                        .as_ref()
                        .is_some_and(|t| t.id.is_some() && t.id != id)
                {
                    // Another turn starts: the one followed is over (its end came while the
                    // daemon wasn't connected), and the session shows its end first.
                    self.turn_over(None).await;
                }
                self.turn_started(id.clone());
                // Its start came on this connection: the first message of it that follows
                // opened it.
                if let Some(t) = self.turn.as_mut()
                    && t.id == id
                    && t.prompt.is_none()
                {
                    t.opened = true;
                }
            }
            "turn/completed" => {
                let turn = p.get("turn").cloned().unwrap_or(Value::Null);
                let id = turn.get("id").and_then(Value::as_str);
                let current = match &self.turn {
                    Some(t) => t.id.is_none() || t.id.as_deref() == id,
                    // A turn the driver never saw start (begun before the thread was opened).
                    None => true,
                };
                if !current {
                    return;
                }
                if self.turn.is_none() {
                    self.turn = Some(Turn {
                        id: id.map(str::to_owned),
                        owner: Owner::Mac,
                        shown: false,
                        last_text: None,
                        prompt: None,
                        opened: false,
                        reads: 0,
                        verified: false,
                        own: false,
                        joined: false,
                    });
                }
                if turn.get("status").and_then(Value::as_str) == Some("failed") {
                    let why = turn
                        .pointer("/error/message")
                        .and_then(Value::as_str)
                        .unwrap_or("the turn failed");
                    self.e().owned_notice(
                        &self.sid,
                        "turn.failed",
                        Text::plain(crate::util::truncate_chars(why, 500)),
                    );
                }
                self.turn_over(Some(&turn)).await;
            }
            "item/started" => {
                let item = p.get("item").cloned().unwrap_or(Value::Null);
                let turn = p.get("turnId").and_then(Value::as_str).map(str::to_owned);
                self.item_started(&item, turn.as_deref()).await;
            }
            "item/completed" => {
                let item = p.get("item").cloned().unwrap_or(Value::Null);
                let turn = p.get("turnId").and_then(Value::as_str).map(str::to_owned);
                self.item_completed(&item, turn.as_deref()).await;
            }
            "serverRequest/resolved" => self.resolved(p),
            "thread/name/updated" => {
                if let Some(name) = p.get("threadName").and_then(Value::as_str) {
                    self.e().owned_title(&self.sid, name);
                }
            }
            "thread/settings/updated" => {
                // What the thread runs with is read at its opening only: each turn of the
                // daemon's names its own settings.
                let s = p.get("threadSettings").cloned().unwrap_or(Value::Null);
                if let Some(m) = s.get("model").and_then(Value::as_str) {
                    self.model = m.to_owned();
                }
                self.effort = s.get("effort").and_then(Value::as_str).map(str::to_owned);
                self.reported_since = true;
                self.reported = Some(s);
                self.tell_runs();
            }
            "thread/closed" if !self.closing => {
                // Codex unloaded the thread: lost, as a connection is.
                tracing::warn!(sid = %self.sid, "Codex closed the thread");
                self.gone = true;
            }
            _ => {}
        }
    }

    /// A notification names turn `id`: a turn followed since before it had a name (the
    /// thread opened again during it) takes it, so it can be stopped.
    fn note_turn(&mut self, id: &str) {
        if let Some(t) = self.turn.as_mut()
            && t.id.is_none()
        {
            t.id = Some(id.to_owned());
        }
    }

    fn turn_started(&mut self, id: Option<String>) {
        self.idle_since = None;
        self.ran = true;
        self.ran_known = true;
        self.turns += 1;
        match &mut self.turn {
            Some(t) if t.id.is_none() => t.id = id,
            Some(t) if t.id == id => {}
            _ => {
                // The daemon's only once Codex's answer to its `turn/start` named it; one
                // that starts while that answer (or a compaction's turn, once asked for) is
                // still to come isn't told yet; any other is the Mac's. A `/compact` whose
                // settings are still being set has started nothing.
                let asked = if self.compacting.is_some() {
                    self.compact_sent
                } else {
                    self.starting.is_some()
                };
                let owner = if id.is_some() && id == self.ours_turn {
                    Owner::Ours
                } else if asked {
                    Owner::Unknown
                } else {
                    Owner::Mac
                };
                // Settled: Codex's answer named it before it started (the instruction's), or
                // it started on this connection while no instruction of the daemon's could
                // have (none sent, none unanswered). The message that opened it still has
                // the last word.
                let verified = match owner {
                    Owner::Ours => true,
                    Owner::Mac => id.is_some() && !self.instruction_unanswered(),
                    _ => false,
                };
                self.turn = Some(Turn {
                    id,
                    owner,
                    // A turn of the daemon's shows from its instruction; one not told yet
                    // shows as the instruction's until it is told to be the Mac's.
                    shown: owner != Owner::Mac,
                    last_text: None,
                    prompt: None,
                    opened: false,
                    reads: 0,
                    verified,
                    own: false,
                    joined: false,
                });
            }
        }
    }

    /// An instruction (or `/compact`) of the daemon's went unanswered and what became of
    /// it is still being read: a turn that starts may be its.
    fn instruction_unanswered(&self) -> bool {
        self.calls.values().any(|(c, _)| {
            matches!(
                c,
                Call::Recover { .. }
                    | Call::Running {
                        command_id: Some(_),
                        ..
                    }
            )
        })
    }

    /// Codex answered the daemon's `turn/start` with turn `id`.
    async fn turn_named(&mut self, id: Option<String>) {
        self.ran = true;
        self.ran_known = true;
        if id.as_ref().is_some_and(|i| self.ended.contains(i)) {
            // Over already (its completion came before the answer): it tells nothing of the
            // turn that runs now, if one does.
            return;
        }
        self.ours_turn = id.clone();
        match self.turn.as_mut() {
            None => {
                // Named before any turn started on this connection: the instruction began
                // it (one it was folded into would have started first).
                self.turn = Some(Turn {
                    id,
                    owner: Owner::Ours,
                    shown: true,
                    last_text: None,
                    prompt: None,
                    opened: false,
                    reads: 0,
                    verified: true,
                    own: false,
                    joined: false,
                });
            }
            Some(t) if t.owner == Owner::Unknown => {
                let named = id.is_some() && (t.id.is_none() || t.id == id);
                if named && t.id.is_none() {
                    t.id = id;
                }
                if named && !t.opened {
                    // Named, but its start didn't come on this connection, so the message
                    // that opened it won't be known by what comes: unsure (a later message
                    // naming the instruction has its opening read).
                    self.turn_is(Owner::Unsure).await;
                    return;
                }
                // A turn that started before the answer came is the one the instruction
                // started, or one of the Mac's it was folded into (Codex answers with that
                // turn's id then): its first message tells, by the client it names.
                if !named {
                    self.turn_is(Owner::Mac).await;
                }
            }
            // The Mac's (the instruction was folded into it, or its turn starts after), or
            // the daemon's already.
            Some(_) => {}
        }
    }

    /// Codex's answer to the daemon's `turn/start` named the turn that runs.
    fn named(&self) -> bool {
        self.turn
            .as_ref()
            .and_then(|t| t.id.as_deref())
            .is_some_and(|id| self.ours_turn.as_deref() == Some(id))
    }

    /// The turn not told yet is `owner`'s: one of the Mac's shows with its prompt, and
    /// its requests are handled.
    async fn turn_is(&mut self, owner: Owner) {
        if owner == Owner::Mac {
            // Who started it may be the app.
            self.tools_unanswered = false;
        }
        let Some(t) = self.turn.as_mut() else {
            return;
        };
        if t.owner != Owner::Unknown {
            return;
        }
        t.owner = owner;
        if owner == Owner::Mac && !(t.own && t.shown) {
            t.shown = false;
            let prompt = t.prompt.clone();
            self.ensure_shown(prompt).await;
        }
        for (id, method, p) in std::mem::take(&mut self.parked) {
            Box::pin(self.request(id, &method, &p)).await;
        }
    }

    /// A turn started at the Mac shows in the session once it has its prompt (or its first
    /// item, if it has none).
    async fn ensure_shown(&mut self, prompt: Option<String>) {
        if self.turn.is_none() {
            self.turn_started(None);
        }
        let Some(t) = self.turn.as_mut() else {
            return;
        };
        if t.shown {
            return;
        }
        t.shown = true;
        t.own = true;
        let joined = std::mem::take(&mut t.joined);
        let mut input = self.input("UserPromptSubmit");
        input["prompt"] = json!(prompt.unwrap_or_default());
        input["denrei_joined"] = json!(joined);
        self.hook("UserPromptSubmit", input).await;
    }

    /// A user message of turn `turn` (its start or its end, whichever comes first): the
    /// first of the turn that follows is its prompt, and the one that opened it settles whose
    /// the turn is.
    async fn user_message(&mut self, item: &Value, turn: Option<&str>) {
        // Of the turn followed only: one Codex names by another id says nothing of it.
        if turn.is_some()
            && self
                .turn
                .as_ref()
                .is_some_and(|t| t.id.is_some() && t.id.as_deref() != turn)
        {
            return;
        }
        let text = user_text(item);
        let client = item.get("clientId").and_then(Value::as_str);
        let first = self.turn.as_ref().is_some_and(|t| t.prompt.is_none());
        // Only the message that opened the turn tells whose it is: the first that comes
        // after its start came on this connection. Codex folds an instruction sent while a
        // turn of the Mac's begins into that turn, so a later message naming the instruction
        // says nothing of whose the turn is.
        let opening = first && self.turn.as_ref().is_some_and(|t| t.opened);
        // Codex gives each user message the `clientUserMessageId` it was sent with, and the
        // daemon always sends one: a message with none isn't the instruction.
        let names_ours = client.is_some() && self.sent.as_deref() == client;
        if let Some(t) = self.turn.as_mut()
            && t.prompt.is_none()
        {
            t.prompt = Some(text.clone());
        }
        if opening {
            // It settles whose the turn is, whatever it was taken to be: one that names the
            // daemon's instruction makes it its turn; one that names another's, or any in a
            // compaction's turn, the Mac's.
            let ours = names_ours && self.compacting.is_none();
            self.opener_is(if ours { Owner::Ours } else { Owner::Mac })
                .await;
        } else if let Some(t) = self
            .turn
            .as_mut()
            .filter(|t| !t.verified && t.reads < OPENING_READS)
            && let Some(id) = t.id.clone()
        {
            // Whose the turn is isn't settled, and this message may not be the one that
            // opened it: Codex's list of the turn tells.
            t.reads += 1;
            self.call(
                "thread/turns/list",
                json!({"threadId": self.thread, "limit": READ_TURNS, "sortDirection": "desc", "itemsView": "summary"}),
                Call::Opening { turn: id },
            );
        }
        // One told, the Mac's or the daemon's, shows with it if it doesn't yet (a turn of the
        // daemon's shows from its instruction already, but for one that began unheard of).
        match self.turn.as_ref().map(|t| t.owner) {
            Some(Owner::Unknown | Owner::Unsure) => {}
            _ => self.ensure_shown(Some(text)).await,
        }
    }

    /// The turn not told yet has a compaction item while the daemon's `/compact` was asked
    /// for: it is taken for the daemon's. It isn't settled by that: Codex's answer names no
    /// turn, and the Mac's own compaction, begun as the daemon asked, shows the same item,
    /// so a device's stop of it isn't sent.
    async fn compaction_is_ours(&mut self) {
        if self.compacting.is_some() && self.compact_sent {
            self.turn_is(Owner::Ours).await;
        }
    }

    async fn item_started(&mut self, item: &Value, turn: Option<&str>) {
        let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
        if kind == "userMessage" {
            return self.user_message(item, turn).await;
        }
        if kind == "contextCompaction" {
            self.compaction_is_ours().await;
        }
        let Some((tool, tool_input)) = tool_of(item) else {
            return;
        };
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        // Only a patch made exactly from the item's changes is one an approval shows.
        if kind == "fileChange"
            && let Some(patch) = patch_of(item)
        {
            self.patches.insert(id.clone(), patch);
        }
        self.ensure_shown(None).await;
        let mut input = self.input("PreToolUse");
        input["tool_name"] = json!(tool);
        input["tool_input"] = tool_input.clone();
        input["tool_use_id"] = json!(id);
        self.items.insert(id, (tool, tool_input));
        // Its answer stops nothing: Codex has no request that lets a client refuse a call
        // before it runs (docs/spec/06-security.md, T19).
        self.hook("PreToolUse", input).await;
    }

    async fn item_completed(&mut self, item: &Value, turn: Option<&str>) {
        let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
        if kind == "userMessage" {
            // Its start may not have come (lost with a connection): its end tells the same.
            return self.user_message(item, turn).await;
        }
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        self.settle_answers(&id, item.get("status").and_then(Value::as_str));
        match kind {
            "agentMessage" => {
                if let (Some(t), Some(text)) =
                    (self.turn.as_mut(), item.get("text").and_then(Value::as_str))
                {
                    t.last_text = Some(text.to_owned());
                }
            }
            "plan" => {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    self.e().owned_text(&self.sid, text);
                }
            }
            "contextCompaction" => {
                self.compaction_is_ours().await;
                self.e().owned_compacted(&self.sid, None, None);
            }
            _ => {
                self.patches.remove(&id);
                let Some((tool, tool_input)) = self.items.remove(&id) else {
                    return;
                };
                let mut input = self.input("PostToolUse");
                input["tool_name"] = json!(tool);
                input["tool_input"] = tool_input;
                input["tool_use_id"] = json!(id);
                input["tool_response"] = tool_response(&tool, item);
                self.hook("PostToolUse", input).await;
            }
        }
    }

    /// Item `item` ended with `status`: which answer counted for the decisions sent for it.
    /// Run (completed or failed) after an accept, or declined after a decline, is the
    /// device's; the other way round, another client's; anything else (no status, or more
    /// than one decision for the item) isn't known.
    fn settle_answers(&mut self, item: &str, status: Option<&str>) {
        let keys: Vec<String> = self
            .answered
            .iter()
            .filter(|(_, a)| a.item.as_deref() == Some(item))
            .map(|(k, _)| k.clone())
            .collect();
        let single = keys.len() == 1;
        for k in keys {
            let a = self.answered.remove(&k).expect("listed");
            let went = match (status, a.accepted) {
                (Some("completed" | "failed"), true) | (Some("declined"), false) => Some(true),
                (Some("declined"), true) | (Some("completed"), false) => Some(false),
                _ => None,
            };
            let mut e = self.e();
            match went.filter(|_| single) {
                Some(true) => e.decision_delivered(a.key),
                Some(false) => e.owned_decided_elsewhere(&self.sid, a.key),
                None => e.decision_undelivered(&self.sid, a.key),
            }
        }
    }

    /// A turn ended (`turn`: Codex's report of it, `None` when it ended unseen): `Stop`, with
    /// its last reply, and then the next instruction or a wait for one.
    async fn turn_over(&mut self, turn: Option<&Value>) {
        if self
            .turn
            .as_ref()
            .is_some_and(|t| t.owner == Owner::Unknown)
        {
            // Ended before it was told: a compaction's is the daemon's; one its
            // instruction's answer named may be the daemon's.
            let owner = if self.compacting.is_some() && self.compact_sent {
                Owner::Ours
            } else if self.named() {
                Owner::Unsure
            } else {
                Owner::Mac
            };
            self.turn_is(owner).await;
        }
        // Whose the turn is holds for what it leaves running.
        self.settle_work();
        let Some(t) = self.turn.take() else {
            return;
        };
        // Codex resolves a turn's requests with its end.
        self.left.retain(|(_, _, turn)| *turn != t.id);
        self.turns += 1;
        if let Some(id) = &t.id {
            self.note_ended(id);
        }
        if !t.shown && turn.is_some() {
            // A turn of the Mac's the session never showed (no item came): it is shown now,
            // so that its end is one.
            self.turn = Some(t);
            self.ensure_shown(None).await;
            return Box::pin(self.turn_over(turn)).await;
        }
        if self
            .stopped
            .take()
            .is_some_and(|s| t.id.as_ref() == Some(&s))
        {
            self.after_stop();
        }
        let mut input = self.input("Stop");
        // A turn that was interrupted has no last reply: what it said on the way stays that.
        let interrupted =
            turn.and_then(|t| t.get("status")).and_then(Value::as_str) == Some("interrupted");
        if let Some(text) = t.last_text.as_ref().filter(|_| !interrupted) {
            input["last_assistant_message"] = json!(text);
        }
        match turn.and_then(|t| t.get("status")).and_then(Value::as_str) {
            Some("completed") => {}
            Some("failed") => input["denrei_end"] = json!("failed"),
            // Interrupted, or its end came while the daemon wasn't connected.
            _ => input["denrei_end"] = json!("unknown"),
        }
        // As last read; read again below.
        input["background_tasks"] = self.tasks.shown.clone();
        self.decline_subagents();
        self.after_turn();
        let reply = self.hook("Stop", input).await;
        self.ask_work(false);
        self.take(reply).await;
    }

    /// Turn `id` is over: a late word of it is past.
    fn note_ended(&mut self, id: &str) {
        // One End left, not told, needs no telling any more.
        self.work.retain(|w| w.id != id);
        if self.ended.iter().any(|e| e == id) {
            return;
        }
        // Room for several reads' lists of turns (`READ_TURNS` each).
        if self.ended.len() == 4 * READ_TURNS as usize {
            self.ended.pop_front();
        }
        self.ended.push_back(id.to_owned());
    }

    /// What a turn left (its tool calls, its requests) is over with it.
    fn after_turn(&mut self) {
        self.items.clear();
        self.patches.clear();
        self.parked.clear();
        self.compacting = None;
        // Codex resolves its requests with the turn. A decision whose item never ended
        // isn't known to be the one that counted.
        for (_, a) in std::mem::take(&mut self.answered) {
            self.e().decision_undelivered(&self.sid, a.key);
        }
        self.asking.clear();
        self.idle_since = Some(Instant::now());
    }

    /// A stop of turn `turn_gen`: the turn is interrupted, if it is still the one running.
    fn interrupt(&mut self, turn_gen: i64) {
        // Sent only for a turn known by its id whose owner is settled: until the message
        // that opened it tells, the generation the session shows it under is provisional
        // (the turn may be the Mac's, shown under the instruction's), so a stop of it isn't
        // sent, and the device can stop it again once it shows as it is.
        // Only one shown, too: a turn of the Mac's not shown yet isn't the one the generation
        // stopped is.
        let known = self
            .turn
            .as_ref()
            .and_then(|t| t.id.clone().filter(|_| t.verified && t.shown));
        if self.tx.is_none() || !self.open || (self.reconciling && known.is_none()) {
            // Sent once the thread is open and the turn that runs is known, if it is still this
            // one. A turn known by its id, and settled, is stopped by it, which stops no other.
            self.pending_stop = Some(turn_gen);
            return;
        }
        if !self.e().owned_interrupt_due(&self.sid, turn_gen) {
            return;
        }
        let Some(turn) = known else {
            let why = if self.turn.is_some() {
                Text::plain("the turn isn't known yet")
            } else {
                Text::nothing_running()
            };
            self.e().owned_interrupt_failed(&self.sid, turn_gen, why);
            return;
        };
        self.call(
            "turn/interrupt",
            json!({"threadId": self.thread, "turnId": turn}),
            Call::Interrupt { turn_gen },
        );
        self.note_interrupt(&turn);
        self.stopped = Some(turn);
        // Sent: what a stop denies is denied with it (`decline`), and only then.
        self.e().codex_interrupt_sent(&self.sid, turn_gen);
    }

    /// The engine lets the thread go: the daemon unsubscribes from it, and it stays Codex's.
    /// What it runs of the session is ended first when asked (`interrupt`), or when a stop is
    /// still under way: an interrupt sent as the connection closes may not reach the turn.
    fn close(&mut self, interrupt: bool) {
        if self.closing {
            return;
        }
        self.closing = true;
        let stopping =
            self.stopped.is_some() || self.stopping_work > 0 || self.pending_stop.is_some();
        if (interrupt || stopping) && self.open_once() {
            self.close_ends = true;
            return;
        }
        if self.source.is_some() && self.calls.values().any(|(c, _)| matches!(c, Call::Start)) {
            // A copy on its way is waited for a moment, to be taken away again.
            self.close_by = Some(Instant::now() + CLOSE_WAIT);
            return;
        }
        self.unsubscribe();
    }

    /// The session is being ended: nothing is started in the thread any more, and what it
    /// runs is ended (`end_work`), while the thread is followed on.
    fn end_asked(&mut self) {
        if self.leaving() {
            return;
        }
        self.ending = true;
        self.end_by = Some(Instant::now() + STARTING_WAIT);
        if let Some(d) = self.offered.take() {
            self.e().codex_offer_withdrawn(&self.sid, d.waiter);
        }
    }

    /// Starts ending what the thread runs, if that is due (End, or the thread let go of with
    /// it): on this connection if it is up, and else, or if that fails, on one of its own. An
    /// instruction being started is waited for a moment, so the turn it begins is there.
    fn end_work(&mut self, connector: &std::sync::Arc<dyn Connector>) {
        if self.end_runs || !(self.ending || self.close_ends) {
            return;
        }
        if self.ending && self.starting.is_some() && self.end_by.is_some() {
            return;
        }
        self.end_runs = true;
        self.end_by = None;
        let (tx, connector) = (self.ev_tx.clone(), connector.clone());
        let rpc = (self.open && self.tx.is_some()).then(|| work::Rpc::Driver(tx.clone()));
        let cwd = self.cwd.clone();
        let mut known = work::Known::new(self.engine.clone(), Some(tx.clone()), self.whose());
        tokio::spawn(async move {
            let r = work::end(rpc, &*connector, &cwd, &mut known).await;
            let _ = tx.send(Event::Ended(r));
        });
    }

    /// What the thread ran has ended, or isn't known to have.
    async fn ended(&mut self, r: Result<work::Left, Text>) {
        self.end_runs = false;
        self.close_ends = false;
        if !std::mem::take(&mut self.ending) {
            // The thread is let go of either way.
            match r {
                Ok(left) if !left.unsure.is_empty() => {
                    tracing::warn!(sid = %self.sid, unsure = ?left.unsure, "the thread may run something of the session");
                }
                Ok(_) => {}
                Err(why) => {
                    tracing::warn!(sid = %self.sid, %why, "what the thread runs isn't known to have ended");
                }
            }
            return self.unsubscribe();
        }
        let follows = !self.closing;
        match r {
            // The engine lets the thread go.
            Ok(left) if left.unsure.is_empty() => {
                // Ended here, it may go on in the ChatGPT app next.
                // What the Mac has running there goes on for that minute, as it would have.
                self.free_soon = !left.mac;
                return self.e().codex_ended(&self.sid, self.run, left.mac);
            }
            Ok(left) => {
                let (named, more) = left.named();
                work::tell(&mut self.work, named);
                self.sync_work();
                self.e()
                    .codex_end_unsure(&self.sid, self.run, named, more, follows);
            }
            Err(why) => self.e().codex_end_failed(&self.sid, self.run, why, follows),
        }
        if !follows {
            return self.unsubscribe();
        }
        self.ask_work(false);
        if self.turn.is_none() {
            self.idle_since.get_or_insert_with(Instant::now);
            let again = self.e().owned_rewait(&self.sid, self.run);
            self.take(again).await;
        }
    }

    /// The run is over: an End, or the end of what the thread runs, still under way or due is
    /// waited for (its requests go over a connection of its own by now), unless the daemon
    /// stops.
    async fn finish(
        &mut self,
        connector: &std::sync::Arc<dyn Connector>,
        rx: &mut mpsc::UnboundedReceiver<ToDriver>,
        ev_rx: &mut mpsc::UnboundedReceiver<Event>,
    ) {
        self.closing = true;
        self.tx = None;
        self.open = false;
        self.asks.clear();
        self.starting = None;
        self.close_ends &= self.open_once();
        self.end_work(connector);
        while self.end_runs {
            tokio::select! {
                Some(e) = ev_rx.recv() => {
                    match e {
                        Event::Ended(r) => self.ended(r).await,
                        Event::Whose(tx) => {
                            let _ = tx.send(self.whose());
                        }
                        // Its requests have no connection of the driver's any more: dropped.
                        _ => {}
                    }
                }
                m = rx.recv() => if matches!(m, Some(ToDriver::Shutdown) | None) {
                    return;
                },
            }
        }
    }

    /// The commands a stopped turn waited for are ended, beside the driver: the next turn
    /// doesn't wait for it.
    fn after_stop(&mut self) {
        let items = std::mem::take(&mut self.tasks.stopped);
        if items.is_empty() {
            return;
        }
        self.stopping_work += 1;
        self.ending(&items);
        let (tx, thread) = (self.ev_tx.clone(), self.thread.clone());
        tokio::spawn(async move {
            let r = work::after_stop(work::Rpc::Driver(tx.clone()), &thread, &items).await;
            let _ = tx.send(Event::Stopped(r));
        });
    }

    /// Whose the thread's work is, as far as the driver knows.
    fn whose(&self) -> work::Whose {
        let turn = match &self.turn {
            Some(t) => t.id.clone().map(|id| {
                // One taken for the daemon's is, here: a compaction's, which no message opens.
                let owner = match t.owner {
                    Owner::Ours => WorkOwner::Ours,
                    _ => self.work_owner(&id),
                };
                (id, owner)
            }),
            None => self
                .stored_turn
                .as_ref()
                .map(|(id, o)| (id.clone(), o.of_work())),
        };
        work::Whose {
            thread: self.thread.clone(),
            sent: self.sent.clone(),
            turn,
            work: self.work.clone(),
        }
    }

    /// Whose what turn `turn` started is: settled for the turn that runs by what settles whose
    /// it is, and for one before by what it started then.
    fn work_owner(&self, turn: &str) -> WorkOwner {
        if turn == work::BEFORE || self.typed.as_deref() == Some(turn) {
            return WorkOwner::Mac;
        }
        if let Some(t) = self
            .turn
            .as_ref()
            .filter(|t| t.id.as_deref() == Some(turn) && t.verified)
        {
            return match t.owner {
                Owner::Ours => WorkOwner::Ours,
                // A turn with no message isn't told by whose it was taken to be (Codex may have
                // begun it itself).
                Owner::Mac if t.prompt.is_some() => WorkOwner::Mac,
                _ => WorkOwner::Unsure,
            };
        }
        self.work
            .iter()
            .find(|w| w.turn == turn && w.id != turn && w.owner != WorkOwner::Unsure)
            .map_or(WorkOwner::Unsure, |w| w.owner)
    }

    /// Turn `turn` started command or subagent `id`. Seen to start, it is known: that replaces
    /// what was taken from finding it running (`BEFORE`, or as End left it), unless less is
    /// known of the turn.
    fn began(&mut self, id: &str, turn: &str, agent: bool) {
        if id.is_empty() {
            return;
        }
        if let Some(at) = self.work.iter().position(|w| w.id == id) {
            let was = &self.work[at];
            let guessed = was.turn == work::BEFORE || was.turn.is_empty();
            let runs = self
                .turn
                .as_ref()
                .is_some_and(|t| t.id.as_deref() == Some(turn));
            if !guessed
                || turn == work::BEFORE
                || (!runs && self.work_owner(turn) == WorkOwner::Unsure)
            {
                return;
            }
            self.work.remove(at);
        }
        // The subagents stay listed, idle or not: the oldest go (their ids are UUIDv7).
        if self.work.len() >= MAX_WORK
            && let Some(at) = (0..self.work.len()).min_by_key(|i| &self.work[*i].id)
        {
            self.work.remove(at);
        }
        self.work.push(CodexWork {
            id: id.to_owned(),
            turn: turn.to_owned(),
            owner: self.work_owner(turn),
            agent,
            told: false,
            missed: false,
        });
        if agent && turn != work::BEFORE {
            self.e().agent_began(&self.sid, id, "");
        }
    }

    /// Whose the turn that runs is, once that is settled, holds for what it started.
    fn settle_work(&mut self) {
        let Some(turn) = self.turn.as_ref().and_then(|t| t.id.clone()) else {
            return;
        };
        let owner = self.work_owner(&turn);
        if owner != WorkOwner::Unsure {
            for w in self.work.iter_mut().filter(|w| w.turn == turn) {
                w.owner = owner;
            }
        }
    }

    /// The engine stores what the thread's turns started.
    fn sync_work(&mut self) {
        self.settle_work();
        if self.bound && self.work != self.told_work {
            self.told_work = self.work.clone();
            self.e().codex_work(&self.sid, self.run, &self.work);
        }
    }

    /// Which turn started the command or subagent a notification is about; and a command left
    /// running that ended after its turn, which devices are told of.
    fn track(&mut self, method: &str, p: &Value) {
        let (Some(item), Some(turn)) = (p.get("item"), p.get("turnId").and_then(Value::as_str))
        else {
            return;
        };
        for (agent, started) in subagents_of(method, item) {
            if started {
                self.began(&agent, turn, true);
            } else if agent != self.thread {
                // Work given to one another's turn started is of both.
                let owner = self.work_owner(turn);
                if let Some(w) = self.work.iter_mut().find(|w| w.id == agent)
                    && w.owner != owner
                {
                    w.owner = WorkOwner::Unsure;
                }
            }
        }
        let s = |k: &str| item.get(k).and_then(Value::as_str);
        match (method, s("type")) {
            ("item/started", Some("commandExecution")) => {
                if s("source") == Some("userShell") {
                    self.typed = Some(turn.to_owned());
                }
                self.began(s("id").unwrap_or_default(), turn, false);
            }
            ("item/completed", Some("commandExecution")) => {
                let id = s("id").unwrap_or_default();
                self.work.retain(|w| w.id != id);
                let by_itself = self.command_over(item);
                if let Some(command) = self.running.remove(id).flatten() {
                    // One a stop or End ended isn't news, nor one of the turn that runs, which
                    // shows it.
                    let in_turn = self
                        .turn
                        .as_ref()
                        .is_some_and(|t| t.id.as_deref() == Some(turn));
                    if by_itself && !in_turn && !self.leaving() {
                        let exit = item.get("exitCode").and_then(Value::as_i64);
                        self.e().owned_command_ended(&self.sid, &command, exit);
                    }
                    self.ask_work(false);
                }
            }
            _ => {}
        }
    }

    /// Reads what the thread has running besides its turn, for devices to be shown it, or
    /// (`idle`) to let go of the thread if nothing is.
    fn ask_work(&mut self, idle: bool) {
        if self.leaving() || !self.open {
            return;
        }
        if self.asking_work {
            self.work_again = true;
            self.again_idle |= idle;
            if idle {
                self.idle_since.get_or_insert_with(Instant::now);
            }
            return;
        }
        self.asking_work = true;
        let first = std::mem::take(&mut self.first_work);
        let (tx, thread, turns) = (self.ev_tx.clone(), self.thread.clone(), self.turns);
        let mut known = work::Known::new(self.engine.clone(), Some(tx.clone()), self.whose());
        tokio::spawn(async move {
            let r = work::running(&work::Rpc::Driver(tx.clone()), &thread, &mut known).await;
            let _ = tx.send(Event::Work {
                first,
                idle,
                turns,
                r,
            });
        });
    }

    fn work_read(&mut self, first: bool, idle: bool, turns: u64, r: Result<Vec<Value>, Text>) {
        self.asking_work = false;
        let again = std::mem::take(&mut self.work_again);
        let quiet = !self.leaving() && self.open && !self.busy();
        match r {
            Ok(list) => {
                let id = |t: &Value| t.get("id").and_then(Value::as_str).map(str::to_owned);
                if first && !self.known {
                    // Nothing of the session's ran as the thread was opened: it is the Mac's.
                    for t in &list {
                        match t.get("top").and_then(Value::as_str) {
                            Some(top) => self.began(top, work::BEFORE, true),
                            None => self.began(&id(t).unwrap_or_default(), work::BEFORE, false),
                        }
                    }
                }
                self.known = true;
                self.settle_missed(&list);
                if self.turn.is_none() && turns == self.turns {
                    // Between turns the list is all there is: a command not in it has ended. A
                    // subagent stays known, and is news again if it runs later.
                    let listed = |i: &str| list.iter().any(|t| id(t).as_deref() == Some(i));
                    self.work
                        .retain(|w| w.agent || w.id == w.turn || listed(&w.id));
                }
                // One runs while it or a subagent under it does.
                let tops: Vec<&str> = list
                    .iter()
                    .filter_map(|t| t.get("top").and_then(Value::as_str))
                    .collect();
                for w in self.work.iter_mut().filter(|w| w.agent) {
                    w.told &= tops.contains(&w.id.as_str());
                }
                self.sync_work();
                if !self.leaving() {
                    let list = self.beside_the_turn(&list);
                    self.subagents_over(&list);
                    self.note_agents(&list);
                    self.running = list
                        .iter()
                        .filter_map(|t| {
                            let command = (t.get("type").and_then(Value::as_str) == Some("shell"))
                                .then(|| t.get("description").and_then(Value::as_str))
                                .flatten()
                                .map(str::to_owned);
                            Some((id(t)?, command))
                        })
                        .collect();
                    let empty = list.is_empty();
                    self.tasks.shown = json!(list);
                    self.e().owned_background(
                        &self.sid,
                        self.run,
                        &json!({"background_tasks": list}),
                    );
                    self.tasks_settled();
                    if idle && empty && quiet && !again {
                        self.e().owned_idle(&self.sid, self.run);
                    }
                }
            }
            Err(why) => {
                // Not known: the thread is kept, and asked again.
                tracing::warn!(sid = %self.sid, %why, "what the Codex thread runs can't be read");
                if first {
                    self.first_work = true;
                }
            }
        }
        if idle && quiet {
            self.idle_since.get_or_insert_with(Instant::now);
        }
        if again {
            // One that was to let go of the thread still is: this answer may be of before.
            let idle = std::mem::take(&mut self.again_idle) || idle;
            self.ask_work(idle);
        }
    }

    /// Whose work the subagents do that ran while the daemon didn't follow the thread, as `list`,
    /// just read, says. What was heard since only takes from it that it is the session's.
    fn settle_missed(&mut self, list: &[Value]) {
        for w in self.work.iter_mut().filter(|w| w.missed) {
            let its = list.iter().filter(|t| t.get("top") == Some(&json!(w.id)));
            let told: Option<Vec<WorkOwner>> = its
                .map(|t| serde_json::from_value(t.get("settled")?.clone()).ok()?)
                .collect();
            let Some(told) = told.filter(|t| !t.is_empty()) else {
                continue;
            };
            w.missed = false;
            if w.owner == WorkOwner::Ours && !told.iter().all(|o| *o == WorkOwner::Ours) {
                let macs = told.iter().all(|o| *o == WorkOwner::Mac);
                w.owner = if macs {
                    WorkOwner::Mac
                } else {
                    WorkOwner::Unsure
                };
            }
        }
    }

    /// The run ends. One that opened the thread to free it sooner waits until it is unloaded: the
    /// next run would open the same one, and keep it with that second for good, so that a
    /// connection lost for a moment would end what runs in it.
    fn let_go(&mut self) {
        let wait = if self.rejoined {
            UNLOAD_WAIT
        } else {
            Duration::ZERO
        };
        self.close_by = Some(Instant::now() + wait);
        self.rejoined = false;
    }

    fn unsubscribe(&mut self) {
        if self.tx.is_none() || self.thread.is_empty() || !self.open {
            self.close_by = Some(Instant::now());
            return;
        }
        self.call(
            "thread/unsubscribe",
            json!({"threadId": self.thread}),
            Call::Unsubscribe,
        );
        self.close_by = Some(Instant::now() + CLOSE_WAIT);
    }

    /// The connection is gone: what was in flight on it isn't known to have arrived.
    fn lost(&mut self) {
        self.tx = None;
        self.open = false;
        self.reported = None;
        work::missed(&mut self.work);
        // What came on the connection is gone with it; a stop waiting for the turn to be
        // known wasn't sent, and waits for the next connection.
        self.reconciling = false;
        self.held.clear();
        self.not_ended();
        // A stop that may not have reached Codex is told to have failed, so the device can
        // ask again; the turn goes on as far as denrei knows.
        let stops: Vec<i64> = self
            .calls
            .values()
            .filter_map(|(c, _)| match c {
                Call::Interrupt { turn_gen } if *turn_gen >= 0 => Some(*turn_gen),
                _ => None,
            })
            .collect();
        self.calls.clear();
        self.asks.clear();
        for turn_gen in stops {
            self.e().owned_interrupt_failed(
                &self.sid,
                turn_gen,
                Text::plain("the connection to Codex was lost"),
            );
        }
        if let Some(c) = self.starting.take() {
            self.e().owned_unwritten(&self.sid, &c);
        }
        if let Some(d) = self.offered.take() {
            self.e().codex_offer_withdrawn(&self.sid, d.waiter);
        }
        self.compacting = None;
        self.tool_calls.clear();
        self.parked.clear();
        self.left.clear();
        for (_, a) in std::mem::take(&mut self.asking) {
            let mut e = self.e();
            e.owned_approval_cancelled(&self.sid, a.key);
            e.decision_undelivered(&self.sid, a.key);
        }
        for (_, a) in std::mem::take(&mut self.answered) {
            self.e().decision_undelivered(&self.sid, a.key);
        }
    }

    /// The run is over: reported as its end.
    fn end(mut self) {
        let closing = self.closing;
        self.lost();
        if let Some(turn_gen) = self.pending_stop.take() {
            let why = Text::plain("the connection to Codex was lost");
            self.e().owned_interrupt_failed(&self.sid, turn_gen, why);
        }
        let why = match self.failure.take().or(self.failed_copy.take()) {
            Some(f) => Some(f),
            None if closing => None,
            None => Some(Text::codex_connection_lost()),
        };
        if self.bound {
            self.e().owned_exited(&self.sid, self.run, why);
        } else {
            self.e().codex_launch_failed(&self.launch, self.run, why);
        }
        tracing::info!(sid = %self.sid, run = self.run, "a Codex thread let go of");
    }
}

/// The subagents an item tells of, by their threads: one started (`true`), or given more work.
/// Codex tells it in one of two ways, by which collaboration tools the model has.
fn subagents_of(method: &str, item: &Value) -> Vec<(String, bool)> {
    let s = |k: &str| item.get(k).and_then(Value::as_str);
    let one = |started| {
        let id = s("agentThreadId").unwrap_or_default().to_owned();
        vec![(id, started)]
    };
    let each = |started| {
        let ids = item.get("receiverThreadIds").and_then(Value::as_array);
        ids.into_iter()
            .flatten()
            .filter_map(|id| Some((id.as_str()?.to_owned(), started)))
            .collect()
    };
    match (method, s("type"), s("kind").or(s("tool"))) {
        ("item/started", Some("subAgentActivity"), Some("started")) => one(true),
        ("item/started", Some("subAgentActivity"), Some("interacted")) => one(false),
        // The threads are named once the call is done.
        ("item/completed", Some("collabAgentToolCall"), Some("spawnAgent")) => each(true),
        (
            "item/completed",
            Some("collabAgentToolCall"),
            Some("sendInput" | "sendMessage" | "followupTask"),
        ) => each(false),
        _ => Vec::new(),
    }
}

/// How many exchanges of the original a copy shows, as many as a catch-up does.
const COPY_SHOWS: usize = 20;

/// What was said in turn `t` of `thread/turns/list`: the user's message and the replies.
fn exchange_of(t: &Value) -> Option<crate::engine::CopiedTurn> {
    let items = t.get("items")?.as_array()?;
    let of = |kind: &'static str| {
        items
            .iter()
            .filter(move |i| i.get("type").and_then(Value::as_str) == Some(kind))
    };
    let prompt = of("userMessage")
        .map(user_text)
        .filter(|t| crate::transcript::is_prompt(t))
        .collect::<Vec<_>>()
        .join("\n\n");
    let texts: Vec<String> = of("agentMessage")
        .filter_map(|i| i.get("text").and_then(Value::as_str))
        .filter(|t| !t.trim().is_empty())
        .map(str::to_owned)
        .collect();
    // One with only images has its replies.
    let prompt = (!prompt.is_empty()).then_some(prompt);
    (prompt.is_some() || !texts.is_empty()).then_some((prompt, texts))
}

/// Codex's refusal `why` to open or copy a thread, as devices are told it.
fn open_error(method: &str, why: &str) -> Text {
    if why.contains("is archived") {
        Text::codex_archived()
    } else if method != "thread/resume" && why.contains("no rollout found") {
        Text::copy_nothing_yet()
    } else {
        Text::plain(format!("{method}: {why}"))
    }
}

/// What the daemon says of itself in `initialize`. `thread/settings/update`, turns'
/// collaboration modes and `thread/backgroundTerminals/*` are experimental.
/// Page `page` of the log of subagent `kid`, on a connection of its own. `None`: Codex doesn't
/// say.
pub async fn subagent_log(
    connector: &dyn Connector,
    cwd: &str,
    kid: &str,
    page: &crate::task_log::Page,
    runs: bool,
    redactor: &crate::redact::Redactor,
) -> Option<crate::task_log::Log> {
    let rpc = work::Rpc::open(connector, cwd).await.ok()?;
    work::log(&rpc, kid, Vec::new(), page, runs, redactor).await
}

fn initialize_params() -> Value {
    json!({
        "clientInfo": crate::launch::codex::client(),
        "capabilities": {"experimentalApi": true},
    })
}

/// The client the message that opened turn `t`, as Codex lists it, names, if it lists one.
fn user_client(t: &Value) -> Option<Option<String>> {
    t.get("items")?
        .as_array()?
        .iter()
        .find(|i| i.get("type").and_then(Value::as_str) == Some("userMessage"))
        .map(|i| i.get("clientId").and_then(Value::as_str).map(str::to_owned))
}

/// Where a subagent's request, handled as one of the turn that started it, keeps the
/// subagent's thread and its own turn.
const ASKED_BY: &str = "denreiAskedBy";

fn asked_by(p: &Value) -> Option<(String, String)> {
    let by = p.get(ASKED_BY)?;
    let s = |i: usize| by.get(i).and_then(Value::as_str).unwrap_or("").to_owned();
    Some((s(0), s(1)))
}

/// Codex's version in its `userAgent` (`<originator>/<version> (…)`).
fn version_of(agent: &str) -> Option<String> {
    let first = agent.split_whitespace().next()?;
    let v = first.split_once('/')?.1;
    v.chars().next()?.is_ascii_digit().then(|| v.to_owned())
}

/// Whether version `v` is at least `CODEX_MINIMUM`.
pub fn version_ok(v: &str) -> bool {
    let parse = |v: &str| -> Option<Vec<u64>> {
        v.split(['.', '-', '+'])
            .take(3)
            .map(|p| p.parse().ok())
            .collect()
    };
    match (parse(v), parse(CODEX_MINIMUM)) {
        (Some(have), Some(need)) => have >= need,
        _ => false,
    }
}

/// The approval policy, reviewer and sandbox a turn of the daemon's names
/// (`Thread::policy`).
struct Policy {
    approval: Value,
    reviewer: &'static str,
    /// `None`: `permissions`, or the thread's own, with `attach.allow_unsafe_modes` and no
    /// sandbox reported.
    sandbox: Option<Value>,
    /// The permission profile named in place of a sandbox: Codex takes one or the other.
    permissions: Option<String>,
}

impl Policy {
    fn put(&self, p: &mut Value) {
        p["approvalPolicy"] = self.approval.clone();
        p["approvalsReviewer"] = json!(self.reviewer);
        if let Some(id) = &self.permissions {
            p["permissions"] = json!(id);
        } else if let Some(sb) = &self.sandbox {
            p["sandboxPolicy"] = sb.clone();
        }
    }
}

/// Whether a thread of status `status` runs no turn. `systemError` is one whose last turn failed
/// (the model couldn't be reached, say): the next one starts as ever.
fn at_rest(status: Option<&str>) -> bool {
    matches!(status, Some("idle" | "notLoaded" | "systemError"))
}

/// What `sandbox`, as Codex names it, says of `k`.
fn flag(sandbox: &Value, k: &str) -> bool {
    sandbox.get(k).and_then(Value::as_bool).unwrap_or(false)
}

/// A read-only sandbox with the network `of` has.
fn read_only(of: &Value) -> Value {
    json!({"type": "readOnly", "networkAccess": flag(of, "networkAccess")})
}

/// A workspace sandbox that writes `roots` too, with the network and temporary directories `of`
/// has.
fn workspace(of: &Value, roots: Vec<String>) -> Value {
    json!({
        "type": "workspaceWrite",
        "writableRoots": roots,
        "networkAccess": flag(of, "networkAccess"),
        "excludeTmpdirEnvVar": flag(of, "excludeTmpdirEnvVar"),
        "excludeSlashTmp": flag(of, "excludeSlashTmp"),
    })
}

/// Whether sandbox `a` lets a turn do nothing that `b` doesn't, but for the places inside the
/// session's directory, which are checked apart (`Thread::writable_roots`).
fn no_wider(a: &Value, b: &Value) -> bool {
    let kind = |s: &Value| match s.get("type").and_then(Value::as_str) {
        Some("readOnly") => Some(0),
        Some("workspaceWrite") => Some(1),
        _ => None,
    };
    let (Some(ka), Some(kb)) = (kind(a), kind(b)) else {
        return false;
    };
    let left_out = |k: &str| ka == 0 || flag(a, k) || !flag(b, k);
    ka <= kb
        && (!flag(a, "networkAccess") || flag(b, "networkAccess"))
        && left_out("excludeTmpdirEnvVar")
        && left_out("excludeSlashTmp")
}

/// The user's own permission profile a thread runs with, by Codex's answer `r` that opened it.
fn own_in(r: &Value) -> Option<Own> {
    let id = r.pointer("/activePermissionProfile/id");
    Some(Own {
        id: crate::launch::codex::users_profile(id)?.to_owned(),
        sandbox: r.get("sandbox").cloned().unwrap_or(Value::Null),
    })
}

/// Absolute path `p` with `.` and `..` resolved by its text (`None`: not absolute, or
/// above `/`).
/// The turn a message of Codex's is about, if it names one.
fn turn_of(v: &Value) -> Option<&str> {
    let p = v.get("params")?;
    p.get("turnId")
        .or_else(|| p.pointer("/turn/id"))
        .and_then(Value::as_str)
}

fn normal(p: &str) -> Option<String> {
    if !p.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for c in p.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            c => parts.push(c),
        }
    }
    Some(format!("/{}", parts.join("/")))
}

/// Whether path `p` is directory `dir` or inside it, by their text (`None`: one can't be
/// read as an absolute path).
fn inside(p: &str, dir: &str) -> Option<bool> {
    let (p, dir) = (normal(p)?, normal(dir)?);
    if dir == "/" {
        // Everything is inside `/`: only a directory below it bounds anything.
        return Some(false);
    }
    Some(p == dir || p.starts_with(&format!("{dir}/")))
}

/// Whether path `p` is a folder of Codex's own for what a thread draws, which the ChatGPT app lets
/// each of its threads write to: `visualizations/<year>/<month>/<day>/<thread id>` in `codex`
/// (`$CODEX_HOME`), and no link out of there.
fn drawings(p: &str, codex: &std::path::Path) -> bool {
    let root = codex.join("visualizations");
    let Some(rest) = normal(p).and_then(|p| {
        let rest = std::path::Path::new(&p).strip_prefix(&root).ok()?;
        Some(rest.to_str()?.to_owned())
    }) else {
        return false;
    };
    let parts: Vec<&str> = rest.split('/').collect();
    let [day @ .., thread] = parts.as_slice() else {
        return false;
    };
    let named = day.len() == 3
        && day
            .iter()
            .all(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
        && crate::launch::is_uuid(thread);
    // One that isn't made yet leads nowhere.
    named
        && match std::fs::canonicalize(p) {
            Ok(real) => root.canonicalize().is_ok_and(|r| real == r.join(&rest)),
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        }
}

/// A JSON-RPC id as a key (a number or a string).
fn request_key(id: &Value) -> String {
    id.to_string()
}

fn rpc_error(e: &Value) -> String {
    let m = e
        .get("message")
        .and_then(Value::as_str)
        .map_or_else(|| e.to_string(), str::to_owned);
    crate::util::truncate_chars(&m, 300)
}

/// The text of a user message item.
fn user_text(item: &Value) -> String {
    item.get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| c.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The tool and input a tool item is shown as, in the names Codex's hooks use.
fn tool_of(item: &Value) -> Option<(String, Value)> {
    let s = |k: &str| item.get(k).and_then(Value::as_str).unwrap_or("");
    match item.get("type").and_then(Value::as_str)? {
        "commandExecution" => Some(("Bash".to_owned(), json!({"command": s("command")}))),
        "fileChange" => {
            let patch = patch_of(item).unwrap_or_else(|| changes_text(item));
            Some(("apply_patch".to_owned(), json!({"command": patch})))
        }
        "mcpToolCall" => Some((
            format!("mcp__{}__{}", s("server"), s("tool")),
            item.get("arguments").cloned().unwrap_or(json!({})),
        )),
        "imageView" => Some(("view_image".to_owned(), json!({"path": s("path")}))),
        "webSearch" => Some(("web_search".to_owned(), json!({"query": s("query")}))),
        _ => None,
    }
}

/// A file change item as the patch Codex's `apply_patch` takes, which is what its hooks show,
/// when it can be made exactly from the item's changes: each file's path, kind and diff,
/// every line of every hunk kept as it is. `None` when anything is in doubt (a path that
/// spans lines, a kind not known, a diff that isn't whole hunks), so it isn't shown as if
/// it were the whole change.
pub fn patch_of(item: &Value) -> Option<String> {
    let mut out = String::from("*** Begin Patch\n");
    for c in item.get("changes")?.as_array()? {
        let path = c
            .get("path")
            .and_then(Value::as_str)
            .filter(|p| one_line(p))?;
        let diff = c.get("diff").and_then(Value::as_str).unwrap_or("");
        match c.pointer("/kind/type").and_then(Value::as_str)? {
            "add" => {
                out.push_str(&format!("*** Add File: {path}\n"));
                for l in lines(diff) {
                    out.push('+');
                    out.push_str(l);
                    out.push('\n');
                }
            }
            "delete" => out.push_str(&format!("*** Delete File: {path}\n")),
            "update" => {
                out.push_str(&format!("*** Update File: {path}\n"));
                let to = c.pointer("/kind/move_path").filter(|v| !v.is_null());
                if let Some(to) = to {
                    let to = to.as_str().filter(|p| one_line(p))?;
                    out.push_str(&format!("*** Move to: {to}\n"));
                }
                let hunks = hunks(diff)?;
                if hunks.is_empty() && to.is_none() {
                    return None;
                }
                out.push_str(&hunks);
            }
            _ => return None,
        }
    }
    out.push_str("*** End Patch");
    Some(out)
}

/// A file change item shown in full where `patch_of` can't make the patch: each file's
/// path and its diff as Codex gave it.
fn changes_text(item: &Value) -> String {
    let mut out = String::from("*** Begin Patch\n");
    for c in item
        .get("changes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let path = c.get("path").and_then(Value::as_str).unwrap_or("");
        let diff = c.get("diff").and_then(Value::as_str).unwrap_or("");
        out.push_str(&format!("*** File: {path:?}\n{diff}"));
        if !diff.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str("*** End Patch");
    out
}

fn one_line(s: &str) -> bool {
    !s.is_empty() && !s.contains(['\n', '\r'])
}

/// The lines of `text`, a last line break ending the last one rather than starting another.
fn lines(text: &str) -> impl Iterator<Item = &str> {
    let body = text.strip_suffix('\n').unwrap_or(text);
    body.split('\n').filter(move |_| !body.is_empty())
}

/// The hunks of unified diff `diff`, each line as it is, without the file headers outside
/// them. A hunk's lines are counted by its header, so a line that is part of the change
/// (`--- a`, `+++ b` inside a hunk) is kept. `None` for anything else outside a hunk, a
/// line inside one that isn't a context, removed or added line, or a hunk cut short.
fn hunks(diff: &str) -> Option<String> {
    const HEADERS: [&str; 13] = [
        "diff ",
        "index ",
        "--- ",
        "+++ ",
        "new file mode ",
        "deleted file mode ",
        "old mode ",
        "new mode ",
        "similarity index ",
        "rename from ",
        "rename to ",
        "copy from ",
        "copy to ",
    ];
    let mut out = String::new();
    let (mut old, mut new) = (0usize, 0usize);
    let mut after_line = false;
    for l in lines(diff) {
        if old > 0 || new > 0 {
            match l.as_bytes().first() {
                Some(b' ') if old > 0 && new > 0 => {
                    old -= 1;
                    new -= 1;
                }
                Some(b'-') if old > 0 => old -= 1,
                Some(b'+') if new > 0 => new -= 1,
                Some(b'\\') if after_line => {}
                _ => return None,
            }
            after_line = !l.starts_with('\\');
        } else if let Some(rest) = l.strip_prefix("@@ ") {
            (old, new) = hunk_counts(rest)?;
            after_line = false;
        } else if l.starts_with('\\') && after_line {
            // "\ No newline at end of file", after a hunk's last line.
            after_line = false;
        } else if out.is_empty() && HEADERS.iter().any(|h| l.starts_with(h)) {
            // A file header, before the first hunk.
            continue;
        } else {
            return None;
        }
        out.push_str(l);
        out.push('\n');
    }
    (old == 0 && new == 0).then_some(out)
}

/// The old and new line counts of a hunk header's `-l[,n] +l[,n] @@…` (after its `@@ `).
fn hunk_counts(rest: &str) -> Option<(usize, usize)> {
    let mut parts = rest.split(' ');
    let count = |range: &str, sign: char| -> Option<usize> {
        let range = range.strip_prefix(sign)?;
        let (start, n) = range.split_once(',').unwrap_or((range, "1"));
        start.parse::<usize>().ok()?;
        n.parse().ok()
    };
    let old = count(parts.next()?, '-')?;
    let new = count(parts.next()?, '+')?;
    (parts.next()? == "@@").then_some((old, new))
}

/// What a tool item's `PostToolUse` says it gave, as Codex's hooks do.
fn tool_response(tool: &str, item: &Value) -> Value {
    let status = item.get("status").and_then(Value::as_str).unwrap_or("");
    match tool {
        "Bash" => {
            let out = item
                .get("aggregatedOutput")
                .and_then(Value::as_str)
                .unwrap_or("");
            // A command that failed, was declined, or exited non-zero (the sandbox refusing
            // it, for one) is reported as an error, so it isn't shown as having succeeded.
            let code = item.get("exitCode").and_then(Value::as_i64);
            if status == "completed" && code.is_none_or(|c| c == 0) {
                json!(out)
            } else {
                json!({"stdout": out, "stderr": "", "is_error": true})
            }
        }
        "apply_patch" => {
            let code = if status == "completed" { 0 } else { 1 };
            json!(format!("Exit code: {code}\n"))
        }
        _ => item
            .get("result")
            .cloned()
            .or_else(|| item.get("error").cloned())
            .unwrap_or(Value::Null),
    }
}

/// `item/tool/requestUserInput`'s questions as text.
fn questions_text(p: &Value) -> String {
    let mut text = String::new();
    for q in p
        .get("questions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let question = q.get("question").and_then(Value::as_str).unwrap_or("");
        text.push_str(&format!("**{question}**\n"));
        for o in q
            .get("options")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let label = o.get("label").and_then(Value::as_str).unwrap_or("");
            match o
                .get("description")
                .and_then(Value::as_str)
                .filter(|d| !d.is_empty())
            {
                Some(d) => text.push_str(&format!("- {label}: {d}\n")),
                None => text.push_str(&format!("- {label}\n")),
            }
        }
        text.push('\n');
    }
    text.trim_end().to_owned()
}

#[cfg(test)]
mod tests;
