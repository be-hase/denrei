//! The connection to one paired Mac: one task that finds the Mac, owns the channel to it, and
//! tries again while the app wants it (docs/spec/04-transport.md#connection-lifecycle-device).

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use denrei_proto::handshake::{Channel, MAX_RECORD_PLAINTEXT};
use denrei_proto::revision::Revisions;
use denrei_proto::{ClientMessage, Hello, MIN_REVISION, ProtoError, REVISION, Resume, Want};
use p256::ecdsa::VerifyingKey;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep, sleep_until, timeout_at};

use crate::fail::Fail;
use crate::host::{Details, PairedHost};
use crate::internet::{self, OnProgress, Progress, Signaling, jitter, rtc_offer};
use crate::notify::Telling;
use crate::pipe::{Path, Pipe};
use crate::session::{self, Kept, Made, NotResumed};
use crate::{Core, now_ms, paths, relay};

const KEEPALIVE: Duration = Duration::from_secs(20);
const SILENCE: Duration = Duration::from_secs(45);
const WELCOME: Duration = Duration::from_secs(10);
const ACK_DELAY: Duration = Duration::from_secs(1);
const ACK_RECORDS: u32 = 32;
const ACK_BYTES: usize = 1024 * 1024;
const HISTORY: i64 = 300;
const LOOK_LOCAL_AGAIN: Duration = Duration::from_secs(30);
/// How long the Mac has to answer `unpaired` on the channel.
pub(crate) const UNPAIR_WAIT: Duration = Duration::from_secs(5);
/// For a last record to be written before its transport closes.
pub(crate) const LAST_WORD: Duration = Duration::from_millis(300);
/// The same for all that waits to be written.
const LAST_WORDS: Duration = Duration::from_secs(3);

pub(crate) enum Cmd {
    /// Connect; one that waits to try again tries now.
    Want,
    Unwant {
        keep: bool,
    },
    Send {
        id: String,
        json: Vec<u8>,
    },
    Cancel {
        id: String,
    },
    Network {
        changed: bool,
    },
    /// This device unpaired itself: tells the Mac if a channel of that enrollment is up. True
    /// once the Mac acknowledged it. Not sent any more once nobody waits for `done`.
    Unpair {
        enrollment: i64,
        done: oneshot::Sender<bool>,
    },
}

/// How long after a channel was lost the link tries again.
const AGAIN: Duration = Duration::from_millis(500);
/// How long it waits after a try that failed, and then after another. Once one more failed it
/// stops, until the app asks again or the network changes.
const WAITS: [Duration; 2] = [Duration::from_secs(5), Duration::from_secs(10)];

/// The tries in a row that failed.
#[derive(Default)]
struct Tries {
    failed: usize,
}

impl Tries {
    /// How long to wait after one that ended with `why`; none to stop. `lost`: it had a channel,
    /// which starts the count anew.
    fn next(&mut self, lost: bool, why: &Fail) -> Option<Duration> {
        if lost {
            self.failed = 0;
            return Some(jitter(AGAIN));
        }
        let wait = *WAITS.get(self.failed)?;
        self.failed += 1;
        match why {
            // Only an update helps.
            Fail::Outdated { .. } => None,
            Fail::RelayLimited { retry_after } => {
                Some(jitter(wait).max(Duration::from_secs(*retry_after)))
            }
            _ => Some(jitter(wait)),
        }
    }
}

/// The last sequence numbers the app was given, per stream: `hello` resumes from them.
#[derive(Default)]
struct Cursors {
    host: i64,
    sessions: BTreeMap<String, i64>,
}

/// What the link reads of a message; the app gets it whole.
#[derive(Deserialize)]
struct Head {
    t: String,
    #[serde(default)]
    s: Option<String>,
    #[serde(default)]
    seq: Option<i64>,
    #[serde(default)]
    enrollment: Option<i64>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    ok: bool,
}

/// How being online ended.
enum End {
    /// The transport went; the channel is kept when it can be.
    Lost(Fail),
    /// The network changed: tried again at once.
    Moved,
    /// The app doesn't want the Mac any more.
    Stopped,
    /// The app let the link go.
    Gone,
}

/// The channel on a transport, with what waits to go out.
pub(crate) struct Live {
    pub pipe: Pipe,
    pub channel: Box<Channel>,
    /// Records the Mac is missing after a resumption: they go before anything new.
    again: VecDeque<Vec<u8>>,
    out: VecDeque<(String, Vec<u8>)>,
    unacked: u32,
    unacked_bytes: usize,
    ack_due: Option<Instant>,
    last_sent: Instant,
    /// Since when the transport takes nothing more.
    blocked: Option<Instant>,
}

/// Why the channel left its transport.
pub(crate) enum Gone {
    /// The transport: the channel can move to another.
    Transport(Fail),
    /// The channel itself.
    Channel(Fail),
}

impl Gone {
    fn why(self) -> Fail {
        match self {
            Self::Transport(why) | Self::Channel(why) => why,
        }
    }
}

impl Live {
    pub fn new(pipe: Pipe, channel: Box<Channel>) -> Self {
        Self {
            pipe,
            channel,
            again: VecDeque::new(),
            out: VecDeque::new(),
            unacked: 0,
            unacked_bytes: 0,
            ack_due: None,
            last_sent: Instant::now(),
            blocked: None,
        }
    }

    /// Writes what can go now: what is sent again, then messages that fit the window, then
    /// an acknowledgement or a keepalive that is due. Puts the ids of the
    /// messages sealed in `sent`, also when it fails.
    fn pump(&mut self, sent: &mut Vec<String>) -> Result<(), Gone> {
        loop {
            let now = Instant::now();
            let message = self
                .out
                .front()
                .is_some_and(|(_, m)| self.channel.fits(m.len()));
            let empty = self.ack_due.is_some_and(|d| d <= now) || self.last_sent + KEEPALIVE <= now;
            if self.again.is_empty() && !message && !empty {
                self.blocked = None;
                return Ok(());
            }
            let permit = match self.pipe.tx.try_reserve() {
                Ok(p) => p,
                Err(mpsc::error::TrySendError::Full(())) => {
                    if *self.blocked.get_or_insert(now) + SILENCE <= now {
                        let why = Fail::timeout("the Mac to take what was sent");
                        return Err(Gone::Transport(why));
                    }
                    return Ok(());
                }
                Err(mpsc::error::TrySendError::Closed(())) => {
                    return Err(Gone::Transport(Fail::Disconnected));
                }
            };
            self.blocked = None;
            if let Some(record) = self.again.pop_front() {
                permit.send(record);
                self.last_sent = now;
                continue;
            }
            let (id, json) = if message {
                self.out
                    .pop_front()
                    .map(|(i, j)| (Some(i), j))
                    .expect("one")
            } else {
                (None, Vec::new())
            };
            match self.channel.seal(&json) {
                Ok(record) => permit.send(record),
                Err(e) => {
                    // It didn't go: with those still to go again.
                    if let Some(id) = id {
                        self.out.push_front((id, json));
                    }
                    return Err(match e {
                        ProtoError::Stalled => Gone::Transport(e.into()),
                        e => Gone::Channel(e.into()),
                    });
                }
            }
            sent.extend(id);
            self.unacked = 0;
            self.unacked_bytes = 0;
            self.ack_due = None;
            self.last_sent = now;
        }
    }

    /// When something is due though nothing happens.
    fn due(&self) -> Instant {
        let silent = self.pipe.heard.last() + SILENCE;
        match self.blocked {
            Some(since) => silent.min(since + SILENCE),
            None => (self.last_sent + KEEPALIVE)
                .min(self.ack_due.unwrap_or(silent))
                .min(silent),
        }
    }

    /// Opens a frame: the message in it, if it has a new one.
    fn accept(&mut self, frame: Result<Vec<u8>, Fail>) -> Result<Option<String>, Gone> {
        let frame = frame.map_err(Gone::Transport)?;
        let plain = match self.channel.open(&frame) {
            Ok(Some(p)) if !p.is_empty() => p,
            Ok(_) => return Ok(None),
            Err(e) if e.closes_transport() => return Err(Gone::Transport(e.into())),
            Err(e) => return Err(Gone::Channel(e.into())),
        };
        self.unacked += 1;
        self.unacked_bytes += frame.len();
        if self.unacked >= ACK_RECORDS || self.unacked_bytes >= ACK_BYTES {
            self.ack_due = Some(Instant::now());
        } else if self.ack_due.is_none() {
            self.ack_due = Some(Instant::now() + ACK_DELAY);
        }
        String::from_utf8(plain)
            .map(Some)
            .map_err(|_| Gone::Channel(Fail::unexpected("a message that is not valid")))
    }

    /// The next message, by `deadline`, keeping the channel alive meanwhile.
    pub async fn message(&mut self, deadline: Instant, what: &str) -> Result<String, Fail> {
        loop {
            self.pump(&mut Vec::new()).map_err(Gone::why)?;
            let now = Instant::now();
            if deadline <= now {
                return Err(Fail::timeout(what));
            }
            if self.pipe.heard.last() + SILENCE <= now {
                return Err(Fail::timeout("the Mac (nothing heard)"));
            }
            let Ok(frame) = timeout_at(deadline.min(self.due()), self.pipe.recv()).await else {
                continue;
            };
            if let Some(m) = self.accept(frame).map_err(Gone::why)? {
                return Ok(m);
            }
        }
    }

    /// What was just sealed gets a moment to be written, before its transport closes: the app
    /// may be about to stop for long.
    async fn written(&mut self) {
        let end = Instant::now() + LAST_WORDS;
        self.pipe.finish(end).await;
        // Written isn't sent yet. A channel that said nothing lately has nothing to wait for.
        sleep_until((self.pipe.wrote.last() + LAST_WORD).min(end)).await;
    }

    /// Sends one message on a channel nothing waits on.
    pub fn say(&mut self, json: Vec<u8>) -> Result<(), Fail> {
        self.out.push_back((String::new(), json));
        self.pump(&mut Vec::new()).map_err(Gone::why)
    }
}

/// A channel just made, and what the Mac said first.
pub(crate) struct Greeted {
    live: Live,
    welcome: String,
    pub host: Details,
}

/// Says `hello` and takes the Mac's `welcome`. An `unpaired` in its place is acknowledged for
/// the enrollment held.
async fn greet(
    core: &Core,
    pipe: Pipe,
    channel: Box<Channel>,
    resume: Resume,
    held: Option<i64>,
) -> Result<Greeted, Fail> {
    let mut live = Live::new(pipe, channel);
    let hello = ClientMessage::Hello(Hello {
        app: core.app.clone(),
        clock: now_ms(),
        resume,
        want: Want { history: HISTORY },
        rev: Some(REVISION),
        min_rev: Some(MIN_REVISION),
    });
    live.say(serde_json::to_vec(&hello).map_err(|e| Fail::unexpected(e.to_string()))?)?;
    let welcome = live
        .message(Instant::now() + WELCOME, "the Mac's welcome")
        .await?;
    #[derive(Deserialize)]
    struct First {
        t: String,
        #[serde(default)]
        host: Option<Details>,
        #[serde(default)]
        enrollment: Option<i64>,
        #[serde(default)]
        code: String,
        #[serde(default)]
        message: String,
        #[serde(default)]
        detail: Option<Value>,
        #[serde(default)]
        rev: Option<u32>,
        #[serde(default)]
        min_rev: Option<u32>,
    }
    let first: First = serde_json::from_str(&welcome)
        .map_err(|_| Fail::unexpected("a message that is not valid"))?;
    let peer = Revisions {
        rev: first.rev,
        min_rev: first.min_rev,
    };
    match (first.t.as_str(), first.host) {
        ("welcome", Some(host)) => match Fail::outdated(peer) {
            Some(why) => Err(why),
            None => Ok(Greeted {
                live,
                welcome,
                host,
            }),
        },
        ("unpaired", _) => {
            let enrollment = first.enrollment;
            if enrollment.is_some() && (held.is_none() || held == enrollment) {
                let ack = json!({"t": "unpaired.ack", "enrollment": enrollment});
                if live.say(ack.to_string().into_bytes()).is_ok() {
                    sleep(LAST_WORD).await;
                }
            }
            Err(Fail::Unpaired { enrollment })
        }
        ("refused", _) if first.code == denrei_proto::CODE_OUTDATED => {
            let side = match first.detail.as_ref().and_then(|d| d["code"].as_str()) {
                Some("mac_too_old") => "mac",
                Some("app_too_old") => "app",
                _ => return Err(Fail::outdated(peer).unwrap_or(Fail::Outdated { side: "app" })),
            };
            Err(Fail::Outdated { side })
        }
        ("refused", _) => Err(Fail::MacRefused {
            message: first.message,
            detail: first.detail,
        }),
        _ => Err(Fail::unexpected("expected welcome from the Mac")),
    }
}

/// How a channel opened only to unpair went.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Told {
    Acknowledged,
    /// The Mac no longer holds the enrollment.
    Gone,
}

/// Tells a forgotten Mac on a channel of its own, over the local network
/// (docs/spec/05-protocol.md#unpairing).
pub(crate) async fn tell(core: &Core, host: &PairedHost) -> Result<Told, Fail> {
    let (Some(held), Some(key)) = (host.enrollment, host.verifying_key()) else {
        return Err(Fail::unexpected("no enrollment held for the Mac"));
    };
    let pipe = paths::alone()
        .first(
            core.services.subscribe(),
            &host.tags(),
            host.last_address.as_deref().and_then(|a| a.parse().ok()),
            |addrs| async move { Pipe::connect(&addrs).await },
        )
        .await?;
    let Made::New(pipe, channel) =
        session::establish(key, &core.keys, pipe, &Kept::default()).await?
    else {
        return Err(Fail::unexpected("resumed no channel"));
    };
    let greeted = greet(core, pipe, channel, Resume::default(), Some(held)).await;
    let mut greeted = match greeted {
        Err(Fail::Unpaired { .. }) => return Ok(Told::Gone),
        g => g?,
    };
    match greeted.host.enrollment {
        None => return Err(Fail::unexpected("the welcome names no enrollment")),
        Some(e) if e != held => return Ok(Told::Gone),
        _ => {}
    }
    greeted.live.say(br#"{"t":"unpaired"}"#.to_vec())?;
    let deadline = Instant::now() + UNPAIR_WAIT;
    loop {
        let m = greeted
            .live
            .message(deadline, "the Mac's unpaired.ack")
            .await?;
        if serde_json::from_str::<Head>(&m)
            .is_ok_and(|h| h.t == "unpaired.ack" && h.enrollment == Some(held))
        {
            return Ok(Told::Acknowledged);
        }
    }
}

/// Opens a channel to the Mac, or resumes the kept one, on whichever path is first. A failure
/// says whether it is the local path's.
async fn reach(
    core: &Arc<Core>,
    host: &PairedHost,
    key: VerifyingKey,
    hub: Option<&PairedHost>,
    kept: &Kept,
    progress: OnProgress,
) -> Result<Made, (Fail, bool)> {
    let tags = host.tags();
    let last = host.last_address.as_deref().and_then(|a| a.parse().ok());
    let can_browse = !tags.is_empty() || last.is_some();
    let signaled = hub.unwrap_or(host);
    let device = core.keys.signer.public();
    let forward = hub.map(|h| host.forward_through(h));
    let path = match (
        &core.internet,
        signaled.usable_grant(&device),
        signaled.enrollment,
        signaled.verifying_key(),
        denrei_proto::ids::unb64(&signaled.box_key),
    ) {
        (Some(i), Some(grant), Some(enrollment), Some(to), Ok(box_key))
            if forward != Some(None) =>
        {
            Some((i, grant, enrollment, to, box_key, forward.flatten()))
        }
        _ => None,
    };
    if !can_browse && path.is_none() {
        return Err((Fail::PairAgain, true));
    }
    let through_hub = path.is_some() && hub.is_some();
    let after = if core.network.read().unwrap().no_local {
        Duration::ZERO
    } else {
        paths::INTERNET_AFTER
    };
    let linked: Option<internet::Linked> = hub.map(|h| {
        // Looked up again before each offer: the user may turn the link off meanwhile.
        let (core, id, hub) = (core.clone(), host.id.clone(), h.id.clone());
        let linked: internet::Linked = Arc::new(move || {
            let hosts = core.hosts.read().unwrap();
            let host = hosts.iter().find(|h| h.id == id);
            host.and_then(|h| h.find_hub(&hosts))
                .is_some_and(|h| h.id == hub)
        });
        linked
    });
    let internet = path.map(|(i, grant, enrollment, to, box_key, forward)| {
        paths::later(move || {
            Box::pin(async move {
                let signaling = Signaling {
                    to: relay::To {
                        key: &to,
                        box_key: &box_key,
                    },
                    keys: &core.keys,
                    grant,
                    signer: &*core.keys.signer,
                    pairing: false,
                    via_hub: hub.is_some(),
                    enrollment: Some(enrollment),
                    linked,
                    offer: Box::new(move |p| rtc_offer(p, enrollment, forward.as_deref())),
                };
                let pipe = i.connect(&signaling, &progress).await?;
                session::establish(key, &core.keys, pipe, kept).await
            })
        })
    });
    let services = core.services.subscribe();
    let (made, _) = paths::race(
        after,
        through_hub,
        move |search| {
            Box::pin(async move {
                if !can_browse {
                    return Err(Fail::NotFound);
                }
                search
                    .first(services, &tags, last, |addrs| async move {
                        let pipe = Pipe::connect(&addrs).await?;
                        session::establish(key, &core.keys, pipe, kept).await
                    })
                    .await
            })
        },
        internet,
    )
    .await?;
    Ok(made)
}

pub(crate) struct Link {
    core: Arc<Core>,
    /// What tells its events from those of the Mac's other links.
    number: u64,
    id: String,
    rx: mpsc::UnboundedReceiver<Cmd>,
    kept: Kept,
    cursors: Cursors,
    /// The hub's id and name, while the try or the channel goes through one.
    hub: Option<(String, String)>,
    /// The enrollment the link connects under.
    held: Option<i64>,
    telling: Telling,
}

impl Link {
    pub fn new(core: Arc<Core>, number: u64, id: String, rx: mpsc::UnboundedReceiver<Cmd>) -> Self {
        Self {
            core,
            number,
            id,
            rx,
            kept: Kept::default(),
            cursors: Cursors::default(),
            hub: None,
            held: None,
            telling: Telling::default(),
        }
    }

    fn event(&self, kind: &str, json: &str) {
        self.core.platform.event(self.number, &self.id, kind, json);
    }

    fn log(&self, line: &str) {
        self.core
            .log(format!("host {}: {line}", &self.id[..6.min(self.id.len())]));
    }

    /// `kept`: commands whose result hasn't come may still get it.
    fn state(&self, state: &str, kept: bool, more: Value) {
        // By the name it has now; one forgotten meanwhile by the last.
        let hub = self.hub.as_ref().map(|(id, name)| {
            let now = self.core.host(id).map(|h| h.shown_name().to_owned());
            now.unwrap_or_else(|| name.clone())
        });
        let hub_id = self.hub.as_ref().map(|(id, _)| id);
        let mut v = json!({"state": state, "kept": kept, "hub": hub, "hub_id": hub_id});
        if let (Value::Object(v), Value::Object(more)) = (&mut v, more) {
            v.extend(more);
        }
        self.event("state", &v.to_string());
    }

    fn not_sent(&self, id: &str, why: &Fail) {
        if !id.is_empty() && !Telling::is_own(id) {
            self.event("not_sent", &json!({"id": id, "error": why}).to_string());
        }
    }

    /// A command while there is no channel up.
    fn offline(&self, cmd: Cmd) {
        match cmd {
            Cmd::Send { id, .. } => self.not_sent(&id, &Fail::NotConnected),
            Cmd::Unpair { done, .. } => {
                let _ = done.send(false);
            }
            _ => {}
        }
    }

    pub async fn run(mut self) {
        self.serve().await;
        // What was asked as it ended.
        self.rx.close();
        while let Ok(cmd) = self.rx.try_recv() {
            self.offline(cmd);
        }
    }

    /// Changes the Mac's details, unless it was paired again since: they are about the earlier
    /// pairing then. Whether they stand.
    fn update(&mut self, change: impl FnOnce(&mut PairedHost) -> bool) -> bool {
        let mut held = self.held;
        let mut same = true;
        let stands = self.core.update(&self.id, |h| {
            same = h.enrollment == held;
            let changed = same && change(h);
            held = h.enrollment;
            changed
        });
        if stands && same {
            self.held = held;
        }
        stands && same
    }

    async fn serve(&mut self) {
        loop {
            // Idle until the app wants the Mac.
            match self.rx.recv().await {
                None => return,
                Some(Cmd::Want) => {}
                // Said also when there was nothing to stop: the app waits for it.
                Some(Cmd::Unwant { keep }) => {
                    self.stopped(keep).await;
                    continue;
                }
                Some(cmd) => {
                    self.offline(cmd);
                    continue;
                }
            }
            if !self.wanted().await {
                return;
            }
        }
    }

    /// Connects, and again after each failure, until the app doesn't want the Mac. False once
    /// the app let the link go.
    async fn wanted(&mut self) -> bool {
        let mut tries = Tries::default();
        loop {
            let Some(host) = self.core.host(&self.id) else {
                return false;
            };
            self.held = host.enrollment;
            let (why, mut was_online) = match self.connect(&host).await {
                Tried::Online(greeted) => match self.online(greeted).await {
                    End::Lost(why) => (why, true),
                    End::Moved => {
                        tries = Tries::default();
                        continue;
                    }
                    End::Stopped => return true,
                    End::Gone => return false,
                },
                Tried::Failed(why) => (why, false),
                Tried::Restart => {
                    tries = Tries::default();
                    continue;
                }
                Tried::Stopped { keep } => return self.stopped(keep).await,
                Tried::Gone => return false,
            };
            self.log(&format!("{why:?}"));
            if let Fail::Unpaired { enrollment } = &why
                && (enrollment.is_none()
                    || host.enrollment.is_none()
                    || *enrollment == host.enrollment)
            {
                // The app checks it against the pairing it has by then.
                let v = json!({"enrollment": host.enrollment});
                self.event("removed", &v.to_string());
                self.state("offline", false, json!({}));
                return true;
            }
            if why == Fail::Unstored {
                was_online = false;
            }
            let kept = self.kept.lock().await.is_some();
            let wait = tries.next(was_online, &why);
            // A channel that is kept is about to go on: that isn't a failure yet.
            if was_online && kept {
                self.state("connecting", true, json!({}));
            } else {
                let gave_up = wait.is_none() || why == Fail::PairAgain;
                self.state("failed", kept, json!({"error": why, "gave_up": gave_up}));
            }
            if why == Fail::PairAgain {
                return true;
            }
            let end = wait.map(|wait| Instant::now() + wait);
            loop {
                tokio::select! {
                    () = until(end) => break,
                    cmd = self.rx.recv() => match cmd {
                        None => return false,
                        Some(Cmd::Want | Cmd::Network { .. }) => {
                            tries = Tries::default();
                            break;
                        }
                        Some(Cmd::Unwant { keep }) => {
                            return self.stopped(keep).await;
                        }
                        Some(cmd) => self.offline(cmd),
                    }
                }
            }
        }
    }

    async fn stopped(&mut self, keep: bool) -> bool {
        if !keep {
            *self.kept.lock().await = None;
        }
        let kept = self.kept.lock().await.is_some();
        self.hub = None;
        self.state("offline", kept, json!({}));
        true
    }

    /// One try, up to the Mac's `welcome` or the kept channel on a new transport.
    async fn connect(&mut self, host: &PairedHost) -> Tried {
        let Some(key) = host.verifying_key() else {
            return Tried::Failed(Fail::PairAgain);
        };
        let hub = self.core.internet.as_ref().and_then(|_| {
            let hosts = self.core.hosts.read().unwrap();
            host.find_hub(&hosts).cloned()
        });
        self.hub = hub
            .as_ref()
            .map(|h| (h.id.clone(), h.shown_name().to_owned()));
        let was_kept = self.kept.lock().await.is_some();
        self.state("connecting", was_kept, json!({}));
        let (tell, mut told) = mpsc::unbounded_channel::<Progress>();
        let progress: OnProgress = Arc::new(move |p| {
            let _ = tell.send(p);
        });
        let (core, kept) = (self.core.clone(), self.kept.clone());
        let resume = Resume {
            host: Some(self.cursors.host),
            sessions: self.cursors.sessions.clone(),
        };
        // A failure on the local network has nothing to do with the hub.
        let local = AtomicBool::new(false);
        let trying = async {
            let made = reach(&core, host, key, hub.as_ref(), &kept, progress)
                .await
                .map_err(|(why, here)| {
                    local.store(here, Ordering::Relaxed);
                    why
                })?;
            let (Made::New(pipe, _) | Made::Resumed(pipe, _)) = &made;
            local.store(pipe.path == Path::Local, Ordering::Relaxed);
            match made {
                Made::New(pipe, channel) => {
                    *kept.lock().await = None;
                    greet(&core, pipe, channel, resume, host.enrollment)
                        .await
                        .map(|g| (g.live, Some((g.welcome, g.host))))
                }
                Made::Resumed(pipe, next) => {
                    let mut channel = kept
                        .lock()
                        .await
                        .take()
                        .ok_or_else(|| Fail::unexpected("the resumed channel is gone"))?;
                    let again = channel.resend(next)?;
                    let mut live = Live::new(pipe, Box::new(channel));
                    live.again = again.into();
                    // The Mac learns that what it sends again has come.
                    live.ack_due = Some(Instant::now() + ACK_DELAY);
                    Ok((live, None))
                }
            }
        };
        tokio::pin!(trying);
        loop {
            tokio::select! {
                r = &mut trying => return match r {
                    Ok((live, welcome)) => Tried::Online(Box::new((live, welcome))),
                    Err(why) => {
                        if local.load(Ordering::Relaxed) {
                            self.hub = None;
                        }
                        Tried::Failed(why)
                    }
                },
                Some(p) = told.recv() => {
                    self.state("connecting", was_kept, json!({"progress": p}));
                }
                cmd = self.rx.recv() => match cmd {
                    None => return Tried::Gone,
                    Some(Cmd::Want | Cmd::Network { changed: false }) => {}
                    Some(Cmd::Network { changed: true }) => return Tried::Restart,
                    Some(Cmd::Unwant { keep }) => return Tried::Stopped { keep },
                    Some(cmd) => self.offline(cmd),
                }
            }
        }
    }

    /// Runs the channel until its transport goes or the app stops it.
    async fn online(&mut self, greeted: Box<(Live, Option<(String, Details)>)>) -> End {
        let (mut live, welcome) = *greeted;
        let device = self.core.keys.signer.public();
        let address = live.pipe.address.map(|a| a.to_string());
        if let Some((_, details)) = &welcome
            && !self.update(|h| h.learn(details, &device))
        {
            return End::Lost(Fail::Unstored);
        }
        if let Some(a) = address {
            self.reached(a);
        }
        if live.pipe.path == Path::Local {
            self.hub = None;
        }
        self.log(&format!(
            "{} ({:?})",
            if welcome.is_some() {
                "connected"
            } else {
                "resumed"
            },
            live.pipe.path
        ));
        self.announce(&live.pipe.path);
        match welcome {
            Some((json, _)) => {
                self.welcomed(&json);
                self.telling.anew();
                self.event("welcome", &json);
            }
            None => self.event("resumed", "{}"),
        }
        let (end, over) = self.pump(&mut live).await;
        for (id, _) in std::mem::take(&mut live.out) {
            if Telling::is_own(&id) {
                self.telling.unsent();
            }
            self.not_sent(&id, &Fail::NotConnected);
        }
        let unsure = self.telling.unsure();
        self.telling.lost();
        self.say_unsure(unsure);
        if matches!(end, End::Stopped) {
            live.written().await;
        }
        if !over {
            *self.kept.lock().await = Some(*live.channel);
        }
        match end {
            End::Stopped => {
                let kept = !over;
                self.hub = None;
                self.state("offline", kept, json!({}));
                End::Stopped
            }
            e => e,
        }
    }

    /// Tells the Mac what the user wants to be notified of, if it doesn't know.
    fn tell(&mut self, live: &mut Live) {
        let Some(notices) = &self.core.notices else {
            return;
        };
        let (plan, key) = {
            let hosts = self.core.hosts.read().unwrap();
            // Paired again, another link tells it.
            let Some(host) = hosts
                .iter()
                .find(|h| h.id == self.id && h.enrollment == self.held)
            else {
                return;
            };
            (notices.plan(&self.id, &hosts), host.key.clone())
        };
        let Some((id, plan)) = self.telling.next(plan) else {
            return;
        };
        match notices.command(&id, &key, &plan, &self.core.keys) {
            Ok(json) => live.out.push_back((id, json)),
            Err(e) => {
                self.log(&format!("not told of notifications: {e}"));
                let unsure = self.telling.unsure();
                self.telling.failed();
                self.say_unsure(unsure);
            }
        }
    }

    /// The Mac's answer to what it was told.
    fn told(&mut self, id: &str, ok: bool) {
        let unsure = self.telling.unsure();
        if let Some(plan) = self.telling.answered(id, ok) {
            self.update(|h| {
                let new = h.notify_told != plan.on;
                h.notify_told = plan.on;
                new
            });
        } else if !ok {
            self.log("the Mac didn't take what it was told of notifications");
        }
        self.say_unsure(unsure);
    }

    fn say_unsure(&self, before: bool) {
        let unsure = self.telling.unsure();
        if unsure != before {
            self.event("notify", &json!({"unsure": unsure}).to_string());
        }
    }

    fn announce(&self, path: &Path) {
        self.state(
            "online",
            true,
            serde_json::to_value(path).unwrap_or_default(),
        );
    }

    fn reached(&mut self, address: String) {
        // Only a cache: whether it could be stored doesn't matter.
        self.update(|h| {
            let new = h.last_address.as_ref() != Some(&address);
            h.last_address = Some(address);
            new
        });
    }

    /// Sessions whose cursor is older than what the Mac keeps begin anew.
    fn welcomed(&mut self, json: &str) {
        #[derive(Deserialize)]
        struct Gaps {
            #[serde(default)]
            gaps: BTreeMap<String, Value>,
        }
        if let Ok(w) = serde_json::from_str::<Gaps>(json) {
            for id in w.gaps.keys() {
                if id.is_empty() {
                    self.cursors.host = 0;
                } else {
                    self.cursors.sessions.remove(id);
                }
            }
        }
    }

    /// Looks for the Mac on the local network now and then: a connection to it there.
    fn look(&self, after: Duration) -> paths::Boxed<'static, Pipe> {
        let (core, id) = (self.core.clone(), self.id.clone());
        Box::pin(async move {
            sleep(after).await;
            loop {
                // As it is now: its discovery key may have changed meanwhile.
                let Some(host) = core.host(&id) else {
                    return std::future::pending().await;
                };
                let tags = host.tags();
                let found = if tags.is_empty() {
                    Err(Fail::NotFound)
                } else {
                    paths::alone()
                        .first(core.services.subscribe(), &tags, None, |a| async move {
                            Pipe::connect(&a).await
                        })
                        .await
                };
                if found.is_ok() {
                    return found;
                }
                sleep(LOOK_LOCAL_AGAIN).await;
            }
        })
    }

    /// The loop of an open channel. True with the end: the channel is over, not only its
    /// transport.
    async fn pump(&mut self, live: &mut Live) -> (End, bool) {
        let mut looking = (live.pipe.path != Path::Local).then(|| self.look(Duration::ZERO));
        let mut unpairing: Option<(i64, oneshot::Sender<bool>)> = None;
        let mut changed = self.core.changed.subscribe();
        loop {
            changed.borrow_and_update();
            self.tell(live);
            if unpairing.as_ref().is_some_and(|(_, done)| done.is_closed()) {
                // Given up while it waited for room: it doesn't go out after all.
                live.out.retain(|(id, _)| !id.is_empty());
                unpairing = None;
            }
            let mut sent = Vec::new();
            let pumped = live.pump(&mut sent);
            // Also those that went before it failed.
            for id in sent.iter().filter(|i| !i.is_empty() && !Telling::is_own(i)) {
                self.event("sent", &json!({"id": id}).to_string());
            }
            match pumped {
                Ok(()) => {}
                Err(Gone::Transport(why)) => return (End::Lost(why), false),
                Err(Gone::Channel(why)) => return (End::Lost(why), true),
            }
            if live.pipe.heard.last() + SILENCE <= Instant::now() {
                return (End::Lost(Fail::timeout("the Mac (nothing heard)")), false);
            }
            let room = live.pipe.tx.clone();
            let (blocked, due) = (live.blocked.is_some(), live.due());
            tokio::select! {
                cmd = self.rx.recv() => match cmd {
                    None => return (End::Gone, true),
                    Some(Cmd::Want | Cmd::Network { changed: false }) => {}
                    Some(Cmd::Unwant { keep }) => return (End::Stopped, !keep),
                    Some(Cmd::Network { changed: true }) => {
                        self.log("the network changed; connecting again");
                        return (End::Moved, false);
                    }
                    Some(Cmd::Send { id, json }) => {
                        if json.len() > MAX_RECORD_PLAINTEXT {
                            self.not_sent(&id, &Fail::Channel { why: "too large".into() });
                        } else {
                            live.out.push_back((id, json));
                        }
                    }
                    Some(Cmd::Cancel { id }) => {
                        let before = live.out.len();
                        live.out.retain(|(i, _)| *i != id);
                        if live.out.len() < before {
                            self.not_sent(&id, &Fail::Cancelled);
                        }
                    }
                    Some(Cmd::Unpair { enrollment, done }) => {
                        if self.held == Some(enrollment) {
                            live.out.push_back((String::new(), br#"{"t":"unpaired"}"#.to_vec()));
                            unpairing = Some((enrollment, done));
                        } else {
                            let _ = done.send(false);
                        }
                    }
                },
                frame = live.pipe.rx.recv() => {
                    match live.accept(frame.unwrap_or(Err(Fail::Disconnected))) {
                        Ok(None) => {}
                        Ok(Some(message)) => {
                            let Ok(head) = serde_json::from_str::<Head>(&message) else {
                                let why = Fail::unexpected("a message that is not valid");
                                return (End::Lost(why), true);
                            };
                            if head.t == "unpaired.ack"
                                && let Some((held, done)) = unpairing.take()
                            {
                                let _ = done.send(Some(held) == head.enrollment);
                                return (End::Gone, true);
                            }
                            if !self.take(&head, &message) {
                                return (End::Lost(Fail::Unstored), true);
                            }
                        }
                        Err(Gone::Transport(why)) => return (End::Lost(why), false),
                        Err(Gone::Channel(why)) => return (End::Lost(why), true),
                    }
                }
                _ = room.reserve(), if blocked => {}
                found = async { looking.as_mut().expect("checked").await }, if looking.is_some() => {
                    looking = Some(self.look(LOOK_LOCAL_AGAIN));
                    let Ok(mut pipe) = found else { continue };
                    let deadline = Instant::now() + session::HANDSHAKE;
                    let device = self.core.keys.id();
                    match session::resume(&live.channel, device, &mut pipe, deadline).await {
                        Ok(next) => {
                            let again = match live.channel.resend(next) {
                                Ok(again) => again,
                                Err(e) => return (End::Lost(e.into()), true),
                            };
                            live.again = again.into();
                            live.pipe = pipe;
                            live.blocked = None;
                            live.ack_due = Some(Instant::now() + ACK_DELAY);
                            looking = None;
                            self.hub = None;
                            self.log("moved to the local network");
                            if let Some(a) = live.pipe.address {
                                self.reached(a.to_string());
                            }
                            self.announce(&Path::Local);
                        }
                        Err(NotResumed::Refused) => {
                            let why = Fail::unexpected("the Mac didn't take the channel up again");
                            return (End::Lost(why), true);
                        }
                        Err(NotResumed::Over(why)) => return (End::Lost(why), true),
                        Err(NotResumed::Failed { why, switched: true }) => {
                            return (End::Lost(why), false);
                        }
                        // The transport it is on goes on carrying it.
                        Err(NotResumed::Failed { .. }) => {}
                    }
                }
                Ok(()) = changed.changed() => {}
                () = sleep_until(due) => {}
            }
        }
    }

    /// Hands a message to the app. False if what it says of the Mac couldn't be stored.
    fn take(&mut self, head: &Head, message: &str) -> bool {
        match head.t.as_str() {
            "event" => {
                if let (Some(s), Some(seq)) = (&head.s, head.seq) {
                    let cursor = if s.is_empty() {
                        &mut self.cursors.host
                    } else {
                        self.cursors.sessions.entry(s.clone()).or_default()
                    };
                    *cursor = (*cursor).max(seq);
                }
            }
            "host" => {
                if let Ok(d) = serde_json::from_str::<Details>(message)
                    && !self.update(|h| h.learn_discovery(&d))
                {
                    return false;
                }
            }
            "caught_up" => self.telling.caught_up = true,
            "result" => {
                if let Some(id) = head.id.as_deref().filter(|id| Telling::is_own(id)) {
                    self.told(id, head.ok);
                    return true;
                }
            }
            _ => {}
        }
        self.event("msg", message);
        true
    }
}

/// How one try went.
enum Tried {
    Online(Box<(Live, Option<(String, Details)>)>),
    Failed(Fail),
    /// The network changed: from the start.
    Restart,
    Stopped {
        keep: bool,
    },
    Gone,
}

async fn until(end: Option<Instant>) {
    match end {
        Some(end) => sleep_until(end).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waits(tries: &mut Tries, lost: bool, why: &Fail) -> Option<u64> {
        let wait = tries.next(lost, why)?.as_secs_f64();
        [0.5, 5.0, 10.0, 60.0]
            .into_iter()
            .position(|s| (s * 0.75..=s * 1.25).contains(&wait))
            .map(|n| [0, 5, 10, 60][n])
    }

    #[test]
    fn three_tries_in_a_row_may_fail() {
        let mut tries = Tries::default();
        let why = Fail::NotFound;
        assert_eq!(waits(&mut tries, false, &why), Some(5));
        assert_eq!(waits(&mut tries, false, &why), Some(10));
        assert_eq!(waits(&mut tries, false, &why), None);
        assert_eq!(waits(&mut tries, false, &why), None, "not asked again");
        // One had a channel: at once again, and three more.
        assert_eq!(waits(&mut tries, true, &why), Some(0));
        assert_eq!(waits(&mut tries, false, &why), Some(5));
        assert_eq!(waits(&mut tries, false, &why), Some(10));
        assert_eq!(waits(&mut tries, false, &why), None);
    }

    #[test]
    fn what_failed_says_how_long_to_wait() {
        let mut tries = Tries::default();
        let limited = Fail::RelayLimited { retry_after: 60 };
        assert_eq!(tries.next(false, &limited), Some(Duration::from_secs(60)));
        assert_eq!(
            tries.next(false, &Fail::Outdated { side: "mac" }),
            None,
            "only an update helps"
        );
    }
}
