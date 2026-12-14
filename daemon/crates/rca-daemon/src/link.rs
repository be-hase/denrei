//! One device connection, whatever path it came by (docs/spec/04-transport.md).
//!
//! A path hands each connection's frames to a [`PeerTask`] and writes the frames it sends.
//! The task runs the channel handshake, then either the application protocol (the same as
//! a local client) or a pairing.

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
use tokio::time::{Instant, timeout};

use crate::control::{Client, ClientIo, SharedEngine, serve_client};
use crate::engine::check_device_name;
use crate::keys::HostKeys;
use crate::pairing::{PairEvent, PairRequest, PairResponse, PairedHost, Pairing};
use crate::store::DeviceRec;
use crate::util::now_ms;

/// Time for the whole handshake (docs/spec/04-transport.md#limits).
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// Time for the first pairing message once the pairing channel exists.
const PAIR_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const PAIR_DECISION_TIMEOUT: Duration = Duration::from_secs(300);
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

/// Runs one connection: `rx` yields its frames, `out` takes the frames to send. The
/// `unauthenticated` permit is released once the handshake has finished. `device` learns
/// which device the connection belongs to, so a revocation can end it.
pub struct PeerTask {
    pub ctx: Arc<LinkCtx>,
    pub out: mpsc::Sender<Vec<u8>>,
    pub unauthenticated: Option<OwnedSemaphorePermit>,
    pub device: Option<oneshot::Sender<String>>,
}

impl PeerTask {
    async fn send(&self, frame: Vec<u8>) -> anyhow::Result<()> {
        self.out
            .send(frame)
            .await
            .map_err(|_| anyhow::anyhow!("the connection closed"))
    }

    async fn refuse(&self, why: &str) -> anyhow::Result<()> {
        let _ = self.send(abort(why)).await;
        bail!("handshake refused: {why}")
    }

    pub async fn run(mut self, mut rx: mpsc::Receiver<Vec<u8>>) -> anyhow::Result<()> {
        let started = Instant::now();
        let m1 = timeout(HANDSHAKE_TIMEOUT, rx.recv())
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
        let device_text = encode_id(&device_id);
        match mode {
            Mode::Device => {
                let Some(rec) = lock(&self.ctx.engine).active_device(&device_text) else {
                    return self.refuse("this device is not paired").await;
                };
                let key = parse_pub(&rec.sign_key)?;
                let channel = self
                    .handshake(&m1, &mut rx, HostCheck::Key(&key), started)
                    .await?;
                if let Some(tx) = self.device.take() {
                    let _ = tx.send(device_text.clone());
                }
                let name = {
                    let mut e = lock(&self.ctx.engine);
                    e.device_seen(&device_text);
                    e.active_device(&device_text)
                        .map(|d| d.name)
                        .unwrap_or(device_text.clone())
                };
                tracing::info!(device = name, "device connected");
                let client = Client {
                    name,
                    paired_id: Some(device_text),
                };
                serve_client(
                    self.ctx.engine.clone(),
                    client,
                    ChannelIo::new(channel, rx, self.out.clone()),
                )
                .await
            }
            Mode::Pairing => {
                let Some((ticket, _)) = self.ctx.pairing.open_ticket() else {
                    return self.refuse("no pairing is waiting; run rca pair").await;
                };
                let channel = self
                    .handshake(&m1, &mut rx, HostCheck::Ticket(&ticket), started)
                    .await
                    .context("the pairing handshake failed (wrong ticket?)")?;
                // Knowledge of the ticket is proven: from here on it is used up, however the
                // pairing ends.
                let Some(events) = self.ctx.pairing.claim(&ticket) else {
                    return self.refuse("another device is pairing").await;
                };
                let result = self.pairing(channel, rx, device_id, &ticket, &events).await;
                let (ok, message) = match &result {
                    Ok(name) => (true, format!("paired {name}")),
                    Err(e) => (false, format!("{e:#}")),
                };
                let _ = events.send(PairEvent::Done { ok, message }).await;
                self.ctx.pairing.close(&ticket);
                result.map(|_| ())
            }
        }
    }

    /// Answers M1 and checks M3, within the handshake deadline counted from `started`.
    async fn handshake(
        &mut self,
        m1: &[u8],
        rx: &mut mpsc::Receiver<Vec<u8>>,
        check: HostCheck<'_>,
        started: Instant,
    ) -> anyhow::Result<Channel> {
        let (hs, m2) =
            HostHandshake::respond(&self.ctx.keys.sign, m1, Ephemeral::random(&mut OsRng))?;
        self.send(m2).await?;
        let left = HANDSHAKE_TIMEOUT.saturating_sub(started.elapsed());
        let m3 = timeout(left, rx.recv())
            .await
            .context("no handshake reply")?
            .context("peer left")?;
        match hs.finish(&m3, check) {
            Ok(c) => {
                // Authenticated: no longer counts against the unauthenticated limit.
                self.unauthenticated = None;
                Ok(c)
            }
            Err(_) => self
                .refuse("handshake failed")
                .await
                .map(|()| unreachable!()),
        }
    }

    /// The pairing exchange on a channel made with the ticket. Returns the new device's name;
    /// the device has been answered either way.
    async fn pairing(
        &self,
        channel: Channel,
        rx: mpsc::Receiver<Vec<u8>>,
        device_id: Id,
        ticket: &[u8; 32],
        events: &mpsc::Sender<PairEvent>,
    ) -> anyhow::Result<String> {
        let mut io = ChannelIo::new(channel, rx, self.out.clone());
        let result = self.pair_inner(&mut io, device_id, ticket, events).await;
        let host = match &result {
            Ok(_) => {
                let mut e = lock(&self.ctx.engine);
                Some(PairedHost {
                    id: self.ctx.keys.id_text(),
                    name: e.host_name().to_owned(),
                    box_key: b64(&self.ctx.keys.box_public()),
                    discovery_key: e.discovery_key().ok().map(|k| b64(&k)),
                })
            }
            Err(_) => None,
        };
        let response = PairResponse {
            t: "paired".into(),
            ok: result.is_ok(),
            host,
            message: result.as_ref().err().map(|e| format!("{e:#}")),
        };
        let sent = io.send_json(&response).await;
        let enrolled = result?;
        if let Err(e) = sent {
            // The device never learned it was paired: take the enrollment back.
            if let Err(u) = lock(&self.ctx.engine).undo_add_device(&enrolled.rec, enrolled.previous)
            {
                tracing::error!(error = %u, "cannot take back an unfinished pairing");
            }
            return Err(e);
        }
        Ok(enrolled.rec.name)
    }

    /// Checks the device's request, asks the user, and adds the device.
    async fn pair_inner(
        &self,
        io: &mut ChannelIo,
        device_id: Id,
        ticket: &[u8; 32],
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
        let rec = DeviceRec {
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
        // Atomic with the ticket check: a newer `rca pair` can't slip in between.
        let previous = self
            .ctx
            .pairing
            .enroll(ticket, || lock(&self.ctx.engine).add_device(rec.clone()))?;
        Ok(Enrolled {
            rec,
            previous,
            _enrolling: enrolling,
        })
    }
}

/// A device added by pairing, with the record it replaced. Holds the enrollment turn until
/// the device has its answer (or the enrollment is taken back).
struct Enrolled {
    rec: DeviceRec,
    previous: Option<DeviceRec>,
    _enrolling: tokio::sync::OwnedMutexGuard<()>,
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
    out: mpsc::Sender<Vec<u8>>,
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
    fn new(channel: Channel, rx: mpsc::Receiver<Vec<u8>>, out: mpsc::Sender<Vec<u8>>) -> Self {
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
        permit.send(record);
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
                    permit.send(ack);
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
            Err(e) if e.is::<TooLarge>() => {
                // Chunking arrives later; don't end the channel over one message.
                tracing::warn!("dropped a message too large for one record");
                Ok(())
            }
            r => r,
        }
    }
}
