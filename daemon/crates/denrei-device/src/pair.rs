//! Pairing with a Mac from its link (docs/spec/06-security.md#pairing): the local network, or
//! the internet path with the link's grant; the words; and both sides' confirmation.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use denrei_proto::handshake::{Mode, pairing_proof};
use denrei_proto::ids::{b64, check_key_pair, encode_id, id_of, parse_pub, pub_bytes, unb64};
use denrei_proto::revision::Revisions;
use denrei_proto::signed::Signed;
use denrei_proto::{MIN_REVISION, REVISION, fingerprint, local, relay as grants};
use hmac::{Hmac, KeyInit, Mac};
use p256::ecdsa::VerifyingKey;
use p256::elliptic_curve::sec1::ToSec1Point;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep, sleep_until};

use crate::fail::Fail;
use crate::host::{Details, PairedHost};
use crate::internet::{Drive, OnProgress, Pending, Signaling};
use crate::link::{LAST_WORD, Live};
use crate::pipe::Pipe;
use crate::unpair::Unpairing;
use crate::{Core, Keys, paths, random16, relay, session};

/// How long the pairing tag has to show up before the internet path starts too.
const INTERNET_AFTER: Duration = Duration::from_secs(2);
/// The Mac takes the request, and names itself, within about a second.
const HOST_WITHIN: Duration = Duration::from_secs(5);
/// The Mac ends an attempt 5 minutes after the request, and says so.
const ANSWER_WITHIN: Duration = Duration::from_secs(330);
/// A cancel after Words match may cross the Mac's `paired`.
const CROSSING: Duration = Duration::from_secs(20);
/// A kept attempt with less time than this left can't be taken up again.
const USABLE: Duration = Duration::from_secs(4);
const MAX_SPENT: usize = 64;

/// What this device calls itself to the Mac.
#[derive(Debug, Clone)]
pub struct PairName {
    pub name: String,
    pub model: String,
}

struct Link {
    host_id: String,
    host_key: Vec<u8>,
    key: VerifyingKey,
    box_key: Vec<u8>,
    ticket: [u8; 32],
    grant: Option<Signed>,
}

/// Reads a pairing link. The error says what is wrong with it.
fn parse(text: &str) -> Result<Link, &'static str> {
    let u = url::Url::parse(text.trim()).map_err(|_| "not_a_link")?;
    if u.scheme() != "denrei" || u.host_str() != Some("pair") {
        return Err("not_a_link");
    }
    let mut q: HashMap<String, String> = HashMap::new();
    for (k, v) in u.query_pairs().into_owned() {
        if q.insert(k, v).is_some() {
            return Err("invalid");
        }
    }
    if q.get("v").map(String::as_str) != Some("2") {
        return Err("version");
    }
    let bytes = |k: &str| q.get(k).and_then(|v| unb64(v).ok()).ok_or("invalid");
    let host_key = bytes("hk")?;
    let key = parse_pub(&host_key).map_err(|_| "invalid")?;
    let host_id = q.get("host").cloned().ok_or("invalid")?;
    if encode_id(&id_of(&key)) != host_id {
        return Err("invalid");
    }
    let box_key = bytes("bk")?;
    check_key_pair(&host_key, &box_key).map_err(|_| "invalid")?;
    let ticket = bytes("t")?.try_into().map_err(|_| "invalid")?;
    let grant = match q.get("g") {
        Some(g) => {
            let (body, sig) = g.split_once('.').ok_or("invalid")?;
            Some(Signed {
                body: body.into(),
                sig: sig.into(),
            })
        }
        None => None,
    };
    Ok(Link {
        host_id,
        host_key,
        key,
        box_key,
        ticket,
        grant,
    })
}

/// Checks a pairing link: the id of its Mac.
pub fn check_link(text: &str) -> Result<String, Fail> {
    match parse(text) {
        Ok(l) => Ok(l.host_id),
        Err(why) => Err(Fail::BadLink { why: why.into() }),
    }
}

/// Why a ticket takes no new attempt.
#[derive(Clone, Copy)]
enum Spent {
    Sent,
    /// Given up once the two sides were connecting.
    Interrupted,
}

impl From<Spent> for Fail {
    fn from(s: Spent) -> Self {
        match s {
            Spent::Sent => Self::CodeSpent,
            Spent::Interrupted => Self::PairingInterrupted,
        }
    }
}

#[derive(Default)]
struct Held {
    /// Internet attempts whose offer went out and whose pairing was given up before an answer:
    /// the Mac may hold the ticket for them, so the same link takes them up again.
    kept: HashMap<[u8; 32], Pending>,
    spent: HashMap<[u8; 32], Spent>,
}

/// What became of the pairing links used so far.
#[derive(Clone, Default)]
pub(crate) struct Tickets(Arc<Mutex<Held>>);

impl Tickets {
    fn spend(&self, ticket: [u8; 32], why: Spent) {
        let mut h = self.0.lock().unwrap();
        // Links expire within minutes anyway.
        if h.spent.len() >= MAX_SPENT {
            h.spent.clear();
        }
        h.spent.entry(ticket).or_insert(why);
        h.kept.remove(&ticket);
    }

    /// The attempt kept for the ticket, if it can still go on.
    fn take(&self, ticket: [u8; 32]) -> Result<Option<Pending>, Fail> {
        let kept = {
            let mut h = self.0.lock().unwrap();
            if let Some(why) = h.spent.get(&ticket) {
                return Err((*why).into());
            }
            h.kept.remove(&ticket)
        };
        match kept {
            Some(p) if p.open_by <= Instant::now() + USABLE => {
                self.spend(ticket, Spent::Sent);
                Err(Fail::CodeSpent)
            }
            p => Ok(p),
        }
    }

    fn keep(&self, ticket: [u8; 32], p: Pending) {
        let open_by = p.open_by;
        let mut h = self.0.lock().unwrap();
        if h.spent.contains_key(&ticket) {
            return;
        }
        h.kept.insert(ticket, p);
        drop(h);
        let tickets = self.clone();
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                sleep_until(open_by).await;
                let held = &tickets.0;
                let over = held
                    .lock()
                    .unwrap()
                    .kept
                    .get(&ticket)
                    .is_some_and(|p| p.open_by == open_by);
                if over {
                    tickets.spend(ticket, Spent::Sent);
                }
            });
        }
    }
}

/// An internet attempt under way. Dropped before it settled, the pairing was given up: the
/// attempt is kept, or its ticket spent.
struct Attempt<'a> {
    tickets: &'a Tickets,
    ticket: [u8; 32],
    pending: Option<Pending>,
    /// The data channel opened, or the answer came: it can't be taken up again.
    connecting: bool,
    settled: bool,
}

impl Attempt<'_> {
    fn settle(&mut self) {
        self.settled = true;
        if self.connecting || self.pending.as_ref().is_none_or(|p| p.reached) {
            self.tickets.spend(self.ticket, Spent::Sent);
        }
    }
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        match self.pending.take() {
            Some(p) if p.answered => self.tickets.spend(self.ticket, Spent::Interrupted),
            Some(p) if p.reached => self.tickets.keep(self.ticket, p),
            None if self.connecting => self.tickets.spend(self.ticket, Spent::Interrupted),
            _ => {}
        }
    }
}

/// A pairing channel whose request went out. Dropped, it tells the Mac that this device gave
/// up: the Mac may be showing the words.
struct Asked {
    live: Option<Live>,
    /// The side that is too old, when that is why.
    outdated: Option<&'static str>,
}

impl Asked {
    fn live(&mut self) -> &mut Live {
        self.live.as_mut().expect("until dropped")
    }

    /// The Mac ended it: nothing to tell it.
    fn over(&mut self) {
        self.live = None;
    }
}

impl Drop for Asked {
    fn drop(&mut self) {
        let (Some(mut live), Ok(rt)) = (self.live.take(), tokio::runtime::Handle::try_current())
        else {
            return;
        };
        let mut confirm = json!({"t": "pair.confirm", "ok": false});
        if let Some(side) = self.outdated {
            confirm["code"] = denrei_proto::CODE_OUTDATED.into();
            confirm["detail"] = json!({"code": format!("{side}_too_old")});
        }
        rt.spawn(async move {
            if live.say(confirm.to_string().into_bytes()).is_ok() {
                sleep(LAST_WORD).await;
            }
        });
    }
}

/// A pairing the Mac took: both sides show the words.
struct Won {
    asked: Asked,
    words: Vec<&'static str>,
    name: String,
}

/// What became of a pairing whose words were shown.
enum Decided {
    Paired(Box<PairedHost>),
    Failed(Fail),
    /// Given up here, with the Mac if it had paired by then.
    GivenUp(Option<Box<PairedHost>>),
}

/// The pairing under way, for the app's answers.
pub(crate) struct Handle {
    answers: mpsc::UnboundedSender<bool>,
    /// Ends once the pairing no longer needs its link.
    settled: oneshot::Receiver<()>,
}

impl Handle {
    pub fn answer(&self, matches: bool) {
        let _ = self.answers.send(matches);
    }
}

pub(crate) struct Pairing {
    pub id: u64,
    pub core: Arc<Core>,
    pub tickets: Tickets,
    pub unpairing: Unpairing,
    pub name: PairName,
}

/// The Mac's `pair.host` or `paired`.
#[derive(Deserialize)]
struct Answer {
    t: String,
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    host: Option<Details>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    detail: Option<Value>,
    #[serde(default)]
    rev: Option<u32>,
    #[serde(default)]
    min_rev: Option<u32>,
}

fn refusal(a: Answer) -> Fail {
    let peer = Revisions {
        rev: a.rev,
        min_rev: a.min_rev,
    };
    if a.code.as_deref() == Some(denrei_proto::CODE_OUTDATED) {
        return match a.detail.as_ref().and_then(|d| d["code"].as_str()) {
            Some("mac_too_old") => Fail::Outdated { side: "mac" },
            Some("app_too_old") => Fail::Outdated { side: "app" },
            _ => Fail::outdated(peer).unwrap_or(Fail::Outdated { side: "app" }),
        };
    }
    Fail::PairingRefused {
        why: a.code,
        message: a.message.unwrap_or_default(),
        detail: a.detail,
    }
}

fn box_public(keys: &Keys) -> Vec<u8> {
    let point = keys.box_secret.public_key().to_sec1_point(false);
    point.as_bytes().to_vec()
}

/// `pair.offer` (docs/spec/05-protocol.md#pairoffer).
fn offer(link: &Link, keys: &Keys, p: &Pending) -> Value {
    let (sign_key, box_key) = (pub_bytes(&keys.signer.public()), box_public(keys));
    let mut mac = Hmac::<Sha256>::new_from_slice(&link.ticket).expect("any length");
    for part in [
        b"denrei-pair-offer/2".as_slice(),
        &p.id,
        &sign_key,
        &box_key,
    ] {
        mac.update(part);
    }
    json!({
        "t": "pair.offer", "id": b64(&random16()), "expires": p.expires,
        "attempt": b64(&p.id), "ice": p.ice.to_value(),
        "ticket": b64(&Sha256::digest(link.ticket)),
        "sign_key": b64(&sign_key), "box_key": b64(&box_key),
        "proof": b64(&mac.finalize().into_bytes()),
    })
}

impl Pairing {
    fn event(&self, kind: &str, mut v: Value) {
        v["pairing"] = self.id.into();
        self.core.platform.event(0, "", kind, &v.to_string());
    }

    pub fn start(self, link: String, before: Option<Handle>) -> Handle {
        let (answers, rx) = mpsc::unbounded_channel();
        let (settling, settled) = oneshot::channel();
        tokio::spawn(async move {
            if let Some(before) = before {
                before.answer(false);
                let _ = before.settled.await;
            }
            self.run(&link, rx, settling).await;
        });
        Handle { answers, settled }
    }

    async fn run(
        self,
        text: &str,
        mut answers: mpsc::UnboundedReceiver<bool>,
        settling: oneshot::Sender<()>,
    ) {
        let link = match parse(text) {
            Ok(l) => l,
            Err(why) => {
                let error = Fail::BadLink { why: why.into() };
                return self.event("pair.failed", json!({"error": error, "spent": false}));
            }
        };
        // The ticket went out on the local path.
        let sent = AtomicBool::new(false);
        let found = tokio::select! {
            r = self.reach(&link, &sent) => r,
            () = given_up(&mut answers) => {
                self.core.log("pairing given up");
                let spent = self.spent(&link, sent.load(Ordering::Relaxed));
                return self.event("pair.given_up", json!({"spent": spent}));
            }
        };
        drop(settling);
        let won = match found {
            Ok(won) => won,
            Err(why) => return self.failed(&link, &why, sent.load(Ordering::Relaxed)),
        };
        self.event("pair.words", json!({"words": won.words, "name": won.name}));
        match self.decide(&link, won.asked, &mut answers).await {
            Decided::Paired(host) => self.event("pair.done", json!({"host": host})),
            Decided::Failed(why) => self.failed(&link, &why, true),
            Decided::GivenUp(crossed) => {
                self.event("pair.given_up", json!({"spent": true, "host": crossed}));
                if let Some(host) = crossed {
                    self.unpairing.tell(*host, None);
                }
            }
        }
    }

    fn failed(&self, link: &Link, why: &Fail, sent: bool) {
        self.core.log(format!("pairing failed: {why:?}"));
        let spent = self.spent(link, sent);
        self.event("pair.failed", json!({"error": why, "spent": spent}));
    }

    /// Whether the link can't be used again.
    fn spent(&self, link: &Link, sent: bool) -> bool {
        sent || {
            let tickets = self.tickets.0.lock().unwrap();
            tickets.spent.contains_key(&link.ticket)
        }
    }

    /// Connects on the first path whose handshake the Mac takes, up to its `pair.host`.
    async fn reach(&self, link: &Link, sent: &AtomicBool) -> Result<Won, Fail> {
        let tags = [local::pairing_tag(&link.ticket)];
        let services = self.core.services.subscribe();
        let internet = self.core.internet.as_ref().zip(link.grant.as_ref());
        let internet = internet.map(|(i, grant)| {
            paths::later(move || {
                Box::pin(async move {
                    let mut a = Attempt {
                        tickets: &self.tickets,
                        ticket: link.ticket,
                        pending: None,
                        connecting: false,
                        settled: false,
                    };
                    let r = self.over_internet(link, i, grant, &mut a).await;
                    a.settle();
                    r
                })
            })
        });
        let after = if self.core.network.read().unwrap().no_local {
            Duration::ZERO
        } else {
            INTERNET_AFTER
        };
        let (won, is_local) = paths::race(
            after,
            false,
            |search| {
                Box::pin(async move {
                    search
                        .first(services, &tags, None, |addrs| async move {
                            self.ask(link, Pipe::connect(&addrs).await?, sent).await
                        })
                        .await
                })
            },
            internet,
        )
        .await
        .map_err(|(why, _)| why)?;
        if is_local {
            self.tickets.spend(link.ticket, Spent::Sent);
        }
        Ok(won)
    }

    async fn over_internet(
        &self,
        link: &Link,
        internet: &crate::internet::Internet,
        grant: &Signed,
        a: &mut Attempt<'_>,
    ) -> Result<Won, Fail> {
        a.pending = self.tickets.take(link.ticket)?;
        if a.pending.is_none() {
            // Nothing went out yet: failing here leaves the link good.
            let started = match internet.check_quiet(&link.key, true) {
                Ok(()) => internet.start().await,
                Err(e) => Err(e),
            };
            match started {
                Ok(p) => a.pending = Some(p),
                Err(e) => {
                    a.settled = true;
                    return Err(e);
                }
            }
        }
        let relay_key = grants::pair_relay_key(&link.ticket);
        let signaling = Signaling {
            to: relay::To {
                key: &link.key,
                box_key: &link.box_key,
            },
            keys: &self.core.keys,
            grant,
            signer: &relay_key,
            pairing: true,
            via_hub: false,
            enrollment: None,
            linked: None,
            offer: Box::new(|p| offer(link, &self.core.keys, p)),
        };
        let (core, id) = (self.core.clone(), self.id);
        let progress: OnProgress = Arc::new(move |p| {
            let v = json!({"pairing": id, "progress": p});
            core.platform.event(0, "", "pair.progress", &v.to_string());
        });
        let drive = internet
            .drive(&mut a.pending, &signaling, &progress)
            .await?;
        a.connecting = true;
        match drive {
            Drive::Open(pipe) => self.ask(link, *pipe, &AtomicBool::new(false)).await,
            Drive::TooLate => Err(Fail::NoAnswer),
        }
    }

    /// The pairing handshake and the request on `pipe`, up to the Mac's `pair.host`.
    async fn ask(&self, link: &Link, mut pipe: Pipe, sent: &AtomicBool) -> Result<Won, Fail> {
        let keys = &self.core.keys;
        let deadline = Instant::now() + session::HANDSHAKE;
        let ticket = Some(&link.ticket);
        let channel =
            session::handshake(Mode::Pairing, link.key, keys, ticket, &mut pipe, deadline).await?;
        sent.store(true, Ordering::Relaxed);
        let th3 = channel.th3;
        let proof = tokio::task::block_in_place(|| pairing_proof(&*keys.signer, &th3))?;
        let mut live = Live::new(pipe, channel);
        let request = json!({
            "t": "pair", "name": self.name.name, "model": self.name.model,
            "sign_key": b64(&pub_bytes(&keys.signer.public())),
            "box_key": b64(&box_public(keys)),
            "proof": b64(&proof),
            "rev": REVISION, "min_rev": MIN_REVISION,
        });
        live.say(request.to_string().into_bytes())?;
        let mut asked = Asked {
            live: Some(live),
            outdated: None,
        };
        let message = asked
            .live()
            .message(
                Instant::now() + HOST_WITHIN,
                "the Mac to take the pairing request",
            )
            .await?;
        let answer: Answer = serde_json::from_str(&message)
            .map_err(|_| Fail::unexpected("a message that is not valid"))?;
        match (answer.t.as_str(), &answer.name) {
            ("pair.host", Some(name)) => {
                let peer = Revisions {
                    rev: answer.rev,
                    min_rev: answer.min_rev,
                };
                if let Some(why) = Fail::outdated(peer) {
                    if let Fail::Outdated { side } = &why {
                        asked.outdated = Some(side);
                    }
                    return Err(why);
                }
                Ok(Won {
                    asked,
                    words: fingerprint::words(&th3).to_vec(),
                    name: name.clone(),
                })
            }
            ("paired", _) if !answer.ok => {
                asked.over();
                Err(refusal(answer))
            }
            _ => Err(Fail::unexpected("expected pair.host from the Mac")),
        }
    }

    /// The user's answer and the Mac's.
    async fn decide(
        &self,
        link: &Link,
        mut asked: Asked,
        answers: &mut mpsc::UnboundedReceiver<bool>,
    ) -> Decided {
        let deadline = Instant::now() + ANSWER_WITHIN;
        let mut confirmed = false;
        loop {
            tokio::select! {
                biased;
                a = answers.recv() => {
                    if a == Some(true) {
                        if !std::mem::replace(&mut confirmed, true)
                            && let Err(e) = asked.live().say(br#"{"t":"pair.confirm","ok":true}"#.to_vec())
                        {
                            return Decided::Failed(e);
                        }
                        continue;
                    }
                    let crossed = if confirmed {
                        self.crossing(link, asked).await
                    } else {
                        None
                    };
                    return Decided::GivenUp(crossed.map(Box::new));
                }
                m = asked.live().message(deadline, "the Mac's answer") => {
                    let r = m.and_then(|m| self.paired(link, &asked, &m));
                    // Neither an answer nor a lost channel leaves anything to cancel.
                    if confirmed || r.is_err() {
                        asked.over();
                    }
                    return match r {
                        Ok(_) if !confirmed => Decided::Failed(Fail::unexpected(
                            "the Mac paired before the words were confirmed on this device",
                        )),
                        Ok(host) => Decided::Paired(Box::new(host)),
                        Err(why) => Decided::Failed(why),
                    };
                }
            }
        }
    }

    /// Cancels after Words match. The Mac, if it paired meanwhile: it is to be unpaired again.
    async fn crossing(&self, link: &Link, mut asked: Asked) -> Option<PairedHost> {
        let cancel = br#"{"t":"pair.confirm","ok":false}"#.to_vec();
        let mut crossed = None;
        if asked.live().say(cancel).is_ok() {
            let end = Instant::now() + CROSSING;
            if let Ok(m) = asked.live().message(end, "the Mac's answer").await {
                crossed = self.paired(link, &asked, &m).ok();
            }
        }
        asked.over();
        crossed
    }

    fn paired(&self, link: &Link, asked: &Asked, message: &str) -> Result<PairedHost, Fail> {
        let answer: Answer = serde_json::from_str(message)
            .ok()
            .filter(|a: &Answer| a.t == "paired")
            .ok_or_else(|| Fail::unexpected("expected paired from the Mac"))?;
        if !answer.ok || answer.host.is_none() {
            return Err(refusal(answer));
        }
        let host = answer.host.expect("checked");
        if host.id.as_deref() != Some(&link.host_id) {
            return Err(Fail::unexpected("the Mac answered with another host id"));
        }
        let box_key = host.box_key.as_deref().and_then(|k| unb64(k).ok());
        if box_key.as_ref() != Some(&link.box_key) {
            return Err(Fail::unexpected("the Mac answered with another box key"));
        }
        let key_len = host.discovery_key.as_deref().map(unb64);
        let (Some(Ok(key)), Some(epoch)) = (key_len, host.discovery_epoch) else {
            return Err(Fail::unexpected("the Mac's discovery key is missing"));
        };
        if key.len() != 32 {
            return Err(Fail::unexpected("the Mac's discovery key is invalid"));
        }
        let address = asked.live.as_ref().and_then(|l| l.pipe.address);
        let mut paired = PairedHost {
            id: link.host_id.clone(),
            key: b64(&link.host_key),
            name: host.name.unwrap_or_default(),
            box_key: b64(&link.box_key),
            discovery_key: Some(b64(&key)),
            discovery_epoch: epoch,
            last_address: address.map(|a| a.to_string()),
            addresses: Vec::new(),
            grant: None,
            enrollment: host.enrollment,
            local_only: false,
            hub: false,
            alias: None,
            hub_link_off: false,
            notify: None,
            hub_notify: false,
            notify_on: None,
            notify_told: Vec::new(),
        };
        paired.learn_grant(host.grant.as_ref(), &self.core.keys.signer.public());
        Ok(paired)
    }
}

/// Until the pairing is given up. Words match, before there are words, means nothing.
async fn given_up(answers: &mut mpsc::UnboundedReceiver<bool>) {
    while answers.recv().await == Some(true) {}
}
