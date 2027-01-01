//! The device's side of the internet path (docs/spec/04-transport.md#signaling): a
//! `denrei-rtc` attempt, its offer sealed to the Mac and sent through the relay, the answer in
//! the relay's reply, and the data channel as a transport once it opens.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use denrei_proto::ids::{Signer, b64, id_of};
use denrei_proto::rng::OsRng;
use denrei_proto::rtc::{Candidate, CandidateType, Ice};
use denrei_proto::signed::Signed;
use denrei_rtc::{AttemptId, Config, EventKind, Reason, Role, Rtc};
use p256::ecdsa::VerifyingKey;
use rand_core::Rng;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep, sleep_until};

use crate::fail::Fail;
use crate::pipe::{Heard, Path, Pipe};
use crate::relay::{Relay, RelayError};
use crate::{Keys, now_secs, random16, relay};

/// An attempt's lifetime: the offer's `expires`, and by when the data channel opens.
const LIFETIME: Duration = Duration::from_secs(60);
const AFTER_ANSWER: Duration = Duration::from_secs(10);
/// An answer with less time than this left isn't applied.
const MINIMUM_LEFT: Duration = Duration::from_secs(3);
/// The last offer goes while an answer to it could still be applied.
const LAST_OFFER: Duration = Duration::from_secs(4);
const NO_ANSWER: Duration = Duration::from_secs(15);
const AGAIN: Duration = Duration::from_millis(500);
const RETRY: Duration = Duration::from_secs(1);
const MAX_RETRY: Duration = Duration::from_secs(8);
/// Frames handed to `denrei-rtc` that SCTP hasn't taken yet: its queue holds 256.
const MAX_QUEUED: u64 = 64;

/// How far an attempt has got, for the app to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Progress {
    Offered,
    NoAnswerYet,
    Answered,
}

pub(crate) type OnProgress = Arc<dyn Fn(Progress) + Send + Sync>;
/// Whether the hub's link still stands.
pub(crate) type Linked = Arc<dyn Fn() -> bool + Send + Sync>;

type Routes = Arc<Mutex<HashMap<AttemptId, mpsc::UnboundedSender<EventKind>>>>;

struct Running {
    rtc: Arc<Rtc>,
    routes: Routes,
}

/// The internet path of this device: its `denrei-rtc` instance, started at the first attempt.
pub(crate) struct Internet {
    pub relay: Relay,
    config: Mutex<Config>,
    running: Mutex<Option<Running>>,
    /// Per Mac: no offer before this, as the gateway asked.
    quiet: Mutex<HashMap<[u8; 16], Instant>>,
}

/// One `denrei-rtc` attempt. Dropping it closes it.
struct Attempt {
    rtc: Arc<Rtc>,
    routes: Routes,
    id: AttemptId,
    rx: mpsc::UnboundedReceiver<EventKind>,
}

impl Drop for Attempt {
    fn drop(&mut self) {
        let _ = self.rtc.close(self.id);
        self.routes.lock().unwrap().remove(&self.id);
    }
}

fn ended(reason: Reason, detail: String) -> Fail {
    match reason {
        Reason::NotConnected | Reason::NoCandidates => Fail::NoDirectPath { detail },
        Reason::PeerClosed => Fail::Disconnected,
        Reason::Local => Fail::Closed,
        r => Fail::network(format!("{}: {detail}", r.as_str())),
    }
}

impl Attempt {
    async fn next(&mut self) -> Result<EventKind, Fail> {
        match self.rx.recv().await {
            Some(EventKind::Closed { reason, detail }) => Err(ended(reason, detail)),
            Some(e) => Ok(e),
            None => Err(Fail::Closed),
        }
    }

    /// The open attempt as a transport.
    fn into_pipe(mut self, pair: String) -> Pipe {
        let (rtc, id) = (self.rtc.clone(), self.id);
        let mut events = std::mem::replace(&mut self.rx, mpsc::unbounded_channel().1);
        let (in_tx, rx) = mpsc::channel(256);
        let (tx, mut out) = mpsc::channel::<Vec<u8>>(16);
        let (written_tx, mut written) = watch::channel(0u64);
        let heard = Heard::new();
        let (hearing, taking) = (heard.clone(), rtc.clone());
        let reader = tokio::spawn(async move {
            while let Some(e) = events.recv().await {
                let item = match e {
                    EventKind::Frame(f) => {
                        hearing.now();
                        Ok(f)
                    }
                    EventKind::Written(n) => {
                        written_tx.send_replace(n);
                        continue;
                    }
                    EventKind::Closed { reason, detail } => Err(ended(reason, detail)),
                    _ => continue,
                };
                let end = item.is_err();
                if in_tx.send(item).await.is_err() || end {
                    return;
                }
                let _ = taking.consumed(id, 1);
            }
        });
        let wrote = Heard::new();
        let writing = wrote.clone();
        let writer = tokio::spawn(async move {
            let mut sent = 0;
            while let Some(frame) = out.recv().await {
                if written.wait_for(|w| sent - w < MAX_QUEUED).await.is_err() {
                    return;
                }
                loop {
                    match rtc.send(id, frame.clone()) {
                        Ok(()) => break,
                        Err(denrei_rtc::Error::Busy) => sleep(Duration::from_millis(5)).await,
                        Err(_) => return,
                    }
                }
                sent += 1;
                writing.now();
            }
            if *written.borrow() < sent {
                let _ = written.wait_for(|w| *w >= sent).await;
                writing.now();
            }
        });
        Pipe {
            rx,
            tx,
            path: Path::Internet { pair },
            address: None,
            heard,
            wrote,
            reader: reader.abort_handle(),
            writer: writer.abort_handle(),
            held: Some(Box::new(self)),
        }
    }
}

/// An attempt from its start to its end, with its `ice` and deadline.
pub(crate) struct Pending {
    attempt: Attempt,
    pub id: [u8; 16],
    pub ice: Ice,
    /// The deadline on the wall clock, for the messages.
    pub expires: u64,
    pub open_by: Instant,
    pub offered: bool,
    /// An offer may have reached the Mac.
    pub reached: bool,
    /// The gateway took an offer: what is missing is the Mac's answer.
    pub taken: bool,
    /// Its answer was applied.
    pub answered: bool,
}

/// How an attempt's offer is made and its reply read.
pub(crate) struct Signaling<'a> {
    /// Who the offer goes to: the Mac, or its hub.
    pub to: relay::To<'a>,
    pub keys: &'a Keys,
    pub grant: &'a Signed,
    /// Who signs the relay requests.
    pub signer: &'a dyn Signer,
    pub pairing: bool,
    pub via_hub: bool,
    pub enrollment: Option<i64>,
    pub linked: Option<Linked>,
    /// The offer, without `t`-independent fields: built again for each try.
    pub offer: Box<dyn Fn(&Pending) -> Value + Send + Sync + 'a>,
}

/// What an attempt came to.
pub(crate) enum Drive {
    Open(Box<Pipe>),
    /// The answer came too late to apply.
    TooLate,
}

enum Reply {
    Answer(Ice),
    Reject(String),
    Unpaired(i64),
}

impl Internet {
    pub fn new(relay: Relay, config: Config) -> Self {
        Self {
            relay,
            config: Mutex::new(config),
            running: Mutex::default(),
            quiet: Mutex::default(),
        }
    }

    /// The interfaces to use, the one in use first.
    pub fn set_interfaces(&self, names: Vec<String>) {
        if names.is_empty() {
            return;
        }
        self.config.lock().unwrap().interfaces = Some(names.clone());
        if let Some(r) = &*self.running.lock().unwrap() {
            let _ = r.rtc.set_interfaces(names);
        }
    }

    fn begin(&self) -> Result<Attempt, Fail> {
        let mut running = self.running.lock().unwrap();
        // An instance that stopped (after a panic) is replaced once.
        for _ in 0..2 {
            if running.is_none() {
                let routes = Routes::default();
                let sink = routes.clone();
                let config = self.config.lock().unwrap().clone();
                let rtc = Rtc::with_sink(config, move |e| {
                    if let Some(tx) = sink.lock().unwrap().get(&e.attempt) {
                        let _ = tx.send(e.kind);
                    }
                })
                .map_err(Fail::network)?;
                *running = Some(Running {
                    rtc: Arc::new(rtc),
                    routes,
                });
            }
            let r = running.as_ref().expect("just made");
            let (tx, rx) = mpsc::unbounded_channel();
            let begun = r.rtc.begin_with(Role::Device, LIFETIME, |id| {
                r.routes.lock().unwrap().insert(id, tx);
            });
            match begun {
                Ok(id) => {
                    return Ok(Attempt {
                        rtc: r.rtc.clone(),
                        routes: r.routes.clone(),
                        id,
                        rx,
                    });
                }
                Err(denrei_rtc::Error::Poisoned | denrei_rtc::Error::Closed) => *running = None,
                Err(e) => return Err(Fail::network(e)),
            }
        }
        Err(Fail::network("denrei-rtc doesn't start"))
    }

    /// Begins an attempt and gathers its candidates.
    pub async fn start(&self) -> Result<Pending, Fail> {
        let expires = now_secs() + LIFETIME.as_secs();
        let open_by = Instant::now() + LIFETIME;
        let mut attempt = self.begin()?;
        let ice = loop {
            if let EventKind::Gathered(json) = attempt.next().await? {
                break Ice::parse(json.as_bytes())?;
            }
        };
        Ok(Pending {
            attempt,
            id: random16(),
            ice,
            expires,
            open_by,
            offered: false,
            reached: false,
            taken: false,
            answered: false,
        })
    }

    /// No request to the Mac before this, as the gateway asked.
    pub fn quiet_until(&self, host: &VerifyingKey) -> Option<Instant> {
        let mut quiet = self.quiet.lock().unwrap();
        quiet.retain(|_, until| *until > Instant::now());
        quiet.get(&id_of(host)).copied()
    }

    /// The gateway asked for no request to the Mac for `after` seconds.
    pub fn pause(&self, host: &VerifyingKey, after: u64) {
        let until = Instant::now() + Duration::from_secs(after);
        let mut quiet = self.quiet.lock().unwrap();
        let held = quiet.entry(id_of(host)).or_insert(until);
        *held = (*held).max(until);
    }

    /// Fails when the gateway's pause leaves no room for an offer in a new attempt.
    pub fn check_quiet(&self, host: &VerifyingKey, pairing: bool) -> Result<(), Fail> {
        let room = if pairing {
            LIFETIME - LAST_OFFER
        } else {
            NO_ANSWER
        };
        match self.quiet_until(host) {
            Some(until) if until >= Instant::now() + room => Err(limited(until)),
            _ => Ok(()),
        }
    }

    /// Sends the attempt's offer until its answer comes back, applies it, and waits for the
    /// data channel.
    pub async fn drive(
        &self,
        slot: &mut Option<Pending>,
        s: &Signaling<'_>,
        progress: &OnProgress,
    ) -> Result<Drive, Fail> {
        let began = Instant::now();
        let mut told = false;
        let mut retry = RETRY;
        let mut last = None;
        let p = slot.as_mut().expect("an attempt");
        let answer = loop {
            let now = Instant::now();
            if now + LAST_OFFER >= p.open_by {
                return Err(if p.taken {
                    Fail::NoAnswer
                } else {
                    last.unwrap_or(Fail::NoAnswer)
                });
            }
            if let Some(until) = self.quiet_until(s.to.key) {
                if until + LAST_OFFER >= p.open_by {
                    return Err(if p.taken {
                        Fail::NoAnswer
                    } else {
                        limited(until)
                    });
                }
                sleep_until(until).await;
                continue;
            }
            if s.linked.as_ref().is_some_and(|l| !l()) {
                return Err(Fail::HubUnlinked);
            }
            let message = loop {
                if let Some(m) = relay::seal(&s.to, s.keys, &(s.offer)(p))? {
                    break m;
                }
                if !drop_one(&mut p.ice) {
                    return Err(Fail::unexpected("the offer doesn't fit a relay request"));
                }
            };
            if !p.offered {
                p.offered = true;
                progress(Progress::Offered);
            }
            // Given up from here on, it may have reached the Mac.
            let before = std::mem::replace(&mut p.reached, true);
            let sent = self.relay.send(message, s.grant, s.signer);
            tokio::pin!(sent);
            let slow = sleep_until(began + NO_ANSWER);
            tokio::pin!(slow);
            let result = loop {
                tokio::select! {
                    r = &mut sent => break r,
                    () = &mut slow, if !told => {
                        told = true;
                        progress(Progress::NoAnswerYet);
                    }
                }
            };
            p.taken |= matches!(
                result,
                Ok(_) | Err(RelayError::NoReply | RelayError::Replayed)
            );
            let wait = match result {
                Ok(reply) => {
                    retry = RETRY;
                    match reply.and_then(|r| read(&r, p, s)) {
                        Some(Reply::Answer(ice)) => break ice,
                        Some(Reply::Reject(code)) => return Err(rejected(&code, s.via_hub)),
                        Some(Reply::Unpaired(e)) if Some(e) == s.enrollment => {
                            return Err(removed(Some(e), s.via_hub));
                        }
                        _ => AGAIN,
                    }
                }
                Err(e) => match e {
                    RelayError::Offline | RelayError::Refused(_) => {
                        p.reached = before;
                        return Err(e.into());
                    }
                    RelayError::Limited(after) => {
                        p.reached = before;
                        self.pause(s.to.key, after);
                        last = Some(Fail::RelayLimited { retry_after: after });
                        Duration::ZERO
                    }
                    RelayError::Replayed => Duration::ZERO,
                    RelayError::NoReply => AGAIN,
                    RelayError::Failed(_) => {
                        last = Some(e.into());
                        let wait = jitter(retry);
                        retry = (retry * 2).min(MAX_RETRY);
                        wait
                    }
                },
            };
            sleep(wait).await;
        };
        if s.linked.as_ref().is_some_and(|l| !l()) {
            return Err(Fail::HubUnlinked);
        }
        let left = p.open_by.saturating_duration_since(Instant::now());
        if left < MINIMUM_LEFT {
            *slot = None;
            return Ok(Drive::TooLate);
        }
        p.answered = true;
        p.attempt
            .rtc
            .apply_remote(p.attempt.id, &answer, left.min(AFTER_ANSWER))
            .map_err(Fail::network)?;
        progress(Progress::Answered);
        let pair = loop {
            if let EventKind::Open(pair) = p.attempt.next().await? {
                break pair;
            }
        };
        let p = slot.take().expect("an attempt");
        Ok(Drive::Open(Box::new(p.attempt.into_pipe(pair))))
    }

    /// The internet path to a paired Mac, up to the open data channel.
    pub async fn connect(&self, s: &Signaling<'_>, progress: &OnProgress) -> Result<Pipe, Fail> {
        loop {
            self.check_quiet(s.to.key, false)?;
            let mut pending = Some(self.start().await?);
            if let Drive::Open(pipe) = self.drive(&mut pending, s, progress).await? {
                return Ok(*pipe);
            }
        }
    }
}

/// The offer of a paired device.
pub(crate) fn rtc_offer(p: &Pending, enrollment: i64, forward: Option<&str>) -> Value {
    let mut offer = serde_json::json!({
        "t": "rtc.offer", "id": b64(&random16()), "expires": p.expires,
        "attempt": b64(&p.id), "ice": p.ice.to_value(), "enrollment": enrollment,
    });
    if let Some(f) = forward {
        offer["forward"] = f.into();
    }
    offer
}

pub(crate) fn jitter(d: Duration) -> Duration {
    d.mul_f64(0.75 + f64::from(OsRng.next_u32()) / f64::from(u32::MAX) / 2.0)
}

fn limited(until: Instant) -> Fail {
    let left = until.saturating_duration_since(Instant::now());
    Fail::RelayLimited {
        retry_after: left.as_secs() + 1,
    }
}

/// A reply about this attempt that fits its mode; anything else is dropped.
fn read(reply: &str, p: &Pending, s: &Signaling<'_>) -> Option<Reply> {
    let v = relay::open(s.to.key, s.keys, reply)?;
    let about = || v["attempt"].as_str() == Some(&b64(&p.id));
    match v["t"].as_str()? {
        "rtc.answer" if about() => Ice::from_value(&v["ice"]).ok().map(Reply::Answer),
        "rtc.reject" if about() => {
            let code = v["code"].as_str()?;
            fits(code, s.pairing, s.via_hub).then(|| Reply::Reject(code.to_owned()))
        }
        "unpaired" if !s.pairing => v["enrollment"].as_i64().map(Reply::Unpaired),
        _ => None,
    }
}

/// Whether a `rtc.reject` may say `code` in this mode.
fn fits(code: &str, pairing: bool, via_hub: bool) -> bool {
    match code {
        "busy" => true,
        "revoked" => !pairing,
        "pairing_closed" => pairing,
        "unreachable" => via_hub,
        _ => false,
    }
}

/// The Mac that answers no longer has this device. A hub's word is about the hub alone: the Mac
/// behind it stays paired.
fn removed(enrollment: Option<i64>, via_hub: bool) -> Fail {
    if via_hub {
        Fail::HubRemoved
    } else {
        Fail::Unpaired { enrollment }
    }
}

fn rejected(code: &str, via_hub: bool) -> Fail {
    match (code, via_hub) {
        ("busy", true) => Fail::HubBusy,
        ("busy", false) => Fail::MacBusy,
        ("revoked", _) => removed(None, via_hub),
        ("unreachable", _) => Fail::HubUnreachable,
        _ => Fail::CodeClosed,
    }
}

/// Drops a candidate from the end, keeping one of each address family: a server-reflexive
/// one if there is one. False when none can go.
fn drop_one(ice: &mut Ice) -> bool {
    let all: Vec<Option<Candidate>> = ice
        .candidates
        .iter()
        .map(|c| Candidate::parse(c).ok())
        .collect();
    let of = |v6: bool, srflx: bool| {
        all.iter()
            .flatten()
            .filter(|c| c.addr.is_ipv6() == v6 && (!srflx || c.kind == CandidateType::Srflx))
            .count()
    };
    let spare = |c: &Option<Candidate>| {
        c.as_ref().is_none_or(|c| {
            let v6 = c.addr.is_ipv6();
            of(v6, false) > 1 && (c.kind != CandidateType::Srflx || of(v6, true) > 1)
        })
    };
    match all.iter().rposition(spare) {
        Some(i) => {
            ice.candidates.remove(i);
            true
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hub_that_removed_this_device_leaves_the_mac_behind_it_paired() {
        assert_eq!(rejected("revoked", true), Fail::HubRemoved);
        assert_eq!(removed(Some(7), true), Fail::HubRemoved);
        // The Mac itself.
        assert_eq!(
            rejected("revoked", false),
            Fail::Unpaired { enrollment: None }
        );
        let enrollment = Some(7);
        assert_eq!(removed(enrollment, false), Fail::Unpaired { enrollment });
    }

    #[test]
    fn a_refusal_counts_only_where_it_can_be_meant() {
        assert!(fits("unreachable", false, true) && !fits("unreachable", false, false));
        assert!(fits("revoked", false, false) && !fits("revoked", true, false));
        assert!(fits("pairing_closed", true, false) && !fits("pairing_closed", false, false));
        assert!(!fits("something_new", false, true));
    }
}
