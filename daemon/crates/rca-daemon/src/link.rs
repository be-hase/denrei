//! One device connection, whatever path it came by (docs/spec/04-transport.md).
//!
//! A path hands each connection's frames to a [`PeerTask`] and writes what it sends
//! ([`Out`]). The task runs the channel handshake, then either the application protocol (the
//! same as a local client) or a pairing.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use rand_core::OsRng;
use rca_proto::handshake::{
    Channel, Ephemeral, HostCheck, HostHandshake, Mode, abort, verify_pairing_proof,
};
use rca_proto::ids::{Id, b64, encode_id, id_of, parse_pub, unb64};
use rca_proto::{ProtoError, ServerMessage, fingerprint};
use tokio::sync::{OwnedSemaphorePermit, mpsc, oneshot};
use tokio::time::{Instant, timeout, timeout_at};

use crate::control::{Client, ClientIo, SharedEngine, serve_client};
use crate::engine::check_device_name;
use crate::keys::HostKeys;
use crate::pairing::{PairEvent, PairRequest, PairResponse, PairedHost, Pairing};
use crate::store::DeviceRec;
use crate::util::now_ms;

/// Time for the whole handshake, from accepting the connection
/// (docs/spec/04-transport.md#limits).
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// Time for the first pairing message once the pairing channel exists.
const PAIR_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const PAIR_DECISION_TIMEOUT: Duration = Duration::from_secs(300);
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
    /// A frame whose writing is followed up: the path runs `then` right after the complete
    /// write. A frame that is never written (the connection ends first) drops `then`
    /// without running it.
    Tracked {
        frame: Vec<u8>,
        then: Box<dyn FnOnce() + Send>,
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
    /// Device mode, for the device that signed the `rtc.offer`.
    Device(Id),
    /// Pairing mode, with the ticket and the keys of the `pair.offer` that reserved it.
    Pairing {
        ticket: [u8; 32],
        attempt: [u8; 16],
        sign_key: Vec<u8>,
        box_key: Vec<u8>,
    },
}

/// Runs one connection: `rx` yields its frames, `out` takes what to send. The handshake
/// must finish by `deadline`; the `unauthenticated` permit is released once it has.
/// `expect` binds the channel to an internet attempt; local connections have none.
pub struct PeerTask {
    pub ctx: Arc<LinkCtx>,
    pub out: mpsc::Sender<Out>,
    pub deadline: Instant,
    pub unauthenticated: Option<OwnedSemaphorePermit>,
    pub register: Option<Register>,
    pub expect: Option<Expect>,
}

impl PeerTask {
    async fn send(&self, frame: Vec<u8>) -> anyhow::Result<()> {
        self.out
            .send(Out::Frame(frame))
            .await
            .map_err(|_| anyhow::anyhow!("the connection closed"))
    }

    async fn refuse<T>(&self, why: &str) -> anyhow::Result<T> {
        let _ = self.send(abort(why)).await;
        bail!("handshake refused: {why}")
    }

    pub async fn run(mut self, mut rx: mpsc::Receiver<Vec<u8>>) -> anyhow::Result<()> {
        let m1 = timeout_at(self.deadline, rx.recv())
            .await
            .context("no handshake")?
            .context("peer left")?;
        let (mode, device_id) = match HostHandshake::peek(&m1) {
            Ok(v) => v,
            Err(ProtoError::Version(v)) => {
                return self
                    .refuse(&format!("unsupported handshake version {v}; update rca"))
                    .await;
            }
            Err(_) => return self.refuse("malformed handshake").await,
        };
        let bound = match (&self.expect, mode) {
            (None, _) => true,
            (Some(Expect::Device(id)), Mode::Device) => *id == device_id,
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
                let Some(rec) = lock(&self.ctx.engine).active_device(&device_text) else {
                    return self.refuse("this device is not paired").await;
                };
                let key = parse_pub(&rec.sign_key)?;
                let channel = self.handshake(&m1, &mut rx, HostCheck::Key(&key)).await?;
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
                            e.device_seen(&device_text);
                            Some((d.name, d.added_at))
                        }
                        _ => None,
                    }
                };
                let Some((name, enrolled_at)) = name else {
                    return self.refuse("this device is not paired").await;
                };
                tracing::info!(device = name, "device connected");
                let client = Client::device(name, device_text, enrolled_at);
                serve_client(
                    self.ctx.engine.clone(),
                    client,
                    ChannelIo::new(channel, rx, self.out.clone()),
                )
                .await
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
                        None => return self.refuse("no pairing is waiting; run rca pair").await,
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
                    Ok(name) => (true, format!("paired {name}")),
                    Err(e) => (false, format!("{e:#}")),
                });
                result.map(|_| ())
            }
        }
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
        let mut io = ChannelIo::new(channel, rx, self.out.clone());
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
                            }
                        })
                } else {
                    Err(anyhow::anyhow!("the device was revoked meanwhile"))
                }
            };
            match made {
                Ok(h) => host = Some(h),
                Err(err) => result = Err(err),
            }
        }
        let response = PairResponse {
            t: "paired".into(),
            ok: result.is_ok(),
            host,
            message: result.as_ref().err().map(|e| format!("{e:#}")),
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
        let confirm = move || {
            let mut en = enrolled;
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
            .context("the device left")?;
        let req: PairRequest = serde_json::from_str(&first).context("bad pair request")?;
        anyhow::ensure!(req.t == "pair", "expected a pair request");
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
        verify_pairing_proof(&device_id, &key, &io.channel.th3, &unb64(&req.proof)?)
            .context("bad proof of possession")?;
        let box_key = unb64(&req.box_key)?;
        parse_pub(&box_key).context("bad box key")?;
        if let Some((offered_sign, offered_box)) = &keys {
            anyhow::ensure!(
                *offered_sign == sign_key && *offered_box == box_key,
                "the keys differ from the pairing offer's"
            );
        }

        let words = fingerprint::words(&io.channel.th3).map(str::to_owned);
        let (reply, decision) = oneshot::channel();
        events
            .send(PairEvent::Candidate {
                name: name.clone(),
                model: model.clone(),
                words,
                reply,
            })
            .await
            .map_err(|_| anyhow::anyhow!("rca pair is no longer waiting"))?;
        let ok = tokio::select! {
            d = timeout(PAIR_DECISION_TIMEOUT, decision) => matches!(d, Ok(Ok(true))),
            // The device gave up meanwhile.
            _ = io.closed() => bail!("the device left"),
        };
        anyhow::ensure!(ok, "not confirmed at the Mac");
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
        // Not usable for a device connection until the answer is written.
        let staged = self.ctx.pairing.stage(&rec.id);
        // Atomic with the ticket check: a newer `rca pair` can't slip in between.
        let previous = self
            .ctx
            .pairing
            .enroll(ticket, || lock(&self.ctx.engine).enroll_device(&mut rec))?;
        Ok(Enrolled {
            engine: self.ctx.engine.clone(),
            rec,
            previous,
            push: req.push,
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
    /// The push addresses from the pair request.
    push: std::collections::BTreeMap<String, serde_json::Value>,
    confirmed: bool,
    _staged: crate::pairing::Staged,
    _enrolling: tokio::sync::OwnedMutexGuard<()>,
}

impl Drop for Enrolled {
    fn drop(&mut self) {
        let mut e = lock(&self.engine);
        if self.confirmed {
            // With the device's current push addresses.
            e.confirm_enrollment(&self.rec, &self.push, crate::util::now_secs());
        } else {
            e.abandon_enrollment(&self.rec, self.previous.take());
        }
    }
}

/// A claimed pairing ticket. However the pairing ends, even by its task being dropped, the
/// waiting `rca pair` learns the outcome and the ticket closes.
struct Claim {
    pairing: Pairing,
    ticket: [u8; 32],
    events: mpsc::Sender<PairEvent>,
    outcome: Option<(bool, String)>,
}

impl Drop for Claim {
    fn drop(&mut self) {
        let (ok, message) = self
            .outcome
            .take()
            .unwrap_or_else(|| (false, "the device's connection ended".into()));
        // `rca pair` reads its events promptly; a full queue means it is gone.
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

/// The application protocol over one encrypted channel.
pub struct ChannelIo {
    channel: Channel,
    rx: mpsc::Receiver<Vec<u8>>,
    out: mpsc::Sender<Out>,
    /// Messages read early (while sending), not yet returned by `recv`.
    inbox: VecDeque<String>,
    /// Records received and not yet acknowledged, and their size.
    unacked: u64,
    unacked_bytes: usize,
    /// When an ack-only record is due, if any.
    ack_due: Option<Instant>,
    /// When something was last sent, for the keepalive.
    last_sent: Instant,
}

impl ChannelIo {
    fn new(channel: Channel, rx: mpsc::Receiver<Vec<u8>>, out: mpsc::Sender<Out>) -> Self {
        Self {
            channel,
            rx,
            out,
            inbox: VecDeque::new(),
            unacked: 0,
            unacked_bytes: 0,
            ack_due: None,
            last_sent: Instant::now(),
        }
    }

    async fn send_json<T: serde::Serialize>(&mut self, msg: &T) -> anyhow::Result<()> {
        self.send_sealed(msg, Out::Frame).await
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
        self.send_sealed(msg, |frame| Out::Commit {
            frame,
            deadline,
            then,
            done,
        })
        .await?;
        Ok(written)
    }

    async fn send_sealed<T: serde::Serialize>(
        &mut self,
        msg: &T,
        wrap: impl FnOnce(Vec<u8>) -> Out,
    ) -> anyhow::Result<()> {
        let bytes = serde_json::to_vec(msg)?;
        if bytes.len() > rca_proto::handshake::MAX_RECORD_PLAINTEXT {
            return Err(TooLarge.into());
        }
        // Room first: a sealed record that never leaves would leave a gap in the sequence.
        // Input keeps being taken in meanwhile (acknowledgements, mostly), so a long run of
        // sends doesn't fill the input queue.
        let out = self.out.clone();
        let permit = loop {
            while let Ok(record) = self.rx.try_recv() {
                self.accept(&record)?;
            }
            tokio::select! {
                p = out.reserve() => break p.map_err(|_| anyhow::anyhow!("the connection closed"))?,
                r = self.rx.recv() => match r {
                    Some(record) => self.accept(&record)?,
                    None => bail!("the device left"),
                },
            }
        };
        let record = self.channel.seal(&bytes)?;
        permit.send(wrap(record));
        // Every record carries the current ack.
        self.unacked = 0;
        self.unacked_bytes = 0;
        self.ack_due = None;
        self.last_sent = Instant::now();
        Ok(())
    }

    /// Opens a record: an application message goes to the inbox, an ack-only record only
    /// updates the channel. Never awaits.
    fn accept(&mut self, record: &[u8]) -> anyhow::Result<()> {
        let Some(pt) = self.channel.open(record)? else {
            return Ok(()); // a duplicate
        };
        if pt.is_empty() {
            return Ok(());
        }
        if self.inbox.len() >= PEER_QUEUE {
            bail!("the device sends faster than it is served");
        }
        self.inbox
            .push_back(String::from_utf8(pt).context("message is not UTF-8")?);
        self.unacked += 1;
        self.unacked_bytes += record.len();
        if self.unacked >= ACK_EVERY || self.unacked_bytes >= ACK_BYTES {
            self.ack_now();
        } else if self.ack_due.is_none() {
            self.ack_due = Some(Instant::now() + ACK_DELAY);
        }
        Ok(())
    }

    /// Sends an ack-only record now if there is room, or retries shortly.
    fn ack_now(&mut self) {
        match self.out.try_reserve() {
            Ok(permit) => match self.channel.seal(b"") {
                Ok(ack) => {
                    permit.send(Out::Frame(ack));
                    self.unacked = 0;
                    self.unacked_bytes = 0;
                    self.ack_due = None;
                    self.last_sent = Instant::now();
                }
                Err(e) => {
                    tracing::warn!(error = %e, "cannot acknowledge");
                    self.ack_due = None;
                }
            },
            Err(_) => self.ack_due = Some(Instant::now() + Duration::from_millis(100)),
        }
    }

    /// Waits for the next record, sending a due acknowledgement or a keepalive meanwhile.
    /// `None` when the peer is gone. Cancel-safe.
    async fn next_record(&mut self) -> Option<Vec<u8>> {
        loop {
            let due = self.ack_due.unwrap_or(self.last_sent + KEEPALIVE);
            tokio::select! {
                r = self.rx.recv() => return r,
                () = tokio::time::sleep_until(due) => self.ack_now(),
            }
        }
    }

    /// Resolves when the peer is gone, or sends something that isn't valid. Used while no
    /// message is expected; acknowledgements keep flowing meanwhile.
    async fn closed(&mut self) {
        while let Some(record) = self.next_record().await {
            if self.accept(&record).is_err() {
                return;
            }
        }
    }
}

impl ClientIo for ChannelIo {
    async fn recv(&mut self) -> anyhow::Result<Option<String>> {
        loop {
            if let Some(msg) = self.inbox.pop_front() {
                return Ok(Some(msg));
            }
            let Some(record) = self.next_record().await else {
                return Ok(None);
            };
            // From here on nothing awaits, so a cancelled recv never loses a message.
            self.accept(&record)?;
        }
    }

    async fn send(&mut self, msg: &ServerMessage) -> anyhow::Result<()> {
        match self.send_json(msg).await {
            Err(e) if e.is::<TooLarge>() => match msg {
                // Without it the device can't go on: end the channel, and say why here.
                ServerMessage::Welcome(_) | ServerMessage::CaughtUp | ServerMessage::Host(_) => {
                    bail!("a message the device needs is too large for one record")
                }
                ServerMessage::Result(r) => {
                    tracing::warn!("a command result too large to send was replaced");
                    let stand_in = rca_proto::CommandResult {
                        id: r.id.clone(),
                        command_id: r.command_id.clone(),
                        ok: false,
                        code: Some("too_large".into()),
                        message: Some("the result is too large to send".into()),
                        data: None,
                    };
                    self.send_json(&ServerMessage::Result(stand_in)).await
                }
                // The device's cursor moves past it: a stand-in keeps the sequence whole.
                ServerMessage::Event(ev) => {
                    tracing::warn!(
                        kind = ev.body.kind(),
                        "an event too large to send was omitted"
                    );
                    let stand_in = rca_proto::Event {
                        body: rca_proto::EventBody::Omitted {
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
            .is_ok_and(|b| b.len() <= rca_proto::handshake::MAX_RECORD_PLAINTEXT);
        let stand_in;
        let msg = match msg {
            ServerMessage::Result(r) if !fits => {
                tracing::warn!("a command result too large to send was replaced");
                stand_in = ServerMessage::Result(rca_proto::CommandResult {
                    id: r.id.clone(),
                    command_id: r.command_id.clone(),
                    ok: false,
                    code: Some("too_large".into()),
                    message: Some("the result is too large to send".into()),
                    data: None,
                });
                &stand_in
            }
            _ => msg,
        };
        self.send_sealed(msg, |frame| Out::Tracked { frame, then })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
