//! Sending notifications to devices (docs/spec/04-transport.md#notifications).
//!
//! The engine says what devices are to be told of (`engine::Notice`). Each goes, once it has
//! held for a moment, to every device that wants it: in a signed request to the gateway, or,
//! from a Mac set to the local network only, to a hub that passes it on. A hub's side of that
//! is [`HubDesk`].

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use denrei_proto::NotifyHub;
use denrei_proto::ids::{b64, decode_id, encode_id, id_of, parse_pub, unb64};
use denrei_proto::local::{encode_frame, take_frame};
use denrei_proto::notify::{
    AddressBody, Content, HubReply, MAX_BODY, MAX_HUBS, NotifyBody, Outcome, REQUEST_AHEAD, Reason,
    open_address, open_at_hub, seal_content, seal_to_hub,
};
use denrei_proto::rng::OsRng;
use denrei_proto::signed::Signed;
use rand_core::Rng;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep_until, timeout};

use crate::control::SharedEngine;
use crate::engine::{Engine, Notice, Target, To};
use crate::internet::hub;
use crate::keys::HostKeys;
use crate::local::lan;
use crate::util::now_secs;

/// How long an event must have held before devices are told of it.
const HOLD: Duration = Duration::from_secs(3);
/// The waits before a further try; after them, the last one again.
const WAITS: [u64; 4] = [5, 15, 45, 90];
/// No try starts later than this after the event.
const GIVE_UP: Duration = Duration::from_secs(300);
/// How long a Mac waits for a hub's answer, and a hub for the gateway's.
const HUB_WITHIN: Duration = Duration::from_secs(15);
const GATEWAY_WITHIN: Duration = Duration::from_secs(10);
/// The most addresses of hubs tried for one notification.
const MAX_CONNECTS: usize = 4;
/// The most addresses a device gives of each hub.
const MAX_ADDRS: usize = 8;
/// How long a hub remembers the requests it took, and how many. Past it, one is too old.
const SEEN_FOR: Duration = Duration::from_secs(7 * 60);
const MAX_SEEN: usize = 1024;
/// How many requests a hub passes on at once.
const MAX_PASSING: usize = 4;

fn lock(engine: &SharedEngine) -> std::sync::MutexGuard<'_, Engine> {
    engine.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the user turns on and off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Group {
    Answer,
    Done,
}

impl Group {
    pub fn of(reason: Reason) -> Self {
        match reason {
            Reason::Done => Self::Done,
            _ => Self::Answer,
        }
    }
}

/// Whose an address is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressFor {
    pub device: String,
    pub host: String,
    pub enrollment: i64,
}

/// What a device said of its notifications, as the database keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub on: Vec<Group>,
    pub address: Signed,
    pub address_for: AddressFor,
    /// When the address is no longer good. Unix time, seconds.
    pub expires: u64,
    /// The device's notification key, base64url.
    pub key: String,
    pub hubs: Vec<NotifyHub>,
}

/// Reads a `notify.set`: `None` when the device wants nothing. The error says what is wrong.
pub fn settings(
    on: &[String],
    address: Option<&Signed>,
    key: Option<&str>,
    hubs: &[NotifyHub],
) -> Result<Option<Settings>, &'static str> {
    let mut groups = Vec::new();
    for g in on {
        let g = match g.as_str() {
            "answer" => Group::Answer,
            "done" => Group::Done,
            _ => continue,
        };
        if !groups.contains(&g) {
            groups.push(g);
        }
    }
    let Some(address) = address.filter(|_| !groups.is_empty()) else {
        return Ok(None);
    };
    let body: AddressBody = open_address(address).map_err(|_| "a malformed address")?;
    if !body.is_current(now_secs()) {
        return Err("the address has expired");
    }
    let is_key = |k: &str| unb64(k).is_ok_and(|k| parse_pub(&k).is_ok());
    let Some(key) = key.filter(|k| is_key(k)) else {
        return Err("a malformed key");
    };
    if hubs.len() > MAX_HUBS {
        return Err("too many hubs");
    }
    for h in hubs {
        if !is_key(&h.host)
            || !is_key(&h.box_key)
            || h.addrs.len() > MAX_ADDRS
            || h.addrs.iter().any(|a| a.parse::<SocketAddr>().is_err())
        {
            return Err("a malformed hub");
        }
    }
    // Only a hub that the address names passes it on.
    let named = |h: &&NotifyHub| body.hubs.iter().any(|b| b.host == h.host);
    Ok(Some(Settings {
        on: groups,
        address: address.clone(),
        expires: body.expires,
        address_for: AddressFor {
            device: body.device,
            host: body.host,
            enrollment: body.enrollment,
        },
        key: key.to_owned(),
        hubs: hubs.iter().filter(named).cloned().collect(),
    }))
}

/// How a try went, and how long the gateway asks to wait before the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Answer {
    pub outcome: Outcome,
    pub wait: Option<Duration>,
}

impl Answer {
    pub fn of(outcome: Outcome) -> Self {
        Self {
            outcome,
            wait: None,
        }
    }

    /// What the gateway's answer to `POST /v1/notify` means.
    pub fn of_status(status: u16, retry_after: Option<u64>) -> Self {
        let outcome = match status {
            200 => Outcome::Sent,
            410 => Outcome::Gone,
            // 502 and 504: what stands before the gateway.
            429 | 502 | 503 | 504 => Outcome::Later,
            _ => Outcome::Refused,
        };
        Self {
            outcome,
            wait: retry_after.map(Duration::from_secs),
        }
    }
}

pub type Asked = Pin<Box<dyn Future<Output = Answer> + Send>>;

/// The gateway's `POST /v1/notify`.
pub trait Gateway: Send + Sync {
    fn notify(&self, body: Vec<u8>) -> Asked;
}

/// The gateway at `url` (`relay::check_url`).
pub fn gateway(url: &str) -> Arc<dyn Gateway> {
    Arc::new(Http {
        url: format!("{url}/v1/notify"),
    })
}

struct Http {
    url: String,
}

impl Gateway for Http {
    fn notify(&self, body: Vec<u8>) -> Asked {
        let url = self.url.clone();
        // On a thread of its own: the runtime would wait for one of its blocking tasks as the
        // daemon stops.
        let (tx, answer) = oneshot::channel();
        let ask = move || {
            let _ = tx.send(post(&url, &body));
        };
        let asking = std::thread::Builder::new().name("notify".into()).spawn(ask);
        Box::pin(async move {
            if let Err(e) = asking {
                tracing::warn!(error = %e, "no thread for a notification");
            }
            match answer.await {
                Ok(Ok(answer)) => answer,
                Ok(Err(e)) => {
                    tracing::info!(error = %format!("{e:#}"), "the gateway can't be asked");
                    Answer::of(Outcome::Later)
                }
                Err(_) => Answer::of(Outcome::Later),
            }
        })
    }
}

/// Posts `body`. Each request has a connection of its own: there are few of them. Like the
/// relay's socket, it goes through no proxy, and it follows no redirect.
fn post(url: &str, body: &[u8]) -> anyhow::Result<Answer> {
    let https = url.starts_with("https:");
    let mut config = ureq::Agent::config_builder()
        .https_only(https)
        .proxy(None)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        .max_idle_connections(0)
        .user_agent("denrei")
        .timeout_global(Some(GATEWAY_WITHIN));
    if https {
        config = config.tls_config(tls()?);
    }
    let agent: ureq::Agent = config.build().into();
    let answer = agent
        .post(url)
        .header("content-type", "application/json")
        .send(body)?;
    let wait = answer.headers().get("retry-after");
    let wait = wait.and_then(|v| v.to_str().ok()?.parse().ok());
    Ok(Answer::of_status(answer.status().as_u16(), wait))
}

/// TLS as the relay's socket has it: ring, the one provider rustls is built with, and the roots
/// the Mac trusts.
#[allow(deprecated)] // ring has no post-quantum key exchange.
fn tls() -> anyhow::Result<ureq::tls::TlsConfig> {
    use ureq::tls::{Certificate, RootCerts, TlsConfig, TlsProvider};
    let found = rustls_native_certs::load_native_certs();
    if found.certs.is_empty() {
        anyhow::bail!("no root certificates: {:?}", found.errors);
    }
    let roots = found.certs.iter();
    let roots = roots.map(|c| Certificate::from_der(c).to_owned());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    Ok(TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .root_certs(RootCerts::from(roots))
        .unversioned_rustls_crypto_provider(provider)
        .build())
}

/// How requests leave this Mac.
#[derive(Clone)]
pub enum Way {
    /// To the gateway.
    Gateway(Arc<dyn Gateway>),
    /// Through the hubs a device names: this Mac uses the local network only.
    Hubs(hub::Check),
}

impl Way {
    /// Through hubs, at the private addresses of this Mac's networks.
    pub fn hubs() -> Self {
        Self::Hubs(Arc::new(|a: SocketAddr| {
            is_private(a.ip()) && hub::forwardable(a, &lan::interface_nets())
        }))
    }
}

/// Whether `ip` is of a range for private networks.
fn is_private(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => v4.is_private(),
        IpAddr::V6(v6) => v6.is_unique_local(),
    }
}

/// Sends what the engine gives, until the task is dropped.
pub struct Sender {
    pub engine: SharedEngine,
    pub keys: Arc<HostKeys>,
    pub way: Way,
}

impl Sender {
    pub async fn run(self, mut notices: mpsc::UnboundedReceiver<Notice>) {
        let me = Arc::new(self);
        // One try at a time for each device, so that a later notification isn't overtaken by
        // the one it replaces.
        let mut turns: HashMap<To, Arc<tokio::sync::Mutex<()>>> = HashMap::new();
        let mut waiting = JoinSet::new();
        let mut telling = JoinSet::new();
        loop {
            tokio::select! {
                n = notices.recv() => {
                    let Some(n) = n else { return };
                    let at = Instant::now();
                    waiting.spawn(async move {
                        sleep_until(at + HOLD).await;
                        (n, at)
                    });
                }
                Some(Ok((n, at))) = waiting.join_next() => {
                    let devices = lock(&me.engine).notice_devices(&n);
                    for to in devices {
                        let turn = turns.entry(to.clone()).or_default().clone();
                        telling.spawn(me.clone().tell(n.clone(), to, at, turn));
                    }
                }
                Some(_) = telling.join_next() => {}
            }
        }
    }

    /// Tells `to` of `n`, which happened at `at`: tries until it is sent, no longer holds,
    /// or is too old.
    async fn tell(
        self: Arc<Self>,
        n: Notice,
        to: To,
        at: Instant,
        turn: Arc<tokio::sync::Mutex<()>>,
    ) {
        for tried in 0.. {
            let answer = {
                let _turn = turn.lock().await;
                // Those before it may have taken long.
                if Instant::now() > at + GIVE_UP {
                    tracing::info!(sid = n.sid, reason = ?n.reason(), "gave up a notification");
                    return;
                }
                let Some(target) = lock(&self.engine).notice_target(&n, &to) else {
                    return;
                };
                let answer = match self.send(&n, &to, &target, at + GIVE_UP).await {
                    Ok(Some(a)) => a,
                    Ok(None) => return,
                    Err(e) => {
                        tracing::warn!(error = %format!("{e:#}"), "cannot make a notification");
                        return;
                    }
                };
                if answer.outcome == Outcome::Gone {
                    lock(&self.engine).notify_gone(&to.device, &target.settings.address);
                }
                answer
            };
            let reason = n.reason();
            match answer.outcome {
                Outcome::Later => {}
                Outcome::Sent => {
                    tracing::info!(sid = n.sid, ?reason, "notified a device");
                    return;
                }
                o => {
                    tracing::info!(sid = n.sid, ?reason, outcome = ?o, "a notification wasn't taken");
                    return;
                }
            }
            let wait = Duration::from_secs(WAITS[WAITS.len().min(tried + 1) - 1]);
            // A longer wait than all the tries take is as good as none.
            let asked = answer.wait.unwrap_or_default().min(GIVE_UP);
            let next = Instant::now() + wait.max(asked);
            if next > at + GIVE_UP {
                tracing::info!(sid = n.sid, ?reason, "gave up a notification");
                return;
            }
            sleep_until(next).await;
        }
    }

    /// A request for one try, signed now.
    fn request(&self, n: &Notice, t: &Target) -> anyhow::Result<NotifyBody> {
        let content = Content {
            event: b64(&n.event),
            t: n.at.max(0).cast_unsigned() / 1000,
            enrollment: t.device.added_at,
            s: n.sid.clone(),
            reason: n.reason(),
            title: t.title.clone(),
        };
        let message = seal_content(
            &self.keys.id,
            &decode_id(&t.device.id)?,
            &self.keys.sign,
            &unb64(&t.settings.key)?,
            &content,
            &mut OsRng,
        )?;
        let mut id = [0; 16];
        OsRng.fill_bytes(&mut id);
        let address = t.settings.address.clone();
        let body = NotifyBody::new(
            &self.keys.sign,
            address,
            id,
            now_secs(),
            &t.replaces,
            message,
        )?;
        Ok(body)
    }

    /// One try, in which no hub is asked after `until`. `None`: the device isn't to be told
    /// any more.
    async fn send(
        &self,
        n: &Notice,
        to: &To,
        t: &Target,
        until: Instant,
    ) -> anyhow::Result<Option<Answer>> {
        let check = match &self.way {
            Way::Gateway(g) => {
                let body = serde_json::to_vec(&self.request(n, t)?)?;
                return Ok(Some(ask(g.as_ref(), body).await));
            }
            Way::Hubs(check) => check,
        };
        // No hub to ask is nowhere to send. One that didn't take it may be the wrong one, so
        // the next is asked.
        let mut answer = Answer::of(Outcome::Refused);
        let mut connects = 0;
        for h in &t.settings.hubs {
            for addr in h.addrs.iter().filter_map(|a| a.parse().ok()) {
                if connects == MAX_CONNECTS {
                    return Ok(Some(answer));
                }
                if !check(addr) {
                    continue;
                }
                // The one before may have taken long.
                if connects > 0 {
                    if Instant::now() > until {
                        return Ok(Some(answer));
                    }
                    match lock(&self.engine).notice_target(n, to) {
                        None => return Ok(None),
                        // The device said something new: the next try goes by that.
                        Some(now) if now.settings != t.settings => {
                            return Ok(Some(Answer::of(Outcome::Later)));
                        }
                        Some(_) => {}
                    }
                }
                connects += 1;
                // Made for each connection: a hub takes a request once.
                let request = self.request(n, t)?;
                match through(h, addr, check, &request).await {
                    // The gateway's word, which it would give through another hub too.
                    Ok(a) if a.wait.is_some() => return Ok(Some(a)),
                    Ok(a) => match a.outcome {
                        Outcome::Sent | Outcome::Gone => return Ok(Some(a)),
                        Outcome::Refused => break,
                        Outcome::Later => {
                            answer.outcome = Outcome::Later;
                            break;
                        }
                    },
                    Err(e) => {
                        tracing::info!(%addr, error = %format!("{e:#}"), "no answer from a hub");
                        answer.outcome = Outcome::Later;
                    }
                }
            }
        }
        // A Mac away from its hubs' networks may be back before the event is too old.
        if connects == 0 && !t.settings.hubs.is_empty() {
            answer.outcome = Outcome::Later;
        }
        Ok(Some(answer))
    }
}

/// Asks the gateway, within its time.
async fn ask(gateway: &dyn Gateway, body: Vec<u8>) -> Answer {
    timeout(GATEWAY_WITHIN, gateway.notify(body))
        .await
        .unwrap_or(Answer::of(Outcome::Later))
}

/// Hands `request` to hub `h` at `addr`.
async fn through(
    h: &NotifyHub,
    addr: SocketAddr,
    check: &hub::Check,
    request: &NotifyBody,
) -> anyhow::Result<Answer> {
    let id = id_of(&parse_pub(&unb64(&h.host)?)?);
    let (frame, reply) = seal_to_hub(&id, &unb64(&h.box_key)?, request, &mut OsRng)?;
    let mut stream = hub::connect(addr, check).await?;
    let answer = async {
        stream.write_all(&encode_frame(&frame)?).await?;
        let mut buf = Vec::new();
        loop {
            if let Some(answer) = take_frame(&mut buf)? {
                return anyhow::Ok(answer);
            }
            anyhow::ensure!(buf.len() <= MAX_BODY, "too long an answer");
            anyhow::ensure!(stream.read_buf(&mut buf).await? > 0, "the hub closed it");
        }
    };
    let answer = timeout(HUB_WITHIN, answer).await.context("no answer")??;
    let reply = reply.open(&answer)?;
    Ok(Answer {
        outcome: reply.outcome,
        wait: reply.retry_after.map(Duration::from_secs),
    })
}

/// Where a hub takes the notifications of other Macs.
pub struct HubDesk {
    engine: SharedEngine,
    keys: Arc<HostKeys>,
    gateway: Arc<dyn Gateway>,
    /// When it began to remember. Unix time, seconds.
    since: u64,
    /// The ids of the requests taken, and when.
    seen: Mutex<HashMap<String, Instant>>,
    passing: Semaphore,
}

impl HubDesk {
    pub fn new(engine: SharedEngine, keys: Arc<HostKeys>, gateway: Arc<dyn Gateway>) -> Self {
        Self {
            engine,
            keys,
            gateway,
            since: now_secs(),
            seen: Mutex::default(),
            passing: Semaphore::new(MAX_PASSING),
        }
    }

    /// Takes a Mac's frame: the answer to it, or none for one that doesn't open.
    pub async fn take(&self, frame: &[u8]) -> Option<Vec<u8>> {
        let secret = self.keys.boxk.to_bytes();
        let (body, reply) = open_at_hub(&self.keys.id, &secret, frame).ok()?;
        let Answer { outcome, wait } = self.pass_on(body).await;
        tracing::info!(?outcome, "another Mac's notification");
        let answer = HubReply {
            outcome,
            retry_after: wait.map(|w| w.as_secs()),
        };
        reply.seal(&answer, &mut OsRng).ok()
    }

    async fn pass_on(&self, body: NotifyBody) -> Answer {
        let (refused, later) = (Answer::of(Outcome::Refused), Answer::of(Outcome::Later));
        let Ok((address, request)) = body.check(now_secs()) else {
            return refused;
        };
        if !self.is_ours(&address) {
            return refused;
        }
        // It may have been taken before the daemon started, whose memory is gone. The Mac
        // signs a new one for its next try.
        if request.t <= self.since + REQUEST_AHEAD {
            return later;
        }
        let Ok(_passing) = self.passing.try_acquire() else {
            return later;
        };
        {
            let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
            seen.retain(|_, at| at.elapsed() < SEEN_FOR);
            if seen.contains_key(&request.id) {
                return refused;
            }
            if seen.len() >= MAX_SEEN {
                return later;
            }
            seen.insert(request.id, Instant::now());
        }
        let Ok(body) = serde_json::to_vec(&body) else {
            return refused;
        };
        ask(self.gateway.as_ref(), body).await
    }

    /// Whether the address names this hub, and is by a device paired with it as the address
    /// says.
    fn is_ours(&self, address: &AddressBody) -> bool {
        let me = b64(&self.keys.public());
        let Some(named) = address.hubs.iter().find(|h| h.host == me) else {
            return false;
        };
        let Some(key) = unb64(&address.device).ok() else {
            return false;
        };
        let Ok(device) = parse_pub(&key) else {
            return false;
        };
        lock(&self.engine)
            .active_device(&encode_id(&id_of(&device)))
            .is_some_and(|d| d.sign_key == key && d.added_at == named.enrollment)
    }
}

#[cfg(test)]
pub(crate) mod tests;
