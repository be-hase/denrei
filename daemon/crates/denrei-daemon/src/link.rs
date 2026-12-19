//! One device connection, whatever path it came by (docs/spec/04-transport.md).
//!
//! A path hands each connection's frames to a [`PeerTask`] and writes what it sends
//! ([`Out`]). The task runs the channel handshake, then either the application protocol (the
//! same as a local client) or a pairing.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context, bail};
use denrei_proto::Text;
use denrei_proto::handshake::{
    Channel, Ephemeral, HostCheck, HostHandshake, HostResume, MSG_R1, Mode, WINDOW, abort,
    verify_pairing_proof,
};
use denrei_proto::ids::{Id, b64, encode_id, id_of, parse_pub, unb64};
use denrei_proto::{ProtoError, ServerMessage, fingerprint};
use rand_core::OsRng;
use tokio::sync::{OwnedSemaphorePermit, mpsc, oneshot, watch};
use tokio::time::{Instant, timeout, timeout_at};

use crate::channels::{Attach, Channels, Enrollment, Late, Membership, Moved, RESUME_WINDOW};
use crate::control::{Client, ClientIo, SharedEngine, serve_client};
use crate::engine::check_device_name;
use crate::keys::HostKeys;
use crate::pairing::{
    CODE_CANCELLED, CODE_EXPIRED, DECISION_TIMEOUT, PairConfirm, PairEvent, PairHostName,
    PairRequest, PairResponse, PairedHost, Pairing,
};
use crate::store::DeviceRec;
use crate::util::now_ms;

/// Time for the whole handshake, from accepting the connection
/// (docs/spec/04-transport.md#limits).
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// Time for the first pairing message once the pairing channel exists.
const PAIR_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a removed device's channel waits for its `unpaired.ack`.
const UNPAIRED_ACK_WAIT: Duration = Duration::from_secs(5);
/// Time for the pairing answer to be written to the connection.
const PAIR_ANSWER_TIMEOUT: Duration = Duration::from_secs(20);
/// Frames queued from a connection before it counts as flooding.
pub const PEER_QUEUE: usize = 256;
/// Send an empty record when nothing was sent for this long.
const KEEPALIVE: Duration = Duration::from_secs(20);

/// Acknowledge after this many records or bytes, or this long after the first unacknowledged
/// record (docs/spec/05-protocol.md#records).
const ACK_EVERY: u64 = 32;
const ACK_BYTES: usize = 1024 * 1024;
const ACK_DELAY: Duration = Duration::from_secs(1);

/// What every connection needs from the daemon.
pub struct LinkCtx {
    pub engine: SharedEngine,
    pub keys: Arc<HostKeys>,
    pub pairing: Pairing,
    /// Device channels, kept for resumption.
    pub channels: Channels,
}

fn lock(engine: &SharedEngine) -> std::sync::MutexGuard<'_, crate::engine::Engine> {
    engine.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a connection task gives its path to write.
pub enum Out {
    /// One frame: a handshake message or a record.
    Frame(Vec<u8>),
    /// A frame whose writing commits something. The path writes it only if `done` is still
    /// awaited and `deadline` hasn't passed, runs `then` right after the complete write,
    /// and answers `done`. Otherwise it drops `then` and closes the connection, so the
    /// frame is never written after its sender gave up.
    Commit {
        frame: Vec<u8>,
        deadline: Instant,
        then: Box<dyn FnOnce() + Send>,
        done: oneshot::Sender<()>,
    },
}

/// Learns which device a connection belongs to, so a revocation can end it. Called with the
/// engine locked, right after the device was found still paired: a revocation (which holds
/// the engine while it ends the device's connections) either comes first, and the
/// connection is refused, or finds the connection registered.
pub type Register = Box<dyn FnOnce(&str) + Send + Sync>;

/// What the channel of an internet attempt must be: its `m1` must match the offer that
/// started the attempt (docs/spec/04-transport.md#signaling).
#[derive(Debug, Clone)]
pub enum Expect {
    /// Device mode, for the device that signed the `rtc.offer`, in the enrollment the
    /// offer was taken in (its `added_at`): a channel of a later one isn't made on it.
    Device { id: Id, added_at: i64 },
    /// Pairing mode, with the ticket and the keys of the `pair.offer` that reserved it.
    Pairing {
        ticket: [u8; 32],
        attempt: [u8; 16],
        sign_key: Vec<u8>,
        box_key: Vec<u8>,
    },
}

/// Runs one connection: `rx` yields its frames, `out` takes what to send. The handshake (or
/// resumption) must finish by `deadline`; the `unauthenticated` permit is released once it
/// has. A device channel runs on its own task, which outlives the connection; the
/// connection's task ends when the channel lets the connection go.
/// `expect` binds the channel to an internet attempt; local connections have none.
pub struct PeerTask {
    pub ctx: Arc<LinkCtx>,
    pub out: mpsc::Sender<Out>,
    pub deadline: Instant,
    pub unauthenticated: Option<OwnedSemaphorePermit>,
    pub register: Option<Register>,
    pub expect: Option<Expect>,
    /// Set when a resumption moves the channel on this connection to another: the
    /// connection's writer then writes nothing more.
    pub moved: Moved,
}

impl PeerTask {
    async fn send(&self, frame: Vec<u8>) -> anyhow::Result<()> {
        self.out
            .send(Out::Frame(frame))
            .await
            .map_err(|_| anyhow::anyhow!("the connection closed"))
    }

    /// Whether the device's current enrollment is the one an internet attempt was offered
    /// in (always, for a connection that isn't one).
    fn expected_enrollment(&self, added_at: i64) -> bool {
        match &self.expect {
            Some(Expect::Device { added_at: a, .. }) => *a == added_at,
            _ => true,
        }
    }

    async fn refuse<T>(&self, why: &str) -> anyhow::Result<T> {
        let _ = self.send(abort(why)).await;
        bail!("handshake refused: {why}")
    }

    pub async fn run(mut self, mut rx: mpsc::Receiver<Vec<u8>>) -> anyhow::Result<()> {
        let mut m1 = timeout_at(self.deadline, rx.recv())
            .await
            .context("no handshake")?
            .context("peer left")?;
        if m1.first() == Some(&MSG_R1) {
            match self.resume(&m1, rx).await? {
                None => return Ok(()),
                // Refused, with the transport left open for a new channel.
                Some(back) => {
                    rx = back;
                    m1 = timeout_at(self.deadline, rx.recv())
                        .await
                        .context("no handshake")?
                        .context("peer left")?;
                    if m1.first() == Some(&MSG_R1) {
                        return self.refuse("one resumption per connection").await;
                    }
                }
            }
        }
        let (mode, device_id) = match HostHandshake::peek(&m1) {
            Ok(v) => v,
            Err(ProtoError::Version(v)) => return self.refuse(&handshake_version_refusal(v)).await,
            Err(_) => return self.refuse("malformed handshake").await,
        };
        let bound = match (&self.expect, mode) {
            (None, _) => true,
            (Some(Expect::Device { id, .. }), Mode::Device) => *id == device_id,
            (Some(Expect::Pairing { sign_key, .. }), Mode::Pairing) => {
                parse_pub(sign_key).is_ok_and(|k| id_of(&k) == device_id)
            }
            _ => false,
        };
        if !bound {
            return self
                .refuse("this connection was offered for another device")
                .await;
        }
        let device_text = encode_id(&device_id);
        match mode {
            Mode::Device => {
                let found = {
                    let e = lock(&self.ctx.engine);
                    match e
                        .active_device(&device_text)
                        .filter(|d| self.expected_enrollment(d.added_at))
                    {
                        Some(rec) => Ok(rec),
                        None => Err(e
                            .revoked_record(&device_text)
                            .filter(|d| self.expected_enrollment(d.added_at))),
                    }
                };
                let rec = match found {
                    Ok(rec) => rec,
                    // Removed at the Mac: told so on an authenticated channel.
                    Err(Some(revoked)) => return self.tell_unpaired(&m1, rx, revoked).await,
                    Err(None) => return self.refuse("this device is not paired").await,
                };
                let key = parse_pub(&rec.sign_key)?;
                let channel = self.handshake(&m1, &mut rx, HostCheck::Key(&key)).await?;
                let id = channel.channel_id;
                let channel = Arc::new(Mutex::new(channel));
                // Checked again: the device may have been revoked during the handshake, or
                // be one whose pairing is still being answered.
                let name = {
                    let mut e = lock(&self.ctx.engine);
                    match e.active_device(&device_text) {
                        // The same enrollment: not one made after a revocation meanwhile.
                        Some(d)
                            if d.sign_key == rec.sign_key
                                && d.added_at == rec.added_at
                                && !self.ctx.pairing.is_staged(&device_text)
                                && Instant::now() <= self.deadline =>
                        {
                            if let Some(register) = self.register.take() {
                                register(&device_text);
                            }
                            // Kept from now on, so a revocation ends it too.
                            let membership = self.ctx.channels.add(
                                id,
                                Enrollment {
                                    device: &device_text,
                                    sign_key: &d.sign_key,
                                    added_at: d.added_at,
                                },
                                channel.clone(),
                            );
                            e.device_seen(&device_text);
                            Some((d.name, d.added_at, membership))
                        }
                        _ => None,
                    }
                };
                let Some((name, enrolled_at, membership)) = name else {
                    // Revoked at the Mac during the handshake: told so on this channel.
                    let revoked = lock(&self.ctx.engine)
                        .revoked_record(&device_text)
                        .filter(|d| d.sign_key == rec.sign_key && d.added_at == rec.added_at);
                    if let Some(revoked) = revoked {
                        return self.say_unpaired(channel, rx, revoked).await;
                    }
                    return self.refuse("this device is not paired").await;
                };
                tracing::info!(device = name, "device connected");
                let client = Client::device(name, device_text, enrolled_at);
                let (release, released) = oneshot::channel();
                let link = Link {
                    rx,
                    out: self.out.clone(),
                    _release: Some(release),
                    moved: self.moved.clone(),
                };
                let member = Member {
                    membership,
                    engine: self.ctx.engine.clone(),
                    engine_channel: None,
                    detached_at: None,
                };
                let io = ChannelIo::new(channel, link, Some(member));
                let engine = self.ctx.engine.clone();
                tokio::spawn(async move {
                    match serve_client(engine, client, io).await {
                        Ok(()) => tracing::debug!("a device channel ended"),
                        Err(e) => {
                            tracing::debug!(error = %format!("{e:#}"), "a device channel ended");
                        }
                    }
                });
                // Until the channel lets this connection go (it ended, broke, or the channel
                // moved to another).
                let _ = released.await;
                Ok(())
            }
            Mode::Pairing => {
                // An internet attempt uses the ticket its offer reserved.
                let reserved = match &self.expect {
                    Some(Expect::Pairing {
                        ticket,
                        attempt,
                        sign_key,
                        box_key,
                    }) => Some((*ticket, *attempt, sign_key.clone(), box_key.clone())),
                    _ => None,
                };
                let ticket = match &reserved {
                    Some((ticket, ..)) => *ticket,
                    None => match self.ctx.pairing.open_ticket() {
                        Some((ticket, _)) => ticket,
                        None => return self.refuse("no pairing is waiting; run denrei pair").await,
                    },
                };
                let channel = self
                    .handshake(&m1, &mut rx, HostCheck::Ticket(&ticket))
                    .await
                    .context("the pairing handshake failed (wrong ticket?)")?;
                if Instant::now() > self.deadline {
                    bail!("the handshake took too long");
                }
                // Knowledge of the ticket is proven: from here on it is used up, however the
                // pairing ends, even if this task is dropped when the connection fails.
                let claimed = match &reserved {
                    Some((_, attempt, sign_key, _)) => {
                        self.ctx.pairing.claim_reserved(&ticket, *attempt, sign_key)
                    }
                    None => self.ctx.pairing.claim(&ticket),
                };
                let Some(events) = claimed else {
                    return self.refuse("another device is pairing").await;
                };
                let keys = reserved.map(|(_, _, sign_key, box_key)| (sign_key, box_key));
                let mut claim = Claim {
                    pairing: self.ctx.pairing.clone(),
                    ticket,
                    events,
                    outcome: None,
                };
                let result = self
                    .pairing(channel, rx, device_id, &ticket, keys, &claim.events)
                    .await;
                claim.outcome = Some(match &result {
                    Ok(name) => (true, Text::paired(name)),
                    Err(e) => (false, error_text(e)),
                });
                result.map(|_| ())
            }
        }
    }

    /// Answers R1 and checks R3, by the handshake deadline, then moves the channel to this
    /// connection (docs/spec/06-security.md#channel-resumption). `None` once the channel
    /// has let the connection go again; `Some` gives the input back after a refusal that
    /// leaves the connection open, for a new channel.
    async fn resume(
        &mut self,
        r1: &[u8],
        mut rx: mpsc::Receiver<Vec<u8>>,
    ) -> anyhow::Result<Option<mpsc::Receiver<Vec<u8>>>> {
        let (device_id, channel_id) = match HostResume::peek(r1) {
            Ok(v) => v,
            Err(ProtoError::Version(v)) => {
                self.send(abort(&format!("unsupported resumption version {v}")))
                    .await?;
                return Ok(Some(rx));
            }
            Err(_) => return self.refuse("malformed resumption").await,
        };
        match &self.expect {
            None => {}
            Some(Expect::Device { id, .. }) if *id == device_id => {}
            _ => {
                return self
                    .refuse("this connection was offered for another device")
                    .await;
            }
        }
        let device_text = encode_id(&device_id);
        let mut n_h = [0u8; 32];
        rand_core::RngCore::fill_bytes(&mut OsRng, &mut n_h);
        // Only for the device's current enrollment: a channel of an earlier one ends here.
        let answered = {
            let e = lock(&self.ctx.engine);
            e.active_device(&device_text)
                .filter(|d| {
                    !self.ctx.pairing.is_staged(&device_text)
                        && self.expected_enrollment(d.added_at)
                })
                .and_then(|d| {
                    let enrollment = Enrollment {
                        device: &device_text,
                        sign_key: &d.sign_key,
                        added_at: d.added_at,
                    };
                    self.ctx.channels.answer(&channel_id, enrollment)
                })
        }
        .and_then(|(channel, generation)| {
            let r = HostResume::respond(&lock_channel(&channel), r1, n_h).ok()?;
            Some((channel, generation, r))
        });
        let Some((channel, generation, (resumption, r2))) = answered else {
            self.send(abort("unknown channel")).await?;
            return Ok(Some(rx));
        };
        self.send(r2).await?;
        let r3 = timeout_at(self.deadline, rx.recv())
            .await
            .context("no resumption reply")?
            .context("peer left")?;
        if Instant::now() > self.deadline {
            bail!("the resumption took too long");
        }
        let finished = resumption.finish(&lock_channel(&channel), &r3);
        drop(channel);
        let (next, r4) = match finished {
            Ok(v) => v,
            Err(ProtoError::ResumePoint) => {
                self.ctx.channels.end(&channel_id);
                return self.refuse("the device asks for records never sent").await;
            }
            Err(_) => return self.refuse("resumption failed").await,
        };
        self.unauthenticated = None;
        let (release, released) = oneshot::channel();
        // The channel's task writes R4 when it makes the move, having let the old transport
        // go: from R4 on, the device uses only this one.
        let attach = Attach {
            rx,
            out: self.out.clone(),
            release,
            moved: self.moved.clone(),
            deadline: self.deadline,
            next,
            r4,
            generation: 0,
        };
        // As for a new channel: a revocation either comes first, and the resumption is
        // refused, or finds the channel on this connection.
        let committed = {
            let mut e = lock(&self.ctx.engine);
            match e.active_device(&device_text) {
                Some(d)
                    if !self.ctx.pairing.is_staged(&device_text)
                        && Instant::now() <= self.deadline =>
                {
                    let enrollment = Enrollment {
                        device: &device_text,
                        sign_key: &d.sign_key,
                        added_at: d.added_at,
                    };
                    let ok = self
                        .ctx
                        .channels
                        .commit(&channel_id, generation, enrollment, attach)
                        .is_ok();
                    if ok {
                        if let Some(register) = self.register.take() {
                            register(&device_text);
                        }
                        e.device_seen(&device_text);
                    }
                    ok
                }
                _ => false,
            }
        };
        if !committed {
            return self.refuse("the channel can't be resumed").await;
        }
        tracing::info!(device = device_text, "device channel resumed");
        let _ = released.await;
        Ok(None)
    }

    /// A device whose latest enrollment was revoked: the device handshake with its key, then
    /// `unpaired` naming that enrollment as the only message. The device can trust it, as it
    /// can't trust a cleartext refusal, and removes the host. Its `unpaired.ack` drops the
    /// notice still to be pushed to it.
    async fn tell_unpaired(
        &mut self,
        m1: &[u8],
        mut rx: mpsc::Receiver<Vec<u8>>,
        rec: DeviceRec,
    ) -> anyhow::Result<()> {
        let key = parse_pub(&rec.sign_key)?;
        let channel = self.handshake(m1, &mut rx, HostCheck::Key(&key)).await?;
        self.say_unpaired(Arc::new(Mutex::new(channel)), rx, rec)
            .await
    }

    /// Sends `unpaired` for the revoked `rec` as the first message on an authenticated
    /// channel, and waits a moment for the device's `unpaired.ack`, which ends the notice.
    async fn say_unpaired(
        &mut self,
        channel: Arc<Mutex<Channel>>,
        rx: mpsc::Receiver<Vec<u8>>,
        rec: DeviceRec,
    ) -> anyhow::Result<()> {
        let link = Link {
            rx,
            out: self.out.clone(),
            _release: None,
            moved: self.moved.clone(),
        };
        let mut io = ChannelIo::new(channel, link, None);
        let enrollment = rec.added_at;
        io.send_json(&ServerMessage::Unpaired { enrollment })
            .await?;
        // A `hello` may come first; anything else ends the wait.
        let acked = timeout(UNPAIRED_ACK_WAIT, async {
            loop {
                let Ok(Some(text)) = io.recv().await else {
                    return false;
                };
                match serde_json::from_str::<denrei_proto::ClientMessage>(&text) {
                    Ok(denrei_proto::ClientMessage::UnpairedAck { enrollment: e }) => {
                        return e == enrollment;
                    }
                    Ok(denrei_proto::ClientMessage::Hello(_)) => {}
                    _ => return false,
                }
            }
        })
        .await
        .unwrap_or(false);
        if acked {
            lock(&self.ctx.engine).drop_unpair_notice(&rec.id, enrollment);
        }
        tracing::info!(
            device = rec.name,
            acked,
            "told a removed device that it was removed"
        );
        Ok(())
    }

    /// Answers M1 and checks M3, by the handshake deadline.
    async fn handshake(
        &mut self,
        m1: &[u8],
        rx: &mut mpsc::Receiver<Vec<u8>>,
        check: HostCheck<'_>,
    ) -> anyhow::Result<Channel> {
        let (hs, m2) =
            HostHandshake::respond(&self.ctx.keys.sign, m1, Ephemeral::random(&mut OsRng))?;
        self.send(m2).await?;
        let m3 = timeout_at(self.deadline, rx.recv())
            .await
            .context("no handshake reply")?
            .context("peer left")?;
        // A reply that was already queued when the deadline passed is late all the same.
        if Instant::now() > self.deadline {
            bail!("the handshake took too long");
        }
        match hs.finish(&m3, check) {
            Ok(c) => {
                // Authenticated: no longer counts against the unauthenticated limit.
                self.unauthenticated = None;
                Ok(c)
            }
            Err(_) => self.refuse("handshake failed").await,
        }
    }

    /// The pairing exchange on a channel made with the ticket. Returns the new device's name;
    /// the device has been answered either way. `keys`, the signing and box keys of a
    /// `pair.offer`, are the ones the request must carry.
    async fn pairing(
        &self,
        channel: Channel,
        rx: mpsc::Receiver<Vec<u8>>,
        device_id: Id,
        ticket: &[u8; 32],
        keys: Option<(Vec<u8>, Vec<u8>)>,
        events: &mpsc::Sender<PairEvent>,
    ) -> anyhow::Result<String> {
        let link = Link {
            rx,
            out: self.out.clone(),
            _release: None,
            moved: self.moved.clone(),
        };
        let mut io = ChannelIo::new(Arc::new(Mutex::new(channel)), link, None);
        let mut result = self
            .pair_inner(&mut io, device_id, ticket, keys, events)
            .await;
        // The answer is made in the same critical section that checks the enrollment still
        // stands: a device revoked meanwhile doesn't get the discovery key.
        // Without the discovery key the device couldn't find the host: no `ok` without it.
        let mut host = None;
        if let Ok(en) = &result {
            // Made with the engine locked, and released before a failure replaces `result`:
            // dropping the enrollment takes the engine lock to undo it.
            let made = {
                let mut e = lock(&self.ctx.engine);
                if e.active_device(&en.rec.id)
                    .is_some_and(|d| d.sign_key == en.rec.sign_key && d.added_at == en.rec.added_at)
                {
                    e.discovery()
                        .context("cannot read the discovery key")
                        .map(|(k, epoch)| {
                            // The Mac app's address for it, when there is a binding. The
                            // device's own are kept once the answer is written.
                            let now = crate::util::now_secs();
                            PairedHost {
                                id: self.ctx.keys.id_text(),
                                name: e.host_name().to_owned(),
                                box_key: b64(&self.ctx.keys.box_public()),
                                discovery_key: Some(b64(&k)),
                                discovery_epoch: Some(epoch),
                                push: e.host_address_for(&en.rec.id, now),
                                enrollment: Some(en.rec.added_at),
                            }
                        })
                } else {
                    Err(anyhow::anyhow!(Text::revoked_meanwhile()))
                }
            };
            match made {
                Ok(h) => host = Some(h),
                Err(err) => result = Err(err),
            }
        }
        let failure = result.as_ref().err().map(error_text);
        let response = PairResponse {
            t: "paired".into(),
            ok: result.is_ok(),
            host,
            code: result
                .as_ref()
                .err()
                .and_then(|e| e.downcast_ref::<PairRefusal>())
                .map(|r| r.code.to_owned()),
            message: failure.as_ref().map(|t| t.english().to_owned()),
            detail: failure.as_ref().and_then(|t| t.detail().cloned()),
            rev: Some(denrei_proto::REVISION),
            min_rev: Some(denrei_proto::MIN_REVISION),
        };
        let enrolled = match result {
            Ok(en) => en,
            Err(e) => {
                let _ = io.send_json(&response).await;
                return Err(e);
            }
        };
        let name = enrolled.rec.name.clone();
        // Confirmed by the writer right after the answer is written. If it isn't written in
        // time, or at all, dropping `enrolled` takes the enrollment back, and the answer is
        // never written later.
        let channels = self.ctx.channels.clone();
        let confirm = move || {
            let mut en = enrolled;
            // Channels of the enrollment this one replaces end.
            channels.end_device(&en.rec.id);
            en.confirmed = true;
        };
        let written = io
            .send_final(
                &response,
                Instant::now() + PAIR_ANSWER_TIMEOUT,
                Box::new(confirm),
            )
            .await?;
        written
            .await
            .map_err(|_| anyhow::anyhow!("the pairing answer could not be written"))?;
        Ok(name)
    }

    /// Checks the device's request, asks the user, and adds the device.
    async fn pair_inner(
        &self,
        io: &mut ChannelIo,
        device_id: Id,
        ticket: &[u8; 32],
        keys: Option<(Vec<u8>, Vec<u8>)>,
        events: &mpsc::Sender<PairEvent>,
    ) -> anyhow::Result<Enrolled> {
        let first = timeout(PAIR_REQUEST_TIMEOUT, io.recv())
            .await
            .context("no pair request")??
            .ok_or_else(|| anyhow::Error::new(Text::device_left()))?;
        let req: PairRequest = serde_json::from_str(&first).context("bad pair request")?;
        anyhow::ensure!(req.t == "pair", "expected a pair request");
        // An app of revisions this daemon doesn't speak is told so before the words.
        let revisions = denrei_proto::Revisions {
            rev: req.rev,
            min_rev: req.min_rev,
        };
        match denrei_proto::revision::fit(denrei_proto::Revisions::ours(), revisions) {
            denrei_proto::Fit::Speaks(_) => {}
            fit => {
                let message = if fit == denrei_proto::Fit::PeerTooOld {
                    Text::app_too_old()
                } else {
                    Text::mac_too_old()
                };
                return Err(PairRefusal {
                    code: denrei_proto::CODE_OUTDATED,
                    message,
                }
                .into());
            }
        }
        let name = check_device_name(&req.name)?;
        let model: String = req
            .model
            .chars()
            .filter(|c| !c.is_control())
            .take(64)
            .collect();
        let sign_key = unb64(&req.sign_key)?;
        let key = parse_pub(&sign_key)?;
        anyhow::ensure!(
            id_of(&key) == device_id,
            "the signing key does not match the device id"
        );
        verify_pairing_proof(&device_id, &key, &io.th3(), &unb64(&req.proof)?)
            .context("bad proof of possession")?;
        let box_key = unb64(&req.box_key)?;
        denrei_proto::ids::check_key_pair(&sign_key, &box_key).context("bad box key")?;
        if let Some((offered_sign, offered_box)) = &keys {
            anyhow::ensure!(
                *offered_sign == sign_key && *offered_box == box_key,
                "the keys differ from the pairing offer's"
            );
        }

        // Both confirmations within 5 minutes of the request.
        let deadline = Instant::now() + DECISION_TIMEOUT;
        let words = fingerprint::words(&io.th3()).map(str::to_owned);
        // The device shows the host's name with the words, before its user confirms.
        let host_name = lock(&self.ctx.engine).host_name().to_owned();
        io.send_json(&PairHostName::new(&host_name)).await?;
        let (reply, mut decision) = tokio::sync::watch::channel(None);
        events
            .send(PairEvent::Candidate {
                name: name.clone(),
                model: model.clone(),
                words,
                reply,
            })
            .await
            .map_err(|_| anyhow::anyhow!(Text::pair_gone()))?;
        wait_for_both(io, &mut decision, events, deadline).await?;
        let mut rec = DeviceRec {
            id: encode_id(&device_id),
            name,
            model,
            sign_key,
            box_key,
            added_at: now_ms(),
            revoked_at: None,
            last_seen_at: None,
        };
        // One enrollment at a time, until it is confirmed or taken back.
        let enrolling = self.ctx.pairing.enrolling().await;
        // Waiting for the turn may have taken a while: a cancel at the Mac, or the deadline,
        // meanwhile still ends it.
        if *decision.borrow() != Some(true) || decision.has_changed().is_err() {
            return Err(PairRefusal {
                code: CODE_CANCELLED,
                message: Text::not_confirmed_at_mac(),
            }
            .into());
        }
        if Instant::now() >= deadline {
            return Err(PairRefusal {
                code: CODE_EXPIRED,
                message: Text::pairing_timed_out(),
            }
            .into());
        }
        // Not usable for a device connection until the answer is written.
        let staged = self.ctx.pairing.stage(&rec.id);
        // Atomic with the ticket check: a newer `denrei pair` can't slip in between.
        let previous = self
            .ctx
            .pairing
            .enroll(ticket, || lock(&self.ctx.engine).enroll_device(&mut rec))?;
        Ok(Enrolled {
            engine: self.ctx.engine.clone(),
            rec,
            previous,
            confirmed: false,
            _staged: staged,
            _enrolling: enrolling,
        })
    }
}

/// A device added by pairing, with the record it replaced. Holds the enrollment turn until
/// the device has its answer; taken back when dropped unconfirmed.
struct Enrolled {
    engine: SharedEngine,
    rec: DeviceRec,
    previous: Option<DeviceRec>,
    confirmed: bool,
    _staged: crate::pairing::Staged,
    _enrolling: tokio::sync::OwnedMutexGuard<()>,
}

impl Drop for Enrolled {
    fn drop(&mut self) {
        let mut e = lock(&self.engine);
        if self.confirmed {
            // The device gives its push addresses over its channels once it has the answer.
            e.confirm_enrollment(&self.rec, crate::util::now_secs());
        } else {
            e.abandon_enrollment(&self.rec, self.previous.take());
        }
    }
}

/// The reason of the abort that refuses an `m1` of handshake version `v`: which side to
/// update (docs/spec/05-protocol.md#versions-and-compatibility). The app reads these two
/// forms.
fn handshake_version_refusal(v: u8) -> String {
    if v > denrei_proto::handshake::VERSION {
        format!("handshake version {v} is newer than this Mac's denrei; update denrei for Mac")
    } else {
        format!("handshake version {v} is too old for this Mac; update denrei on the device")
    }
}

/// What a pairing error says: its whole English, with the detail of the text it is, when it
/// is one of denrei's and nothing was added to it.
fn error_text(e: &anyhow::Error) -> Text {
    let english = format!("{e:#}");
    let text = e
        .downcast_ref::<PairRefusal>()
        .map(|r| &r.message)
        .or_else(|| e.downcast_ref::<Text>());
    match text {
        Some(t) if t.english() == english => t.clone(),
        _ => Text::plain(english),
    }
}

/// A pairing that failed for a reason the device is told by its `code`.
#[derive(Debug)]
struct PairRefusal {
    code: &'static str,
    message: Text,
}

impl std::fmt::Display for PairRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message.english())
    }
}

impl std::error::Error for PairRefusal {}

/// The device's cancel: a plain one, or one because the two sides speak no revision in
/// common, which says at the Mac which side to update
/// (docs/spec/05-protocol.md#when-the-two-dont-fit).
fn device_cancel(c: &PairConfirm) -> PairRefusal {
    let (code, message) = c.cancel_text();
    PairRefusal { code, message }
}

/// Waits until both the Mac (`decision`) and the device (a `pair.confirm` on the channel)
/// have confirmed the words, in either order. Either one's cancel, the device leaving, the
/// Mac's `denrei pair` going away, or `deadline` ends the attempt first. A Mac that
/// confirmed may still cancel while the device hasn't.
async fn wait_for_both(
    io: &mut ChannelIo,
    decision: &mut watch::Receiver<Option<bool>>,
    events: &mpsc::Sender<PairEvent>,
    deadline: Instant,
) -> anyhow::Result<()> {
    let cancelled = || PairRefusal {
        code: CODE_CANCELLED,
        message: Text::not_confirmed_at_mac(),
    };
    let expired = || PairRefusal {
        code: CODE_EXPIRED,
        message: Text::pairing_timed_out(),
    };
    let mut device = false;
    loop {
        let mac = *decision.borrow_and_update();
        match mac {
            Some(false) => return Err(cancelled().into()),
            Some(true) if device => {
                // A confirmation that came with the deadline, or a cancel from the device
                // already waiting behind its confirmation, ends it all the same.
                if Instant::now() >= deadline {
                    return Err(expired().into());
                }
                if let Ok(msg) = timeout(Duration::ZERO, io.recv()).await {
                    let Some(text) = msg? else {
                        bail!(Text::device_left())
                    };
                    return Err(match serde_json::from_str::<PairConfirm>(&text) {
                        Ok(c) if c.t == "pair.confirm" && !c.ok => device_cancel(&c).into(),
                        _ => anyhow::Error::new(Text::bad_confirmation()),
                    });
                }
                return Ok(());
            }
            _ => {}
        }
        tokio::select! {
            changed = decision.changed() => {
                // The waiting `denrei pair` went away: as a cancel at the Mac.
                if changed.is_err() {
                    return Err(cancelled().into());
                }
            }
            () = events.closed() => return Err(cancelled().into()),
            msg = io.recv() => {
                let Some(text) = msg? else { bail!(Text::device_left()) };
                match serde_json::from_str::<PairConfirm>(&text) {
                    Ok(c) if c.t == "pair.confirm" && c.ok => device = true,
                    Ok(c) if c.t == "pair.confirm" => return Err(device_cancel(&c).into()),
                    _ => bail!(Text::bad_confirmation()),
                }
            }
            () = tokio::time::sleep_until(deadline) => return Err(expired().into()),
        }
    }
}

/// A claimed pairing ticket. However the pairing ends, even by its task being dropped, the
/// waiting `denrei pair` learns the outcome and the ticket closes.
struct Claim {
    pairing: Pairing,
    ticket: [u8; 32],
    events: mpsc::Sender<PairEvent>,
    outcome: Option<(bool, Text)>,
}

impl Drop for Claim {
    fn drop(&mut self) {
        let (ok, message) = self
            .outcome
            .take()
            .unwrap_or_else(|| (false, Text::device_gone()));
        // `denrei pair` reads its events promptly; a full queue means it is gone.
        let _ = self.events.try_send(PairEvent::Done { ok, message });
        self.pairing.close(&self.ticket);
    }
}

/// An outbound message too large for one record (an inbound one ends the channel instead).
#[derive(Debug)]
struct TooLarge;

impl std::fmt::Display for TooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the message is too large for one record")
    }
}

impl std::error::Error for TooLarge {}

fn lock_channel(channel: &Mutex<Channel>) -> MutexGuard<'_, Channel> {
    channel.lock().unwrap_or_else(|e| e.into_inner())
}

/// The transport a channel uses now.
struct Link {
    rx: mpsc::Receiver<Vec<u8>>,
    out: mpsc::Sender<Out>,
    /// Dropped when the channel lets the transport go: the connection's task then ends.
    _release: Option<oneshot::Sender<()>>,
    /// Set when a resumption moves the channel on: nothing more is written to this one.
    moved: Moved,
}

/// What a device channel needs to outlive its transport.
struct Member {
    membership: Membership,
    engine: SharedEngine,
    /// The engine's number for the channel, once the application protocol has one.
    engine_channel: Option<u64>,
    /// Since when it has had no transport.
    detached_at: Option<Instant>,
}

/// What happened while waiting.
enum Step {
    /// Something was done; look again.
    Progress,
    /// The channel is over: its transport ended and it can't be resumed (a pairing channel),
    /// or it wasn't resumed in time.
    Over,
}

/// The application protocol over one encrypted channel. A device channel outlives its
/// transport: a resumption hands it another (docs/spec/06-security.md#channel-resumption).
pub struct ChannelIo {
    channel: Arc<Mutex<Channel>>,
    link: Option<Link>,
    member: Option<Member>,
    /// Frames for the transport, in order, not yet handed to it.
    backlog: VecDeque<Out>,
    /// Messages received and not yet returned by `recv`: the channel's, not the transport's.
    inbox: VecDeque<String>,
    inbox_bytes: usize,
    /// Messages received and not yet acknowledged, and their size.
    unacked: u64,
    unacked_bytes: usize,
    /// When an ack-only record is due, if any.
    ack_due: Option<Instant>,
    /// When something was last handed to the transport, for the keepalive.
    last_sent: Instant,
    /// Run once the peer acknowledges the record with that seq.
    on_ack: BTreeMap<u64, Box<dyn FnOnce() + Send>>,
    /// Counts the resumptions, for the application protocol.
    resumed: watch::Sender<u64>,
}

impl ChannelIo {
    fn new(channel: Arc<Mutex<Channel>>, link: Link, member: Option<Member>) -> Self {
        Self {
            channel,
            link: Some(link),
            member,
            backlog: VecDeque::new(),
            inbox: VecDeque::new(),
            inbox_bytes: 0,
            unacked: 0,
            unacked_bytes: 0,
            ack_due: None,
            last_sent: Instant::now(),
            on_ack: BTreeMap::new(),
            resumed: watch::Sender::new(0),
        }
    }

    fn channel(&self) -> MutexGuard<'_, Channel> {
        lock_channel(&self.channel)
    }

    fn th3(&self) -> [u8; 32] {
        self.channel().th3
    }

    async fn send_json<T: serde::Serialize>(&mut self, msg: &T) -> anyhow::Result<()> {
        self.send_sealed(msg, Out::Frame, None).await
    }

    /// Sends `msg` as an [`Out::Commit`]. The receiver resolves once it was written and
    /// `then` ran; it fails if it wasn't written by `deadline`.
    async fn send_final<T: serde::Serialize>(
        &mut self,
        msg: &T,
        deadline: Instant,
        then: Box<dyn FnOnce() + Send>,
    ) -> anyhow::Result<oneshot::Receiver<()>> {
        let (done, written) = oneshot::channel();
        self.send_sealed(
            msg,
            |frame| Out::Commit {
                frame,
                deadline,
                then,
                done,
            },
            None,
        )
        .await?;
        Ok(written)
    }

    /// Seals `msg` once the window has room, and returns once its record was handed to the
    /// transport, or kept while there is none. `on_ack` runs when the peer acknowledges it.
    async fn send_sealed<T: serde::Serialize>(
        &mut self,
        msg: &T,
        wrap: impl FnOnce(Vec<u8>) -> Out,
        on_ack: Option<Box<dyn FnOnce() + Send>>,
    ) -> anyhow::Result<()> {
        let bytes = serde_json::to_vec(msg)?;
        if bytes.len() > denrei_proto::handshake::MAX_RECORD_PLAINTEXT {
            return Err(TooLarge.into());
        }
        // Input keeps being taken in meanwhile (acknowledgements, mostly), so a long run of
        // sends doesn't leave the transport's input waiting.
        self.drain()?;
        while !self.channel().fits(bytes.len()) {
            if let Step::Over = self.step().await? {
                bail!(Text::device_left());
            }
        }
        let (seq, record) = {
            let mut c = self.channel();
            (c.next_seq(), c.seal(&bytes)?)
        };
        if let Some(then) = on_ack {
            self.on_ack.insert(seq, then);
        }
        // Every record carries the current ack.
        self.unacked = 0;
        self.unacked_bytes = 0;
        self.ack_due = None;
        if self.link.is_some() {
            self.backlog.push_back(wrap(record));
        }
        // Without a transport the record waits among the kept ones, for a resumption.
        loop {
            self.pump();
            if self.link.is_none() || self.backlog.is_empty() {
                return Ok(());
            }
            if let Step::Over = self.step().await? {
                bail!(Text::device_left());
            }
        }
    }

    /// Takes up a resumption that has committed, if there is one. Never awaits.
    fn take_up(&mut self) -> anyhow::Result<bool> {
        let Some(m) = &mut self.member else {
            return Ok(false);
        };
        let Ok(a) = m.membership.attach.try_recv() else {
            return Ok(false);
        };
        self.adopt(a)?;
        Ok(true)
    }

    /// Takes in what the transport already holds. Never awaits. A resumption that has
    /// committed comes first: nothing more is read from the transport it replaces.
    fn drain(&mut self) -> anyhow::Result<()> {
        loop {
            if self.take_up()? {
                continue;
            }
            let Some(link) = &mut self.link else { break };
            match link.rx.try_recv() {
                Ok(record) => self.accept(&record)?,
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => self.detach(),
            }
        }
        Ok(())
    }

    /// Hands queued frames to the transport while it has room. Never awaits.
    fn pump(&mut self) {
        while !self.backlog.is_empty() {
            let Some(link) = &self.link else { return };
            let closed = match link.out.try_reserve() {
                Ok(permit) => {
                    let out = self.backlog.pop_front().expect("not empty");
                    permit.send(out);
                    self.last_sent = Instant::now();
                    false
                }
                Err(mpsc::error::TrySendError::Full(())) => return,
                Err(mpsc::error::TrySendError::Closed(())) => true,
            };
            if closed {
                self.detach();
            }
        }
    }

    /// Opens a record: an application message goes to the inbox, an ack-only record only
    /// updates the channel. One that can't be authenticated, or a gap, closes the
    /// transport (the channel is resumed on another); any other error ends the channel.
    /// Never awaits.
    fn accept(&mut self, record: &[u8]) -> anyhow::Result<()> {
        let opened = self.channel().open(record);
        let pt = match opened {
            Ok(Some(pt)) => pt,
            Ok(None) => return Ok(()), // a duplicate
            Err(e) if e.closes_transport() => {
                tracing::debug!(error = %e, "a record that closes the transport");
                self.detach();
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        };
        let acked = self.channel().peer_ack();
        while let Some(entry) = self.on_ack.first_entry() {
            if *entry.key() >= acked {
                break;
            }
            entry.remove()();
        }
        if pt.is_empty() {
            return Ok(());
        }
        self.inbox_bytes += pt.len();
        if self.inbox_bytes > WINDOW {
            bail!("the device sends faster than it is served");
        }
        self.inbox
            .push_back(String::from_utf8(pt).context("message is not UTF-8")?);
        self.unacked += 1;
        self.unacked_bytes += record.len();
        if self.unacked >= ACK_EVERY || self.unacked_bytes >= ACK_BYTES {
            self.ack_now()?;
        } else if self.ack_due.is_none() {
            self.ack_due = Some(Instant::now() + ACK_DELAY);
        }
        Ok(())
    }

    /// Queues an ack-only record (or a keepalive). One the peer leaves unacknowledged too
    /// long closes the transport.
    fn ack_now(&mut self) -> anyhow::Result<()> {
        if self.link.is_none() {
            self.ack_due = None;
            return Ok(());
        }
        let sealed = self.channel().seal(b"");
        match sealed {
            Ok(ack) => {
                self.backlog.push_back(Out::Frame(ack));
                self.unacked = 0;
                self.unacked_bytes = 0;
                self.ack_due = None;
                self.last_sent = Instant::now();
                self.pump();
                Ok(())
            }
            Err(ProtoError::Stalled) => {
                tracing::debug!("the device doesn't acknowledge; closing its transport");
                self.detach();
                Ok(())
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Lets the transport go. A device channel is kept for a resumption; a pairing channel
    /// is over.
    fn detach(&mut self) {
        if self.link.take().is_none() {
            return;
        }
        self.lost();
    }

    /// A resumption taken up after its deadline: the device gave its transport up (and the
    /// old one, once it sent `r3`), so both are let go, and the channel waits for another
    /// resumption, with the window it had.
    fn too_late(&mut self, a: Attach) -> anyhow::Result<()> {
        tracing::debug!("a resumption was taken up too late");
        let generation = a.generation;
        drop(a);
        let since = match &self.member {
            Some(m) => {
                let had = self.link.is_some();
                match m
                    .membership
                    .channels
                    .late(&m.membership.id, generation, had)
                {
                    None => bail!("the channel was ended"),
                    // A later resumption is on its way, and is taken next.
                    Some(Late::Superseded) => return Ok(()),
                    Some(Late::Waiting(since)) => since,
                }
            }
            None => Instant::now(),
        };
        if let Some(old) = self.link.take() {
            old.moved.set();
        }
        self.backlog.clear();
        self.ack_due = None;
        if let Some(m) = &mut self.member {
            m.detached_at = Some(since);
            if let Some(c) = m.engine_channel {
                lock(&m.engine).channel_attached(c, false);
            }
        }
        Ok(())
    }

    /// The channel has no transport now: it waits for a resumption.
    fn lost(&mut self) {
        // Every record in it is kept, and sent again on a resumption.
        self.backlog.clear();
        self.ack_due = None;
        if let Some(m) = &mut self.member
            // Not when a resumption has a new transport on its way already.
            && m.membership.channels.detached(&m.membership.id)
        {
            m.detached_at = Some(Instant::now());
            if let Some(c) = m.engine_channel {
                lock(&m.engine).channel_attached(c, false);
            }
            tracing::debug!("a device channel lost its transport");
        }
    }

    /// Moves to the transport a resumption hands over: lets the transport the channel had
    /// go (nothing more is read from it or written to it), then queues `r4` and, after it,
    /// the records the device is missing, byte for byte. Never awaits, so nothing comes in
    /// between.
    fn adopt(&mut self, a: Attach) -> anyhow::Result<()> {
        if Instant::now() > a.deadline {
            return self.too_late(a);
        }
        if let Some(m) = &self.member {
            match m
                .membership
                .channels
                .attached(&m.membership.id, a.generation)
            {
                None => bail!("the channel was ended"),
                // A later resumption moved the channel on: this transport is let go.
                Some(false) => return Ok(()),
                Some(true) => {}
            }
        }
        if let Some(old) = &self.link {
            // Nothing queued for the old transport is written any more.
            old.moved.set();
        }
        let records = self.channel().resend(a.next)?;
        drop(self.link.take());
        self.backlog.clear();
        self.link = Some(Link {
            rx: a.rx,
            out: a.out,
            _release: Some(a.release),
            moved: a.moved,
        });
        self.backlog.push_back(Out::Frame(a.r4));
        self.backlog.extend(records.into_iter().map(Out::Frame));
        // The device learns this side's ack soon, once its own acknowledgements had a chance
        // to make room for an ack-only record.
        self.ack_due = Some(Instant::now() + ACK_DELAY);
        self.resumed.send_modify(|n| *n += 1);
        let acked = self.channel().peer_ack();
        while let Some(entry) = self.on_ack.first_entry() {
            if *entry.key() >= acked {
                break;
            }
            entry.remove()();
        }
        if let Some(m) = &mut self.member {
            m.detached_at = None;
            if let Some(c) = m.engine_channel {
                lock(&m.engine).channel_attached(c, true);
            }
        }
        self.pump();
        Ok(())
    }

    /// Waits for one thing to happen and handles it: a record from the peer, room on the
    /// transport, a due acknowledgement or keepalive, or a resumption. Fails when the
    /// channel was ended. Cancel-safe: everything it changes, it changes without awaiting.
    async fn step(&mut self) -> anyhow::Result<Step> {
        enum Ev {
            Record(Option<Vec<u8>>),
            Room(Option<mpsc::OwnedPermit<Out>>),
            Due,
            Attach(Option<Attach>),
            Ended,
            Expired,
        }
        if self.take_up()? {
            return Ok(Step::Progress);
        }
        self.pump();
        let ev = {
            let Self {
                link,
                member,
                backlog,
                ack_due,
                last_sent,
                ..
            } = &mut *self;
            match link {
                Some(link) => {
                    let due = ack_due.unwrap_or(*last_sent + KEEPALIVE);
                    let out = link.out.clone();
                    let writable = !backlog.is_empty();
                    let (attach, alive) = match member {
                        Some(m) => (
                            Some(&mut m.membership.attach),
                            Some(&mut m.membership.alive),
                        ),
                        None => (None, None),
                    };
                    let attach = async {
                        match attach {
                            Some(a) => a.recv().await,
                            None => std::future::pending().await,
                        }
                    };
                    let ended = async {
                        match alive {
                            Some(a) => {
                                let _ = a.changed().await;
                            }
                            None => std::future::pending().await,
                        }
                    };
                    // A committed resumption first, so that nothing more is read from or
                    // written to the transport it replaces.
                    tokio::select! {
                        biased;
                        a = attach => Ev::Attach(a),
                        () = ended => Ev::Ended,
                        r = link.rx.recv() => Ev::Record(r),
                        p = out.reserve_owned(), if writable => Ev::Room(p.ok()),
                        () = tokio::time::sleep_until(due) => Ev::Due,
                    }
                }
                None => {
                    let Some(m) = member else {
                        return Ok(Step::Over);
                    };
                    let until = m.detached_at.unwrap_or_else(Instant::now) + RESUME_WINDOW;
                    tokio::select! {
                        a = m.membership.attach.recv() => Ev::Attach(a),
                        _ = m.membership.alive.changed() => Ev::Ended,
                        () = tokio::time::sleep_until(until) => Ev::Expired,
                    }
                }
            }
        };
        match ev {
            Ev::Record(Some(record)) => self.accept(&record)?,
            Ev::Record(None) => self.detach(),
            Ev::Room(Some(permit)) => {
                if let Some(out) = self.backlog.pop_front() {
                    permit.send(out);
                    self.last_sent = Instant::now();
                }
            }
            Ev::Room(None) => self.detach(),
            Ev::Due => self.ack_now()?,
            Ev::Attach(Some(a)) => self.adopt(a)?,
            Ev::Attach(None) | Ev::Ended => bail!("the channel was ended"),
            Ev::Expired => {
                if let Some(m) = &self.member
                    && m.membership.channels.expire(&m.membership.id)
                {
                    tracing::debug!("a device channel wasn't resumed in time");
                    return Ok(Step::Over);
                }
            }
        }
        Ok(Step::Progress)
    }
}

impl ClientIo for ChannelIo {
    fn opened(&mut self, engine_channel: u64) {
        if let Some(m) = &mut self.member {
            m.engine_channel = Some(engine_channel);
        }
    }

    fn resumptions(&self) -> Option<watch::Receiver<u64>> {
        self.member.as_ref().map(|_| self.resumed.subscribe())
    }

    async fn idle(&mut self) -> anyhow::Result<()> {
        while let Step::Progress = self.step().await? {}
        Ok(())
    }

    async fn recv(&mut self) -> anyhow::Result<Option<String>> {
        loop {
            while self.take_up()? {}
            if let Some(msg) = self.inbox.pop_front() {
                self.inbox_bytes -= msg.len();
                return Ok(Some(msg));
            }
            if let Step::Over = self.step().await? {
                return Ok(None);
            }
        }
    }

    async fn send(&mut self, msg: &ServerMessage) -> anyhow::Result<()> {
        match self.send_json(msg).await {
            Err(e) if e.is::<TooLarge>() => match msg {
                // Without it the device can't go on: end the channel, and say why here.
                ServerMessage::Welcome(_)
                | ServerMessage::CaughtUp
                | ServerMessage::Host(_)
                | ServerMessage::UnpairedAck { .. }
                | ServerMessage::Unpaired { .. }
                | ServerMessage::Refused(_) => {
                    bail!("a message the device needs is too large for one record")
                }
                ServerMessage::Result(r) => {
                    tracing::warn!("a command result too large to send was replaced");
                    self.send_json(&ServerMessage::Result(too_large(r))).await
                }
                // The device's cursor moves past it: a stand-in keeps the sequence whole.
                ServerMessage::Event(ev) => {
                    tracing::warn!(
                        kind = ev.body.kind(),
                        "an event too large to send was omitted"
                    );
                    let stand_in = denrei_proto::Event {
                        body: denrei_proto::EventBody::Omitted {
                            original: ev.body.kind(),
                        },
                        ..ev.clone()
                    };
                    self.send_json(&ServerMessage::Event(stand_in)).await
                }
            },
            r => r,
        }
    }

    async fn send_then(
        &mut self,
        msg: &ServerMessage,
        then: Box<dyn FnOnce() + Send>,
    ) -> anyhow::Result<()> {
        // A result too large for one record goes as its stand-in (see `send`).
        let fits = serde_json::to_vec(msg)
            .is_ok_and(|b| b.len() <= denrei_proto::handshake::MAX_RECORD_PLAINTEXT);
        let stand_in;
        let msg = match msg {
            ServerMessage::Result(r) if !fits => {
                tracing::warn!("a command result too large to send was replaced");
                stand_in = ServerMessage::Result(too_large(r));
                &stand_in
            }
            _ => msg,
        };
        self.send_sealed(msg, Out::Frame, Some(then)).await
    }
}

/// The stand-in for a command result too large for one record.
fn too_large(r: &denrei_proto::CommandResult) -> denrei_proto::CommandResult {
    denrei_proto::CommandResult {
        id: r.id.clone(),
        ..denrei_proto::CommandResult::err(&r.command_id, "too_large", Text::result_too_large())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::engine::{HookCall, HookReply};
    use crate::push::tests::{Device, Fixture};
    use denrei_proto::Agent;
    use denrei_proto::handshake::{DeviceAuth, DeviceHandshake, DeviceResume};
    use serde_json::{Value, json};

    const WAIT: Duration = Duration::from_secs(5);

    /// One connection, as the device sees it.
    struct Conn {
        tx: mpsc::Sender<Vec<u8>>,
        rx: mpsc::Receiver<Out>,
    }

    impl Conn {
        fn open(ctx: &Arc<LinkCtx>) -> Self {
            let (in_tx, in_rx) = mpsc::channel(PEER_QUEUE);
            let (out_tx, out_rx) = mpsc::channel(PEER_QUEUE);
            let peer = PeerTask {
                ctx: ctx.clone(),
                out: out_tx,
                moved: Moved::default(),
                deadline: Instant::now() + HANDSHAKE_TIMEOUT,
                unauthenticated: None,
                register: None,
                expect: None,
            };
            tokio::spawn(peer.run(in_rx));
            Self {
                tx: in_tx,
                rx: out_rx,
            }
        }

        async fn send(&self, frame: Vec<u8>) {
            self.tx.send(frame).await.unwrap();
        }

        /// The next frame, or `None` once the daemon closed the connection.
        async fn frame(&mut self) -> Option<Vec<u8>> {
            match timeout(WAIT, self.rx.recv())
                .await
                .expect("a frame in time")?
            {
                Out::Frame(f) => Some(f),
                // Written in full, as a path would.
                Out::Commit {
                    frame, then, done, ..
                } => {
                    then();
                    let _ = done.send(());
                    Some(frame)
                }
            }
        }
    }

    struct Phone {
        d: Device,
        channel: Channel,
        conn: Conn,
    }

    impl Phone {
        async fn connect(ctx: &Arc<LinkCtx>, d: Device) -> Self {
            let mut p = Self::open(ctx, d).await;
            let hello =
                json!({"t": "hello", "app": {"version": "0"}, "clock": crate::util::now_ms()});
            p.send(&hello).await;
            assert_eq!(p.message().await["t"], "welcome");
            p
        }

        /// The device handshake, before `hello`.
        async fn open(ctx: &Arc<LinkCtx>, d: Device) -> Self {
            let mut conn = Conn::open(ctx);
            let (hs, m1) = DeviceHandshake::start(
                Mode::Device,
                *ctx.keys.sign.verifying_key(),
                id_of(d.sign.verifying_key()),
                Ephemeral::random(&mut OsRng),
            );
            conn.send(m1).await;
            let m2 = conn.frame().await.unwrap();
            let (m3, channel) = hs.finish(&m2, DeviceAuth::Key(&d.sign)).unwrap();
            conn.send(m3).await;
            Self { d, channel, conn }
        }

        async fn send(&mut self, msg: &Value) {
            let record = self
                .channel
                .seal(&serde_json::to_vec(msg).unwrap())
                .unwrap();
            self.conn.send(record).await;
        }

        /// The next application message, or `None` once the connection closed.
        async fn try_message(&mut self) -> Option<Value> {
            loop {
                let f = self.conn.frame().await?;
                if let Some(pt) = self.channel.open(&f).unwrap()
                    && !pt.is_empty()
                {
                    return Some(serde_json::from_slice(&pt).unwrap());
                }
            }
        }

        async fn message(&mut self) -> Value {
            self.try_message().await.expect("a message")
        }

        /// Events up to `caught_up`, or up to the session's event `seq`.
        async fn events_until(&mut self, done: impl Fn(&Value) -> bool) -> Vec<i64> {
            let mut seqs = Vec::new();
            loop {
                let m = self.message().await;
                if m["t"] == "event" && m["s"] != "" {
                    seqs.push(m["seq"].as_i64().unwrap());
                }
                if done(&m) {
                    return seqs;
                }
            }
        }

        /// Resumes the channel on a new connection: R1 to R4, then what the device sends
        /// again.
        async fn resume(&mut self, ctx: &Arc<LinkCtx>) -> anyhow::Result<()> {
            let mut conn = Conn::open(ctx);
            let device_id = id_of(self.d.sign.verifying_key());
            let (r, r1) = DeviceResume::start(&self.channel, device_id, [3; 32]);
            conn.send(r1).await;
            let r2 = conn.frame().await.context("closed")?;
            let (r3, next_h, confirm) = r.finish(&self.channel, &r2)?;
            conn.send(r3).await;
            let r4 = conn.frame().await.context("closed")?;
            confirm.check(&self.channel, &r4)?;
            for record in self.channel.resend(next_h)? {
                conn.send(record).await;
            }
            self.conn = conn;
            Ok(())
        }
    }

    fn ctx(fx: &Fixture) -> Arc<LinkCtx> {
        Arc::new(LinkCtx {
            engine: fx.engine.clone(),
            keys: fx.keys.clone(),
            pairing: fx.pairing.clone(),
            channels: Channels::default(),
        })
    }

    fn hook(fx: &Fixture, event: &str, extra: Value) {
        let mut input = json!({"session_id": "s1", "cwd": "/tmp", "prompt_id": "p0",
            "permission_mode": "default"});
        for (k, v) in extra.as_object().unwrap() {
            input[k] = v.clone();
        }
        lock(&fx.engine).hook(HookCall {
            agent: Agent::Claude,
            event: event.into(),
            input,
            diff: None,
            diff_token: None,
            sandbox: None,
            transcript: None,
            turn_gen: None,
            base: None,
            arrival: None,
        });
    }

    /// A tool use in session s1: events for the device.
    fn tool_use(fx: &Fixture, n: u32) {
        let read = json!({"tool_name": "Read", "tool_input": {"file_path": format!("/tmp/{n}")},
            "tool_use_id": format!("t{n}")});
        hook(fx, "PostToolUse", read);
    }

    pub(crate) async fn until(what: &str, f: impl Fn() -> bool) {
        let by = Instant::now() + WAIT;
        while !f() {
            assert!(Instant::now() < by, "waited too long for {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn rc_on(fx: &Fixture, phone: &mut Phone) -> i64 {
        hook(
            fx,
            "UserPromptExpansion",
            json!({"command_name": "denrei:on", "prompt": "/denrei:on"}),
        );
        hook(fx, "UserPromptSubmit", json!({"prompt": "/denrei:on"}));
        tool_use(fx, 0);
        let last = lock(&fx.engine).last_seq("claude:s1");
        let seqs = phone
            .events_until(|m| m["seq"] == last && m["s"] != "")
            .await;
        *seqs.last().unwrap()
    }

    /// A device of revisions the daemon doesn't speak gets `refused` in place of `welcome`,
    /// saying which side is too old, and the Mac app's status names it until one of its
    /// channels is served.
    #[tokio::test]
    async fn a_device_of_revisions_the_daemon_doesnt_speak_is_refused() {
        let fx = Fixture::new().await;
        let ctx = ctx(&fx);
        let mut phone = Phone::open(&ctx, fx.pair("phone")).await;
        // Revision 0: older than any the daemon speaks.
        phone
            .send(
                &json!({"t": "hello", "app": {"version": "0"}, "clock": 0, "rev": 0, "min_rev": 0}),
            )
            .await;
        let refused = phone.message().await;
        assert_eq!(refused["t"], "refused", "{refused}");
        assert_eq!(refused["code"], "outdated");
        assert_eq!(refused["detail"], json!({"code": "app_too_old"}));
        assert_eq!(refused["message"], Text::app_too_old().english());
        assert_eq!(
            (refused["rev"].clone(), refused["min_rev"].clone()),
            (json!(1), json!(1))
        );
        assert_eq!(phone.try_message().await, None, "the channel ends");
        assert_eq!(
            lock(&fx.engine).outdated_devices(),
            vec![("phone".to_owned(), crate::engine::TooOld::Device)]
        );
        // Revision 2 only: newer than the daemon's own.
        let mut phone = Phone::open(&ctx, phone.d).await;
        phone
            .send(
                &json!({"t": "hello", "app": {"version": "9"}, "clock": 0, "rev": 2, "min_rev": 2}),
            )
            .await;
        let refused = phone.message().await;
        assert_eq!(refused["t"], "refused");
        assert_eq!(refused["detail"], json!({"code": "mac_too_old"}));
        assert_eq!(
            lock(&fx.engine).outdated_devices(),
            vec![("phone".to_owned(), crate::engine::TooOld::Mac)]
        );
        // Listed by its current name.
        lock(&fx.engine).rename_device("phone", "renamed").unwrap();
        assert_eq!(
            lock(&fx.engine).outdated_devices(),
            vec![("renamed".to_owned(), crate::engine::TooOld::Mac)]
        );
        // Revision 2 that still speaks 1, and one that says nothing (revision 1), are served
        // in revision 1.
        for hello in [
            json!({"t": "hello", "app": {"version": "9"}, "clock": 0, "rev": 2, "min_rev": 1}),
            json!({"t": "hello", "app": {"version": "0"}, "clock": 0}),
        ] {
            phone = Phone::open(&ctx, phone.d).await;
            phone.send(&hello).await;
            let welcome = phone.message().await;
            assert_eq!(welcome["t"], "welcome");
            assert_eq!(
                (welcome["rev"].clone(), welcome["min_rev"].clone()),
                (json!(1), json!(1))
            );
            assert!(lock(&fx.engine).outdated_devices().is_empty());
        }
    }

    /// Messages of a newer app: a type the daemon doesn't know is ignored, a command it
    /// doesn't know is answered `unsupported`, and one it can't read `bad_request`, both
    /// under the command's ids. Fields it doesn't know are ignored.
    #[tokio::test]
    async fn a_newer_apps_messages_are_ignored_or_answered() {
        let fx = Fixture::new().await;
        let ctx = ctx(&fx);
        let mut phone = Phone::connect(&ctx, fx.pair("phone")).await;
        assert_eq!(phone.message().await["t"], "caught_up");
        phone.send(&json!({"t": "brand.new", "x": 1})).await;
        phone
            .send(
                &json!({"t": "cmd", "id": "1", "command_id": "c1", "sent_at": now_ms(),
                "op": "brand.new", "s": "claude:x"}),
            )
            .await;
        phone
            .send(
                &json!({"t": "cmd", "id": "2", "command_id": "c2", "sent_at": now_ms(),
                "op": "approval.decide", "s": "claude:x", "n": 1, "decision": "allow_forever"}),
            )
            .await;
        phone
            .send(
                &json!({"t": "cmd", "id": "3", "command_id": "c3", "sent_at": now_ms(),
                "op": "session.rc_off", "s": "claude:none", "brand_new": [1]}),
            )
            .await;
        let mut results = Vec::new();
        while results.len() < 3 {
            let m = phone.message().await;
            if m["t"] == "result" {
                results.push(m);
            }
        }
        assert_eq!(results[0]["id"], "1");
        assert_eq!(results[0]["command_id"], "c1");
        assert_eq!(results[0]["code"], "unsupported");
        assert_eq!(results[0]["detail"], json!({"code": "unknown_command"}));
        assert_eq!(results[1]["id"], "2");
        assert_eq!(results[1]["command_id"], "c2");
        assert_eq!(results[1]["code"], "bad_request");
        // Read and run, the unknown field left aside.
        assert_eq!(results[2]["command_id"], "c3");
        assert_eq!(results[2]["code"], "rc_off", "{}", results[2]);
    }

    /// An `m1` of another handshake version is refused with a reason that says which side
    /// to update.
    #[tokio::test]
    async fn an_m1_of_another_version_says_which_side_to_update() {
        let fx = Fixture::new().await;
        let ctx = ctx(&fx);
        let d = fx.pair("phone");
        for (version, reason) in [
            (
                2u8,
                "handshake version 2 is newer than this Mac's denrei; update denrei for Mac",
            ),
            (
                0,
                "handshake version 0 is too old for this Mac; update denrei on the device",
            ),
        ] {
            let mut conn = Conn::open(&ctx);
            let (_, mut m1) = DeviceHandshake::start(
                Mode::Device,
                *ctx.keys.sign.verifying_key(),
                id_of(d.sign.verifying_key()),
                Ephemeral::random(&mut OsRng),
            );
            m1[1] = version;
            conn.send(m1).await;
            let answer = conn.frame().await.unwrap();
            assert_eq!(answer[0], denrei_proto::handshake::MSG_ABORT);
            assert_eq!(std::str::from_utf8(&answer[1..]).unwrap(), reason);
        }
    }

    #[tokio::test]
    async fn a_channel_moves_to_a_new_connection_and_nothing_is_lost() {
        let fx = Fixture::new().await;
        let ctx = ctx(&fx);
        let mut phone = Phone::connect(&ctx, fx.pair("phone")).await;
        assert_eq!(phone.message().await["t"], "caught_up");
        let seen = rc_on(&fx, &mut phone).await;
        // Records the device sent that the daemon never got are sent again too.
        let lost = phone
            .channel
            .seal(br#"{"t":"app.state","foreground":true}"#)
            .unwrap();
        drop(lost);
        // The connection breaks; the channel waits without it, and goes on meanwhile.
        let old = std::mem::replace(&mut phone.conn, Conn::open(&ctx));
        drop(old);
        until("the channel to lose its transport", || {
            ctx.channels.counts() == (1, 1)
        })
        .await;
        for n in 1..=3 {
            tool_use(&fx, n);
        }
        let last = lock(&fx.engine).last_seq("claude:s1");
        phone.resume(&ctx).await.unwrap();
        assert_eq!(ctx.channels.counts(), (1, 0));
        let seqs = phone
            .events_until(|m| m["seq"] == last && m["s"] != "")
            .await;
        let want: Vec<i64> = (seen + 1..=last).collect();
        assert_eq!(seqs, want, "every event once, in order");
        // And the channel goes on.
        tool_use(&fx, 4);
        let last = lock(&fx.engine).last_seq("claude:s1");
        let seqs = phone
            .events_until(|m| m["seq"] == last && m["s"] != "")
            .await;
        assert_eq!(seqs.first(), Some(&(want.last().unwrap() + 1)));
    }

    #[tokio::test]
    async fn a_resumption_while_the_old_connection_lives_takes_the_channel_over() {
        let fx = Fixture::new().await;
        let ctx = ctx(&fx);
        let mut phone = Phone::connect(&ctx, fx.pair("phone")).await;
        assert_eq!(phone.message().await["t"], "caught_up");
        let seen = rc_on(&fx, &mut phone).await;
        let mut old = std::mem::replace(&mut phone.conn, Conn::open(&ctx));
        phone.resume(&ctx).await.unwrap();
        // The old connection is let go.
        while timeout(WAIT, old.rx.recv())
            .await
            .expect("closed in time")
            .is_some()
        {}
        tool_use(&fx, 1);
        let last = lock(&fx.engine).last_seq("claude:s1");
        let seqs = phone
            .events_until(|m| m["seq"] == last && m["s"] != "")
            .await;
        assert_eq!(seqs, vec![seen + 1]);
    }

    /// Two resumptions of one channel at once: the later one takes it, its R4 comes before
    /// anything else on it, and the earlier connection is let go.
    #[tokio::test]
    async fn of_two_resumptions_at_once_the_later_takes_the_channel() {
        let fx = Fixture::new().await;
        let ctx = ctx(&fx);
        let mut phone = Phone::connect(&ctx, fx.pair("phone")).await;
        assert_eq!(phone.message().await["t"], "caught_up");
        let seen = rc_on(&fx, &mut phone).await;
        let device_id = id_of(phone.d.sign.verifying_key());
        let (mut a, mut b) = (Conn::open(&ctx), Conn::open(&ctx));
        let (ra, r1a) = DeviceResume::start(&phone.channel, device_id, [3; 32]);
        let (rb, r1b) = DeviceResume::start(&phone.channel, device_id, [4; 32]);
        a.send(r1a).await;
        let r2a = a.frame().await.unwrap();
        b.send(r1b).await;
        let r2b = b.frame().await.unwrap();
        let (r3a, _, _) = ra.finish(&phone.channel, &r2a).unwrap();
        let (r3b, next_h, confirm) = rb.finish(&phone.channel, &r2b).unwrap();
        a.send(r3a).await;
        b.send(r3b).await;
        let r4 = b.frame().await.unwrap();
        confirm.check(&phone.channel, &r4).unwrap();
        // The earlier one ends, whether or not it got its R4 first.
        while a.frame().await.is_some() {}
        for record in phone.channel.resend(next_h).unwrap() {
            b.send(record).await;
        }
        phone.conn = b;
        assert_eq!(ctx.channels.counts(), (1, 0));
        tool_use(&fx, 1);
        let last = lock(&fx.engine).last_seq("claude:s1");
        let seqs = phone
            .events_until(|m| m["seq"] == last && m["s"] != "")
            .await;
        assert_eq!(seqs, vec![seen + 1]);
    }

    /// The old connection fails while the channel moves: a record that can't be
    /// authenticated, a gap, and its end. None of it ends the channel, which goes on on the
    /// new connection with the records sent again.
    #[tokio::test]
    async fn the_old_connection_failing_during_a_move_leaves_the_channel() {
        let fx = Fixture::new().await;
        let ctx = ctx(&fx);
        let mut phone = Phone::connect(&ctx, fx.pair("phone")).await;
        assert_eq!(phone.message().await["t"], "caught_up");
        let seen = rc_on(&fx, &mut phone).await;
        let device_id = id_of(phone.d.sign.verifying_key());
        let mut new = Conn::open(&ctx);
        let (r, r1) = DeviceResume::start(&phone.channel, device_id, [3; 32]);
        new.send(r1).await;
        let r2 = new.frame().await.unwrap();
        let (r3, next_h, confirm) = r.finish(&phone.channel, &r2).unwrap();
        let state = |fg: bool| format!(r#"{{"t":"app.state","foreground":{fg}}}"#);
        let _skipped = phone.channel.seal(state(true).as_bytes()).unwrap();
        let gap = phone.channel.seal(state(false).as_bytes()).unwrap();
        let mut forged = gap.clone();
        *forged.last_mut().unwrap() ^= 1;
        new.send(r3).await;
        phone.conn.send(forged).await;
        phone.conn.send(gap).await;
        drop(std::mem::replace(&mut phone.conn, new));
        let r4 = phone.conn.frame().await.unwrap();
        confirm.check(&phone.channel, &r4).unwrap();
        let again = phone.channel.resend(next_h).unwrap();
        assert_eq!(again.len(), 2);
        for record in again {
            phone.conn.send(record).await;
        }
        assert_eq!(ctx.channels.counts(), (1, 0));
        tool_use(&fx, 1);
        let last = lock(&fx.engine).last_seq("claude:s1");
        let seqs = phone
            .events_until(|m| m["seq"] == last && m["s"] != "")
            .await;
        assert_eq!(seqs, vec![seen + 1]);
        assert_eq!(ctx.channels.counts(), (1, 0));
    }

    /// A gap on a live connection closes it, and the channel resumes on the next.
    #[tokio::test]
    async fn a_gap_closes_the_connection_and_the_channel_resumes() {
        let fx = Fixture::new().await;
        let ctx = ctx(&fx);
        let mut phone = Phone::connect(&ctx, fx.pair("phone")).await;
        assert_eq!(phone.message().await["t"], "caught_up");
        let seen = rc_on(&fx, &mut phone).await;
        let _skipped = phone
            .channel
            .seal(br#"{"t":"app.state","foreground":true}"#)
            .unwrap();
        let gap = phone
            .channel
            .seal(br#"{"t":"app.state","foreground":false}"#)
            .unwrap();
        phone.conn.send(gap).await;
        while phone.conn.frame().await.is_some() {}
        until("the channel to lose its transport", || {
            ctx.channels.counts() == (1, 1)
        })
        .await;
        phone.resume(&ctx).await.unwrap();
        tool_use(&fx, 1);
        let last = lock(&fx.engine).last_seq("claude:s1");
        let seqs = phone
            .events_until(|m| m["seq"] == last && m["s"] != "")
            .await;
        assert_eq!(seqs, vec![seen + 1]);
    }

    /// A resumption commits while the old transport still holds a record: the channel's
    /// task takes the new transport first, tells the old one it moved, and writes `r4`
    /// before anything else there. The held record is never read from the old transport;
    /// the device sends it again on the new one.
    #[tokio::test]
    async fn a_committed_resumption_comes_before_what_the_old_transport_holds() {
        let fx = Fixture::new().await;
        let (mut dc, hc) = crate::channels::tests::channel_pair();
        let id = hc.channel_id;
        let channel = Arc::new(Mutex::new(hc));
        let channels = Channels::default();
        let en = || Enrollment {
            device: "d",
            sign_key: b"key",
            added_at: 1,
        };
        let membership = channels.add(id, en(), channel.clone());
        let (old_tx, old_rx) = mpsc::channel(4);
        let (old_out, _old_out_rx) = mpsc::channel(4);
        let (release, _released) = oneshot::channel();
        let old_moved = Moved::default();
        let link = Link {
            rx: old_rx,
            out: old_out,
            _release: Some(release),
            moved: old_moved.clone(),
        };
        let member = Member {
            membership,
            engine: fx.engine.clone(),
            engine_channel: None,
            detached_at: None,
        };
        let mut io = ChannelIo::new(channel.clone(), link, Some(member));
        let held = dc.seal(br#"{"t":"app.state","foreground":true}"#).unwrap();
        old_tx.send(held.clone()).await.unwrap();
        let (_, generation) = channels.answer(&id, en()).unwrap();
        let (new_tx, new_rx) = mpsc::channel(4);
        let (new_out, mut new_out_rx) = mpsc::channel(4);
        let (release, _released) = oneshot::channel();
        let attach = Attach {
            rx: new_rx,
            out: new_out,
            release,
            moved: Moved::default(),
            deadline: Instant::now() + Duration::from_secs(5),
            next: 0,
            r4: b"r4".to_vec(),
            generation: 0,
        };
        assert!(channels.commit(&id, generation, en(), attach).is_ok());
        io.drain().unwrap();
        assert!(old_moved.is_set(), "the old one writes nothing more");
        assert_eq!(
            channel.lock().unwrap().next_expected(),
            0,
            "the held record unread"
        );
        assert!(matches!(new_out_rx.try_recv(), Ok(Out::Frame(f)) if f == b"r4"));
        // Sent again on the new transport, it is taken in there.
        new_tx.send(held).await.unwrap();
        io.drain().unwrap();
        assert_eq!(channel.lock().unwrap().next_expected(), 1);
        assert_eq!(io.inbox.len(), 1);
    }

    /// A resumption the channel's task takes up only after its deadline: the device has
    /// given that transport up, so it is let go, as is the old one, and the channel waits
    /// for another resumption.
    #[tokio::test]
    async fn a_resumption_taken_up_too_late_leaves_the_channel_waiting() {
        let fx = Fixture::new().await;
        let (_, hc) = crate::channels::tests::channel_pair();
        let id = hc.channel_id;
        let channel = Arc::new(Mutex::new(hc));
        let channels = Channels::default();
        let en = || Enrollment {
            device: "d",
            sign_key: b"key",
            added_at: 1,
        };
        let membership = channels.add(id, en(), channel.clone());
        let (_old_tx, old_rx) = mpsc::channel(4);
        let (old_out, _old_out_rx) = mpsc::channel(4);
        let (release, mut old_released) = oneshot::channel();
        let old_moved = Moved::default();
        let link = Link {
            rx: old_rx,
            out: old_out,
            _release: Some(release),
            moved: old_moved.clone(),
        };
        let member = Member {
            membership,
            engine: fx.engine.clone(),
            engine_channel: None,
            detached_at: None,
        };
        let mut io = ChannelIo::new(channel, link, Some(member));
        let (_, generation) = channels.answer(&id, en()).unwrap();
        let (_new_tx, new_rx) = mpsc::channel(4);
        let (new_out, mut new_out_rx) = mpsc::channel(4);
        let (release, mut new_released) = oneshot::channel();
        let attach = Attach {
            rx: new_rx,
            out: new_out,
            release,
            moved: Moved::default(),
            deadline: Instant::now(),
            next: 0,
            r4: b"r4".to_vec(),
            generation: 0,
        };
        assert!(channels.commit(&id, generation, en(), attach).is_ok());
        tokio::time::sleep(Duration::from_millis(10)).await;
        io.drain().unwrap();
        assert!(old_moved.is_set());
        assert!(io.link.is_none(), "no transport");
        // Both connections are let go.
        use tokio::sync::oneshot::error::TryRecvError::Closed;
        assert!(matches!(old_released.try_recv(), Err(Closed)));
        assert!(matches!(new_released.try_recv(), Err(Closed)));
        assert!(new_out_rx.try_recv().is_err(), "no r4");
        assert_eq!(channels.counts(), (1, 1), "kept, waiting");
    }

    /// Launch locations in an empty directory, for one test at a time: the reads of an
    /// agent's history are held back for the whole process.
    async fn no_history(fx: &Fixture) -> (tempfile::TempDir, tokio::sync::MutexGuard<'static, ()>) {
        static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let one = ONE.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        lock(&fx.engine).set_launch_locations(crate::launch::Locations {
            home: tmp.path().into(),
            claude: tmp.path().join("claude"),
            codex: tmp.path().join("codex"),
        });
        (tmp, one)
    }

    fn command(id: &str, op: Value) -> Value {
        let mut c = json!({"t": "cmd", "command_id": id, "sent_at": crate::util::now_ms()});
        c.as_object_mut()
            .unwrap()
            .extend(op.as_object().unwrap().clone());
        c
    }

    /// While a command waits for what it reads, the channel goes on: records are
    /// acknowledged, and a resumption is taken up. The events meanwhile come next, then the
    /// results in the commands' order.
    #[tokio::test]
    async fn a_channel_goes_on_while_a_command_reads() {
        let fx = Fixture::new().await;
        let _one = no_history(&fx).await;
        let ctx = ctx(&fx);
        let mut phone = Phone::connect(&ctx, fx.pair("phone")).await;
        assert_eq!(phone.message().await["t"], "caught_up");
        rc_on(&fx, &mut phone).await;
        for (n, slow) in [
            json!({"op": "launch.candidates", "agent": "claude"}),
            json!({"op": "vocab.get", "path": "/nowhere"}),
        ]
        .into_iter()
        .enumerate()
        {
            let held = crate::control::HeldReads::new("history:claude").await;
            phone.send(&command("slow", slow)).await;
            phone
                .send(&command(
                    "next",
                    json!({"op": "app.state", "foreground": true}),
                ))
                .await;
            until("the command to read", || held.waiting()).await;
            // Acknowledged, with nothing else to send.
            while phone.channel.peer_ack() < phone.channel.next_seq() {
                let f = phone.conn.frame().await.expect("a record");
                assert_eq!(phone.channel.open(&f).unwrap().as_deref(), Some(&b""[..]));
            }
            // Kept alive.
            tokio::time::pause();
            tokio::time::advance(KEEPALIVE).await;
            let f = phone.conn.frame().await.expect("a keepalive");
            assert_eq!(phone.channel.open(&f).unwrap().as_deref(), Some(&b""[..]));
            tokio::time::resume();
            assert!(held.waiting());
            // The channel moves to another connection, and goes on there.
            tool_use(&fx, n as u32 + 1);
            phone.resume(&ctx).await.unwrap();
            assert_eq!(ctx.channels.counts(), (1, 0));
            assert!(held.waiting(), "the command still reads");
            drop(held);
            assert_eq!(phone.message().await["t"], "event");
            let mut results = Vec::new();
            while results.len() < 2 {
                let m = phone.message().await;
                assert_eq!(m["t"], "result", "{m}");
                results.push(m["command_id"].as_str().unwrap().to_owned());
            }
            assert_eq!(results, ["slow", "next"]);
        }
    }

    /// A resumption is taken up while a command reads for longer than a resumption may take.
    #[tokio::test]
    async fn a_resumption_does_not_wait_for_a_command_that_reads() {
        let fx = Fixture::new().await;
        let _one = no_history(&fx).await;
        let ctx = ctx(&fx);
        let mut phone = Phone::connect(&ctx, fx.pair("phone")).await;
        assert_eq!(phone.message().await["t"], "caught_up");
        let held = crate::control::HeldReads::new("history:codex").await;
        let slow = json!({"op": "launch.candidates", "agent": "codex"});
        phone.send(&command("slow", slow)).await;
        until("the command to read", || held.waiting()).await;
        phone.resume(&ctx).await.unwrap();
        assert!(held.waiting(), "the command still reads");
        drop(held);
        assert_eq!(phone.message().await["command_id"], "slow");
    }

    /// An open approval of a file edit in `session`, and the allow of it.
    pub(crate) fn edit_approval(
        fx: &Fixture,
        dir: &std::path::Path,
        session: &str,
    ) -> (HookReply, Value) {
        let sid = format!("claude:{session}");
        for (event, extra) in [
            (
                "UserPromptExpansion",
                json!({"command_name": "denrei:on", "prompt": "/denrei:on"}),
            ),
            ("UserPromptSubmit", json!({"prompt": "/denrei:on"})),
        ] {
            let mut extra = extra;
            extra["session_id"] = json!(session);
            hook(fx, event, extra);
        }
        let tool_input = json!({"file_path": dir.join("new.txt"), "content": "x"});
        let reply = lock(&fx.engine).hook(HookCall {
            agent: Agent::Claude,
            event: "PermissionRequest".into(),
            base: Some(crate::diff::edit_base("Write", &tool_input, None)),
            input: json!({"session_id": session, "cwd": dir, "prompt_id": "p0",
                "permission_mode": "default", "tool_name": "Write", "tool_input": tool_input}),
            diff: None,
            diff_token: None,
            sandbox: None,
            transcript: None,
            turn_gen: None,
            arrival: None,
        });
        assert!(matches!(reply, HookReply::PermWait(_)));
        let asked = lock(&fx.engine)
            .events_page(&sid, 0)
            .into_iter()
            .map(|e| serde_json::to_value(e).unwrap())
            .find(|e| e["kind"] == "approval.requested")
            .unwrap();
        let allow = json!({"op": "approval.decide", "s": sid, "n": asked["n"],
            "decision": "allow", "digest": asked["digest"]});
        (reply, command("allow", allow))
    }

    /// How the approval in `session` was resolved, if it was.
    pub(crate) fn resolved(fx: &Fixture, session: &str) -> Option<Value> {
        lock(&fx.engine)
            .events_page(&format!("claude:{session}"), 0)
            .into_iter()
            .map(|e| serde_json::to_value(e).unwrap())
            .find(|e| e["kind"] == "approval.resolved")
    }

    /// A device revoked while its allow's files are checked: the allow isn't run, whether
    /// or not its channel was ended already.
    #[tokio::test]
    async fn an_allow_of_a_device_revoked_during_its_check_is_not_run() {
        for ended in [false, true] {
            let fx = Fixture::new().await;
            let tmp = tempfile::tempdir().unwrap();
            let ctx = ctx(&fx);
            let clients = Arc::strong_count(&fx.engine);
            let mut phone = Phone::connect(&ctx, fx.pair("phone")).await;
            // The approval stays open for this one.
            fx.pair("tablet");
            let session = format!("revoked-{ended}");
            let (_wait, allow) = edit_approval(&fx, tmp.path(), &session);
            let held =
                crate::control::HeldReads::new(&format!("base:claude:{session}:{}", allow["n"]))
                    .await;
            phone.send(&allow).await;
            until("the check to start", || held.waiting()).await;
            {
                let mut e = lock(&fx.engine);
                e.revoke_device("phone").unwrap();
                if ended {
                    ctx.channels.end_device(&phone.d.rec.id);
                }
            }
            drop(held);
            while phone.conn.frame().await.is_some() {}
            until("the channel's task to end", || {
                Arc::strong_count(&fx.engine) == clients
            })
            .await;
            assert_eq!(resolved(&fx, &session), None);
        }
    }

    /// A command taken in runs although its channel ends while it reads.
    #[tokio::test]
    async fn a_command_runs_although_its_channel_ends_meanwhile() {
        let fx = Fixture::new().await;
        let tmp = tempfile::tempdir().unwrap();
        let ctx = ctx(&fx);
        let mut phone = Phone::connect(&ctx, fx.pair("phone")).await;
        let (_wait, allow) = edit_approval(&fx, tmp.path(), "ended");
        let held =
            crate::control::HeldReads::new(&format!("base:claude:ended:{}", allow["n"])).await;
        phone.send(&allow).await;
        until("the check to start", || held.waiting()).await;
        ctx.channels.end_all();
        // The connection is let go at once.
        while phone.conn.frame().await.is_some() {}
        assert!(held.waiting());
        assert_eq!(resolved(&fx, "ended"), None);
        drop(held);
        until("the command to run", || resolved(&fx, "ended").is_some()).await;
        assert_eq!(resolved(&fx, "ended").unwrap()["decision"], "allow");
    }

    /// What a device sends while a command reads waits in the channel, up to 8 MiB: past
    /// that the channel ends.
    #[tokio::test]
    async fn messages_waiting_for_a_command_are_bounded() {
        let fx = Fixture::new().await;
        let _one = no_history(&fx).await;
        let ctx = ctx(&fx);
        let mut phone = Phone::connect(&ctx, fx.pair("phone")).await;
        assert_eq!(phone.message().await["t"], "caught_up");
        let held = crate::control::HeldReads::new("history:codex").await;
        let slow = json!({"op": "launch.candidates", "agent": "codex"});
        phone.send(&command("slow", slow)).await;
        until("the command to read", || held.waiting()).await;
        let text = "x".repeat(200 * 1024);
        let next = command(
            "next",
            json!({"op": "prompt.send", "s": "claude:none", "text": text}),
        );
        let next = serde_json::to_vec(&next).unwrap();
        let mut sent = 0;
        'sending: loop {
            while !phone.channel.fits(next.len()) {
                let Some(f) = phone.conn.frame().await else {
                    break 'sending;
                };
                phone.channel.open(&f).unwrap();
            }
            let record = phone.channel.seal(&next).unwrap();
            if phone.conn.tx.send(record).await.is_err() {
                break;
            }
            sent += next.len();
            assert!(sent < 2 * WINDOW + PEER_QUEUE * next.len(), "never ended");
        }
        assert!(sent > WINDOW, "ended after {sent} bytes");
        assert_eq!(ctx.channels.counts(), (0, 0));
    }

    /// An upload's check goes on to its end although the channel ends meanwhile.
    #[tokio::test]
    async fn an_upload_is_ended_although_its_channel_ends_meanwhile() {
        let fx = Fixture::new().await;
        let tmp = tempfile::tempdir().unwrap();
        let dir = crate::attach::ensure_dir(&tmp.path().join("attachments")).unwrap();
        lock(&fx.engine).set_attachments_dir(dir);
        let ctx = ctx(&fx);
        let mut phone = Phone::connect(&ctx, fx.pair("phone")).await;
        assert_eq!(phone.message().await["t"], "caught_up");
        let image = crate::attach::tests::png(8, 8, false);
        let begin = json!({"op": "attach.begin", "mime": "image/png", "bytes": image.len(),
            "sha256": crate::attach::sha256_hex(&image)});
        phone.send(&command("begin", begin)).await;
        let id = phone.message().await["data"]["attachment_id"].clone();
        let data = data_encoding::BASE64.encode(&image);
        let chunk = json!({"op": "attach.chunk", "attachment_id": id, "offset": 0, "data": data});
        phone.send(&command("chunk", chunk)).await;
        let r = phone.message().await;
        assert_eq!(r["ok"], true, "{r}");
        let held = crate::control::HeldImageWork::new().await;
        let end = command("end", json!({"op": "attach.end", "attachment_id": id}));
        phone.send(&end).await;
        let device = phone.d.rec.id.clone();
        let cmd: denrei_proto::Command = serde_json::from_value(end).unwrap();
        // Another end of it is refused while the first runs.
        let ended = || match lock(&fx.engine).attach_end_plan(&device, &cmd) {
            Ok(_) => panic!("the end isn't running"),
            Err(r) => r,
        };
        until("the check to start", || held.waiting()).await;
        assert!(!ended().ok);
        ctx.channels.end_all();
        while phone.conn.frame().await.is_some() {}
        drop(held);
        until("the upload to end", || ended().ok).await;
    }

    #[tokio::test]
    async fn an_unknown_channel_is_refused_and_a_handshake_may_follow() {
        let fx = Fixture::new().await;
        let ctx = ctx(&fx);
        let d = fx.pair("phone");
        // A channel the daemon doesn't keep (another daemon's, or one that ended).
        let (stray, _) = crate::channels::tests::channel_pair();
        let mut conn = Conn::open(&ctx);
        let (r, r1) = DeviceResume::start(&stray, id_of(d.sign.verifying_key()), [1; 32]);
        conn.send(r1).await;
        let answer = conn.frame().await.unwrap();
        assert!(matches!(
            r.finish(&stray, &answer),
            Err(ProtoError::Aborted(m)) if m == "unknown channel"
        ));
        // The same connection carries a new channel.
        let (hs, m1) = DeviceHandshake::start(
            Mode::Device,
            *ctx.keys.sign.verifying_key(),
            id_of(d.sign.verifying_key()),
            Ephemeral::random(&mut OsRng),
        );
        conn.send(m1).await;
        let m2 = conn.frame().await.unwrap();
        assert!(hs.finish(&m2, DeviceAuth::Key(&d.sign)).is_ok());
    }

    #[tokio::test]
    async fn a_resumption_needs_the_channel_secret_and_a_paired_device() {
        let fx = Fixture::new().await;
        let ctx = ctx(&fx);
        let mut phone = Phone::connect(&ctx, fx.pair("phone")).await;
        let device_id = id_of(phone.d.sign.verifying_key());
        drop(std::mem::replace(&mut phone.conn, Conn::open(&ctx)));
        until("the channel to lose its transport", || {
            ctx.channels.counts() == (1, 1)
        })
        .await;
        // R3 made without the channel's secret: refused, and the channel is still kept.
        let mut conn = Conn::open(&ctx);
        let (r, r1) = DeviceResume::start(&phone.channel, device_id, [1; 32]);
        conn.send(r1).await;
        let r2 = conn.frame().await.unwrap();
        let (mut r3, _, _) = r.finish(&phone.channel, &r2).unwrap();
        r3[20] ^= 1;
        conn.send(r3).await;
        assert_eq!(
            conn.frame().await.unwrap()[0],
            denrei_proto::handshake::MSG_ABORT
        );
        assert!(conn.frame().await.is_none(), "closed");
        assert_eq!(ctx.channels.counts(), (1, 1));
        // Revoked: the channel ends, and can't be resumed.
        {
            let mut e = lock(&fx.engine);
            e.revoke_device("phone").unwrap();
            ctx.channels.end_device(&phone.d.rec.id);
        }
        assert_eq!(ctx.channels.counts(), (0, 0));
        assert!(phone.resume(&ctx).await.is_err());
    }

    /// A claim dropped mid-pairing (its connection failed) still ends the attempt.
    #[tokio::test]
    async fn a_dropped_claim_ends_the_pairing() {
        let pairing = Pairing::default();
        let (ticket, mut events) = pairing.open();
        let claimed = pairing.claim(&ticket).unwrap();
        assert!(pairing.is_claimed(&ticket));
        drop(Claim {
            pairing: pairing.clone(),
            ticket,
            events: claimed,
            outcome: None,
        });
        assert!(matches!(
            events.recv().await,
            Some(PairEvent::Done { ok: false, .. })
        ));
        assert!(!pairing.is_claimed(&ticket));
        assert!(pairing.open_ticket().is_none());
    }
    // ------------------------------------------------------------ pairing on a connection

    /// A device that asked to pair and got the host's name, with the Mac's side.
    struct Pairer {
        phone: Phone,
        events: mpsc::Receiver<PairEvent>,
        mac: watch::Sender<Option<bool>>,
    }

    impl Pairer {
        async fn start(ctx: &Arc<LinkCtx>, name: &str) -> Self {
            let (mut phone, mut events) = Self::request(ctx, name, json!({})).await;
            let host = phone.message().await;
            assert_eq!(host["t"], "pair.host");
            assert_eq!(host["name"], lock(&ctx.engine).host_name());
            assert_eq!(
                (host["rev"].clone(), host["min_rev"].clone()),
                (json!(1), json!(1))
            );
            let Some(PairEvent::Candidate { reply, .. }) =
                timeout(WAIT, events.recv()).await.unwrap()
            else {
                panic!("no candidate")
            };
            Self {
                phone,
                events,
                mac: reply,
            }
        }

        /// The pairing handshake and the request, with `extra` fields in it.
        async fn request(
            ctx: &Arc<LinkCtx>,
            name: &str,
            extra: Value,
        ) -> (Phone, mpsc::Receiver<PairEvent>) {
            let (ticket, events) = ctx.pairing.open();
            let d = Device::new(name);
            let mut conn = Conn::open(ctx);
            let (hs, m1) = DeviceHandshake::start(
                Mode::Pairing,
                *ctx.keys.sign.verifying_key(),
                id_of(d.sign.verifying_key()),
                Ephemeral::random(&mut OsRng),
            );
            conn.send(m1).await;
            let m2 = conn.frame().await.unwrap();
            let (m3, channel) = hs.finish(&m2, DeviceAuth::Ticket(&ticket)).unwrap();
            conn.send(m3).await;
            let request = crate::pairing::PairRequest {
                t: "pair".into(),
                name: name.into(),
                model: "iPhone".into(),
                sign_key: b64(&d.rec.sign_key),
                box_key: b64(&d.rec.box_key),
                proof: b64(&denrei_proto::handshake::pairing_proof(
                    &d.sign,
                    &channel.th3,
                )),
                rev: None,
                min_rev: None,
            };
            let mut phone = Phone { d, channel, conn };
            let mut request = serde_json::to_value(&request).unwrap();
            for (k, v) in extra.as_object().unwrap() {
                request[k] = v.clone();
            }
            phone.send(&request).await;
            (phone, events)
        }

        async fn confirm(&mut self, ok: bool) {
            let c = serde_json::to_value(crate::pairing::PairConfirm::new(ok)).unwrap();
            self.phone.send(&c).await;
        }

        /// The `paired` answer and how `denrei pair` heard it ended.
        async fn outcome(&mut self) -> (Option<Value>, bool, Text) {
            let answer = self.phone.try_message().await;
            let Some(PairEvent::Done { ok, message }) =
                timeout(WAIT, self.events.recv()).await.unwrap()
            else {
                panic!("not done")
            };
            (answer, ok, message)
        }

        fn added(&self, fx: &Fixture) -> bool {
            lock(&fx.engine)
                .active_device(&self.phone.d.rec.id)
                .is_some()
        }
    }

    async fn settle() {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    #[tokio::test]
    async fn a_pairing_needs_both_confirmations_in_either_order() {
        let fx = Fixture::new().await;
        let ctx = ctx(&fx);
        for mac_first in [true, false] {
            let mut p = Pairer::start(&ctx, &format!("phone {mac_first}")).await;
            if mac_first {
                p.mac.send(Some(true)).unwrap();
            } else {
                p.confirm(true).await;
            }
            settle().await;
            assert!(!p.added(&fx), "one confirmation isn't enough");
            assert!(p.events.try_recv().is_err(), "still waiting");
            if mac_first {
                p.confirm(true).await;
            } else {
                p.mac.send(Some(true)).unwrap();
            }
            let (answer, ok, message) = p.outcome().await;
            let answer = answer.unwrap();
            assert_eq!(answer["t"], "paired");
            assert_eq!(answer["ok"], true, "{answer}");
            assert!(ok);
            assert_eq!(message, Text::paired(&format!("phone {mac_first}")));
            assert!(p.added(&fx));
            // The device's addresses come only after `paired`, on a channel or by push.
            let now = crate::util::now_secs();
            assert_eq!(
                lock(&fx.engine).device_address(&p.phone.d.rec.id, "ios", now),
                None
            );
        }
    }

    #[tokio::test]
    async fn a_cancel_on_either_side_ends_the_pairing_on_both() {
        let fx = Fixture::new().await;
        let ctx = ctx(&fx);
        // The Mac cancels after the device confirmed.
        let mut p = Pairer::start(&ctx, "new phone").await;
        p.confirm(true).await;
        p.mac.send(Some(false)).unwrap();
        let (answer, ok, message) = p.outcome().await;
        let answer = answer.unwrap();
        assert_eq!(answer["ok"], false);
        assert_eq!(answer["code"], "cancelled");
        assert!(!ok);
        assert_eq!(message, Text::not_confirmed_at_mac());
        assert!(!p.added(&fx));

        // The Mac confirms, then takes it back before the device answers.
        let mut p = Pairer::start(&ctx, "new phone").await;
        p.mac.send(Some(true)).unwrap();
        settle().await;
        p.mac.send(Some(false)).unwrap();
        let (answer, ok, _) = p.outcome().await;
        assert_eq!(answer.unwrap()["code"], "cancelled");
        assert!(!ok);
        assert!(!p.added(&fx));

        // The device cancels after the Mac confirmed.
        let mut p = Pairer::start(&ctx, "new phone").await;
        p.mac.send(Some(true)).unwrap();
        p.confirm(false).await;
        let (answer, ok, message) = p.outcome().await;
        assert_eq!(answer.unwrap()["code"], "cancelled");
        assert!(!ok);
        assert_eq!(message, Text::cancelled_on_device());
        assert!(!p.added(&fx));

        // `denrei pair` goes away (the Mac's window closed).
        let mut p = Pairer::start(&ctx, "new phone").await;
        p.confirm(true).await;
        drop(p.mac);
        let answer = p.phone.try_message().await.unwrap();
        assert_eq!(answer["code"], "cancelled");
        assert!(!lock(&fx.engine).active_device(&p.phone.d.rec.id).is_some());
    }

    /// An app of revisions the daemon doesn't speak is told so in place of `pair.host`, and
    /// so is the Mac's pairing window.
    #[tokio::test]
    async fn a_pairing_app_of_revisions_the_daemon_doesnt_speak_is_refused() {
        let fx = Fixture::new().await;
        let ctx = ctx(&fx);
        for (revisions, text) in [
            (json!({"rev": 0, "min_rev": 0}), Text::app_too_old()),
            (json!({"rev": 2, "min_rev": 2}), Text::mac_too_old()),
        ] {
            let (mut phone, mut events) = Pairer::request(&ctx, "new phone", revisions).await;
            let answer = phone.message().await;
            assert_eq!(answer["t"], "paired");
            assert_eq!(answer["ok"], false);
            assert_eq!(answer["code"], "outdated");
            assert_eq!(answer["detail"], *text.detail().unwrap());
            assert_eq!(answer["message"], text.english());
            assert_eq!(answer["rev"], 1);
            let Some(PairEvent::Done { ok, message }) = timeout(WAIT, events.recv()).await.unwrap()
            else {
                panic!("not done")
            };
            assert!(!ok);
            assert_eq!(message, text);
            assert!(lock(&fx.engine).active_device(&phone.d.rec.id).is_none());
        }
    }

    /// A device that cancels because the host's revisions don't fit its own says which side
    /// to update, and the Mac's pairing window says so; an unknown side or code is a plain
    /// cancel.
    #[tokio::test]
    async fn a_cancel_for_the_hosts_revisions_names_the_side_to_update() {
        let fx = Fixture::new().await;
        let ctx = ctx(&fx);
        let outdated = |side: &str| json!({"code": "outdated", "detail": {"code": side}});
        for (extra, mac_confirmed, code, text) in [
            (
                outdated("mac_too_old"),
                false,
                "outdated",
                Text::mac_too_old(),
            ),
            (
                outdated("app_too_old"),
                false,
                "outdated",
                Text::app_too_old(),
            ),
            // Crossing a confirmation at the Mac.
            (
                outdated("mac_too_old"),
                true,
                "outdated",
                Text::mac_too_old(),
            ),
            (
                json!({"code": 7}),
                false,
                "cancelled",
                Text::cancelled_on_device(),
            ),
            (
                outdated("watch_too_old"),
                false,
                "cancelled",
                Text::cancelled_on_device(),
            ),
            (
                json!({"code": "bored", "detail": {"code": "mac_too_old"}}),
                false,
                "cancelled",
                Text::cancelled_on_device(),
            ),
        ] {
            let mut p = Pairer::start(&ctx, "new phone").await;
            if mac_confirmed {
                p.mac.send(Some(true)).unwrap();
                settle().await;
            }
            let mut c = serde_json::to_value(crate::pairing::PairConfirm::new(false)).unwrap();
            for (k, v) in extra.as_object().unwrap() {
                c[k] = v.clone();
            }
            p.phone.send(&c).await;
            let (answer, ok, message) = p.outcome().await;
            let answer = answer.unwrap();
            assert_eq!(answer["ok"], false);
            assert_eq!(answer["code"], code, "{extra}");
            assert!(!ok);
            assert_eq!(message, text, "{extra}");
            assert!(!p.added(&fx));
        }
    }

    #[tokio::test]
    async fn the_device_leaving_ends_the_pairing() {
        let fx = Fixture::new().await;
        let ctx = ctx(&fx);
        let mut p = Pairer::start(&ctx, "new phone").await;
        p.mac.send(Some(true)).unwrap();
        let id = p.phone.d.rec.id.clone();
        drop(p.phone);
        let Some(PairEvent::Done { ok, message }) = timeout(WAIT, p.events.recv()).await.unwrap()
        else {
            panic!("not done")
        };
        assert!(!ok);
        assert_eq!(message, Text::device_left());
        assert!(lock(&fx.engine).active_device(&id).is_none());
        // Anything but a confirmation ends it too.
        let mut p = Pairer::start(&ctx, "new phone").await;
        p.phone
            .send(&json!({"t": "hello", "app": {"version": "0"}, "clock": 0}))
            .await;
        let (answer, ok, _) = p.outcome().await;
        assert_eq!(answer.unwrap()["ok"], false);
        assert!(!ok);
        assert!(!p.added(&fx));
    }

    #[tokio::test]
    async fn a_pairing_left_unconfirmed_expires() {
        let fx = Fixture::new().await;
        let ctx = ctx(&fx);
        let mut p = Pairer::start(&ctx, "new phone").await;
        p.confirm(true).await;
        settle().await;
        tokio::time::pause();
        tokio::time::advance(crate::pairing::DECISION_TIMEOUT).await;
        tokio::time::resume();
        let (answer, ok, message) = p.outcome().await;
        assert_eq!(answer.unwrap()["code"], "expired");
        assert!(!ok);
        assert_eq!(message, Text::pairing_timed_out());
        assert!(!p.added(&fx));
    }
    // ------------------------------------------------------------ unpairing on a channel

    #[tokio::test]
    async fn a_device_unpairing_itself_on_its_channel_is_revoked_and_acknowledged() {
        let fx = Fixture::new().await;
        let ctx = ctx(&fx);
        let mut phone = Phone::connect(&ctx, fx.pair("phone")).await;
        phone.send(&json!({"t": "unpaired"})).await;
        let ack = loop {
            let m = phone.message().await;
            if m["t"] != "caught_up" && m["t"] != "event" {
                break m;
            }
        };
        assert_eq!(ack["t"], "unpaired.ack");
        assert_eq!(ack["enrollment"], json!(phone.d.rec.added_at));
        assert!(lock(&fx.engine).device_revoked(&phone.d.rec.id));
        // Nothing is pushed to tell it again: it asked.
        assert!(lock(&fx.engine).unpair_notices().is_empty());
    }

    /// The device's side of a handshake that ends in the host's `unpaired`.
    async fn removed(ctx: &Arc<LinkCtx>, d: &Device) -> (Conn, Channel, Option<Value>) {
        let mut conn = Conn::open(ctx);
        let (hs, m1) = DeviceHandshake::start(
            Mode::Device,
            *ctx.keys.sign.verifying_key(),
            id_of(d.sign.verifying_key()),
            Ephemeral::random(&mut OsRng),
        );
        conn.send(m1).await;
        let m2 = conn.frame().await.unwrap();
        let (m3, mut channel) = hs.finish(&m2, DeviceAuth::Key(&d.sign)).unwrap();
        conn.send(m3).await;
        let mut first = None;
        while let Some(f) = conn.frame().await {
            if let Some(pt) = channel.open(&f).unwrap()
                && !pt.is_empty()
            {
                first = Some(serde_json::from_slice(&pt).unwrap());
                break;
            }
        }
        (conn, channel, first)
    }

    #[tokio::test]
    async fn a_device_removed_at_the_mac_is_told_on_its_next_channel() {
        let fx = Fixture::new().await.bound().await;
        let ctx = ctx(&fx);
        let d = fx.pair("phone");
        fx.give_address(&d, 1);
        lock(&fx.engine).revoke_device("phone").unwrap();
        assert_eq!(lock(&fx.engine).unpair_notices().len(), 1);

        // Unacknowledged: the notice stays.
        let (conn, _, first) = removed(&ctx, &d).await;
        let first = first.unwrap();
        assert_eq!(first["t"], "unpaired");
        assert_eq!(first["enrollment"], json!(d.rec.added_at));
        drop(conn);
        settle().await;
        assert_eq!(lock(&fx.engine).unpair_notices().len(), 1);

        // Acknowledged for another enrollment: still kept.
        let (conn, mut channel, _) = removed(&ctx, &d).await;
        let wrong = json!({"t": "unpaired.ack", "enrollment": d.rec.added_at + 1});
        conn.send(channel.seal(&serde_json::to_vec(&wrong).unwrap()).unwrap())
            .await;
        settle().await;
        assert_eq!(lock(&fx.engine).unpair_notices().len(), 1);

        // Acknowledged: no pushes tell it any more.
        let (conn, mut channel, _) = removed(&ctx, &d).await;
        let ack = json!({"t": "unpaired.ack", "enrollment": d.rec.added_at});
        conn.send(channel.seal(&serde_json::to_vec(&ack).unwrap()).unwrap())
            .await;
        until("the notice to go", || {
            lock(&fx.engine).unpair_notices().is_empty()
        })
        .await;
    }

    #[tokio::test]
    async fn a_device_revoked_during_its_handshake_is_told_on_that_channel() {
        let fx = Fixture::new().await;
        let ctx = ctx(&fx);
        let d = fx.pair("phone");
        let mut conn = Conn::open(&ctx);
        let (hs, m1) = DeviceHandshake::start(
            Mode::Device,
            *ctx.keys.sign.verifying_key(),
            id_of(d.sign.verifying_key()),
            Ephemeral::random(&mut OsRng),
        );
        conn.send(m1).await;
        let m2 = conn.frame().await.unwrap();
        lock(&fx.engine).revoke_device("phone").unwrap();
        let (m3, mut channel) = hs.finish(&m2, DeviceAuth::Key(&d.sign)).unwrap();
        conn.send(m3).await;
        let mut first = None;
        while let Some(f) = conn.frame().await {
            if let Some(pt) = channel.open(&f).unwrap()
                && !pt.is_empty()
            {
                first = Some(serde_json::from_slice::<Value>(&pt).unwrap());
                break;
            }
        }
        let first = first.expect("an authenticated message");
        assert_eq!(first["t"], "unpaired");
        assert_eq!(first["enrollment"], json!(d.rec.added_at));
    }

    #[tokio::test]
    async fn a_device_never_paired_gets_only_the_cleartext_refusal() {
        let fx = Fixture::new().await;
        let ctx = ctx(&fx);
        let d = Device::new("stranger");
        let mut conn = Conn::open(&ctx);
        let (_, m1) = DeviceHandshake::start(
            Mode::Device,
            *ctx.keys.sign.verifying_key(),
            id_of(d.sign.verifying_key()),
            Ephemeral::random(&mut OsRng),
        );
        conn.send(m1).await;
        let answer = conn.frame().await.unwrap();
        assert_eq!(answer[0], denrei_proto::handshake::MSG_ABORT);
    }

    /// A pairing error keeps its code only while its English is all it says.
    #[test]
    fn a_pairing_error_keeps_its_code_unless_context_was_added() {
        let taken = anyhow::Error::new(Text::name_taken("pad"));
        assert_eq!(error_text(&taken), Text::name_taken("pad"));
        assert_eq!(
            error_text(&taken).detail(),
            Some(&json!({"code": "name_taken", "name": "pad"}))
        );
        let refused = anyhow::Error::new(PairRefusal {
            code: "pair_cancelled",
            message: Text::cancelled_on_device(),
        });
        assert_eq!(error_text(&refused), Text::cancelled_on_device());
        let wrapped = anyhow::Error::new(Text::bad_device_name()).context("pairing");
        let text = error_text(&wrapped);
        assert_eq!(text.detail(), None);
        assert_eq!(
            text.english(),
            format!("pairing: {}", Text::bad_device_name())
        );
    }
}
