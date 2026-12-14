//! The daemon's connection to its relay (docs/spec/04-transport.md#relay).
//!
//! One WebSocket per daemon. The relay tells which device connections (peers) come and go
//! and forwards their frames. Each peer gets a task that runs the channel handshake and then
//! the application protocol over encrypted records, the same as a local client.
//!
//! Everything a peer task sends to the relay (records, control messages, device lists, its
//! own end) goes through one ordered queue, so the relay sees it in the order it was meant.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use futures_util::{SinkExt, StreamExt};
use rand_core::OsRng;
use rca_proto::frame::{Control, FLAG_PAIRING, Frame, KIND_CONTROL, KIND_DATA, PeerId};
use rca_proto::handshake::{
    Channel, Ephemeral, HostCheck, HostHandshake, Mode, abort, verify_pairing_proof,
};
use rca_proto::ids::{
    b64, decode_id, encode_id, id_of, parse_pub, relay_auth_message, sign, unb64,
};
use rca_proto::{ProtoError, ServerMessage, fingerprint};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout};
use tokio_tungstenite::tungstenite::Message;

use crate::control::{Client, ClientIo, SharedEngine, serve_client};
use crate::engine::check_device_name;
use crate::keys::HostKeys;
use crate::pairing::{PairEvent, PairRequest, PairResponse, PairedHost, Pairing};
use crate::store::DeviceRec;
use crate::util::now_ms;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const PAIR_DECISION_TIMEOUT: Duration = Duration::from_secs(300);
/// A text "ping" the relay answers with "pong" (without waking its object).
const PING_EVERY: Duration = Duration::from_secs(30);
/// Nothing from the relay for this long: the connection is dead.
const SILENCE_LIMIT: Duration = Duration::from_secs(75);
const WRITE_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a new device waits for the relay to confirm the device list.
const LIST_ACK_TIMEOUT: Duration = Duration::from_secs(15);
/// Records a peer may have queued at the daemon before it is disconnected; also the
/// capacity of the outbound queue.
const PEER_QUEUE: usize = 256;
/// Below the relay's budget for a host (500 frames and 16 MiB a second).
const PACE_FRAMES: f64 = 400.0;
const PACE_BYTES: f64 = 12.0 * 1024.0 * 1024.0;
/// Acknowledge after this many records or bytes, or this long after the first unacknowledged
/// record (docs/spec/05-protocol.md#records).
const ACK_EVERY: u64 = 32;
const ACK_BYTES: usize = 1024 * 1024;
const ACK_DELAY: Duration = Duration::from_secs(1);

/// Requests to the relay link from the rest of the daemon.
#[derive(Debug)]
pub enum LinkCmd {
    Control(Control),
    UploadDevices,
}

#[derive(Clone)]
pub struct RelayHandle {
    tx: mpsc::UnboundedSender<LinkCmd>,
}

impl RelayHandle {
    pub fn send(&self, cmd: LinkCmd) {
        let _ = self.tx.send(cmd);
    }
}

pub struct RelayCtx {
    pub engine: SharedEngine,
    pub keys: Arc<HostKeys>,
    /// Base URL, `https://…` (or `http://` for local development).
    pub url: String,
    pub pairing: Pairing,
}

fn lock(engine: &SharedEngine) -> std::sync::MutexGuard<'_, crate::engine::Engine> {
    engine.lock().unwrap_or_else(|e| e.into_inner())
}

/// The WebSocket URL of the daemon's endpoint.
pub fn connect_url(base: &str, path: &str) -> anyhow::Result<String> {
    let mut u = url::Url::parse(base).context("relay.url is not a URL")?;
    let scheme = match u.scheme() {
        "https" | "wss" => "wss",
        "http" | "ws" => "ws",
        s => bail!("relay.url has an unsupported scheme {s}"),
    };
    u.set_scheme(scheme)
        .map_err(|()| anyhow::anyhow!("bad relay.url"))?;
    u.set_path(path);
    Ok(u.to_string())
}

/// Starts the link. It reconnects with backoff until the daemon exits.
pub fn spawn(ctx: Arc<RelayCtx>) -> RelayHandle {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let handle = RelayHandle { tx };
    tokio::spawn(async move {
        let mut backoff = Duration::from_secs(1);
        loop {
            let started = Instant::now();
            match run(&ctx, &mut rx).await {
                Ok(()) => tracing::info!("relay connection closed"),
                Err(e) => tracing::warn!(error = %format!("{e:#}"), "relay connection failed"),
            }
            // Peer tasks ended with the connection; a pairing they were running can't finish.
            ctx.pairing.abandon_claimed();
            if started.elapsed() > Duration::from_secs(60) {
                backoff = Duration::from_secs(1);
            }
            let jitter =
                Duration::from_millis(u64::from(rand_core::RngCore::next_u32(&mut OsRng) % 1000));
            tokio::time::sleep(backoff + jitter).await;
            backoff = (backoff * 2).min(Duration::from_secs(60));
        }
    });
    handle
}

/// What peer tasks send to the relay, in order.
enum Out {
    Data(PeerId, Vec<u8>),
    Control(Control),
    /// Upload the device list; the sender learns whether the relay holds it.
    Devices(oneshot::Sender<bool>),
    /// The peer's task ended: disconnect it.
    Done(PeerId),
}

struct Peer {
    device: Option<String>,
    pairing: bool,
    tx: Option<mpsc::Sender<Vec<u8>>>,
    task: Option<JoinHandle<()>>,
}

impl Drop for Peer {
    fn drop(&mut self) {
        // A device that is gone stops at once, without working through its queued input.
        // A pairing task sees its input end instead, so `rca pair` learns the outcome.
        if !self.pairing
            && let Some(t) = &self.task
        {
            t.abort();
        }
    }
}

fn control_frame(msg: &Control) -> Message {
    Message::Binary(Frame::control([0; 16], msg).encode().into())
}

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Keeps the host's writes within the relay's rate budget.
struct Pacer {
    frames: f64,
    bytes: f64,
    at: Instant,
}

impl Pacer {
    fn new() -> Self {
        Self {
            frames: PACE_FRAMES,
            bytes: PACE_BYTES,
            at: Instant::now(),
        }
    }

    async fn wait(&mut self, size: usize) {
        let size = (size as f64).min(PACE_BYTES);
        loop {
            let now = Instant::now();
            let dt = now.duration_since(self.at).as_secs_f64();
            self.at = now;
            self.frames = (self.frames + dt * PACE_FRAMES).min(PACE_FRAMES);
            self.bytes = (self.bytes + dt * PACE_BYTES).min(PACE_BYTES);
            if self.frames >= 1.0 && self.bytes >= size {
                self.frames -= 1.0;
                self.bytes -= size;
                return;
            }
            let need = ((1.0 - self.frames) / PACE_FRAMES).max((size - self.bytes) / PACE_BYTES);
            tokio::time::sleep(Duration::from_secs_f64(need.max(0.001))).await;
        }
    }
}

struct Link {
    ctx: Arc<RelayCtx>,
    ws: Ws,
    pacer: Pacer,
    peers: HashMap<PeerId, Peer>,
    /// Versions of device lists sent and not yet acknowledged.
    lists_sent: Vec<u64>,
    /// Who waits for the relay to hold a list version.
    list_waiters: Vec<(u64, oneshot::Sender<bool>)>,
}

impl Link {
    async fn write(&mut self, msg: Message) -> anyhow::Result<()> {
        let size = match &msg {
            Message::Binary(b) => b.len(),
            _ => 0,
        };
        self.pacer.wait(size).await;
        timeout(WRITE_TIMEOUT, self.ws.send(msg))
            .await
            .context("writing to the relay timed out")??;
        Ok(())
    }

    async fn control(&mut self, msg: &Control) -> anyhow::Result<()> {
        self.write(control_frame(msg)).await
    }

    async fn kick(&mut self, peer: PeerId) -> anyhow::Result<()> {
        self.peers.remove(&peer);
        self.control(&Control::Kick {
            peer: encode_id(&peer),
        })
        .await
    }

    /// Uploads the signed device list, then disconnects peers of devices no longer in it.
    async fn upload_devices(
        &mut self,
        waiter: Option<oneshot::Sender<bool>>,
    ) -> anyhow::Result<()> {
        let list = lock(&self.ctx.engine).device_list(&self.ctx.keys.sign, &self.ctx.keys.id)?;
        self.lists_sent.push(list.version);
        if let Some(w) = waiter {
            self.list_waiters.push((list.version, w));
        }
        self.control(&Control::Devices {
            list: list.text,
            sig: b64(&list.sig),
        })
        .await?;
        let revoked: Vec<PeerId> = {
            let e = lock(&self.ctx.engine);
            self.peers
                .iter()
                .filter(|(_, p)| {
                    p.device
                        .as_deref()
                        .is_some_and(|d| e.active_device(d).is_none())
                })
                .map(|(id, _)| *id)
                .collect()
        };
        for peer in revoked {
            tracing::info!(peer = encode_id(&peer), "disconnecting a revoked device");
            self.kick(peer).await?;
        }
        Ok(())
    }

    /// The relay acknowledged a device list and holds version `held`.
    async fn list_acked(&mut self, held: u64) -> anyhow::Result<()> {
        if self.lists_sent.contains(&held) {
            self.lists_sent.retain(|v| *v > held);
            for (_, w) in self.list_waiters.extract_if(.., |(v, _)| *v <= held) {
                let _ = w.send(true);
            }
        } else if self.lists_sent.iter().all(|v| *v < held) {
            // The relay keeps a newer list from an earlier database: move past it.
            tracing::info!(
                held,
                "the relay holds a newer device list; sending a newer one"
            );
            lock(&self.ctx.engine).raise_list_version(held)?;
            self.lists_sent.clear();
            self.upload_devices(None).await?;
        }
        Ok(())
    }

    fn lists_failed(&mut self) {
        self.lists_sent.clear();
        for (_, w) in self.list_waiters.drain(..) {
            let _ = w.send(false);
        }
    }
}

async fn run(
    ctx: &Arc<RelayCtx>,
    cmds: &mut mpsc::UnboundedReceiver<LinkCmd>,
) -> anyhow::Result<()> {
    let host_id = ctx.keys.id;
    let url = connect_url(
        &ctx.url,
        &format!("/v1/hosts/{}/connect", encode_id(&host_id)),
    )?;
    let (mut ws, _) = timeout(
        Duration::from_secs(20),
        tokio_tungstenite::connect_async(&url),
    )
    .await
    .context("connecting to the relay timed out")?
    .context("cannot connect to the relay")?;

    // Challenge and auth.
    let challenge = loop {
        match timeout(Duration::from_secs(10), ws.next())
            .await
            .context("no challenge from the relay")?
        {
            Some(Ok(Message::Binary(b))) => {
                if let Ok(Control::Challenge { c }) =
                    Frame::decode(&b).and_then(|f| f.control_msg())
                {
                    break unb64(&c)?;
                }
            }
            Some(Ok(_)) => {}
            Some(Err(e)) => return Err(e.into()),
            None => bail!("the relay closed the connection"),
        }
    };
    let sig = sign(
        &ctx.keys.sign,
        &relay_auth_message(&host_id, &host_id, &challenge),
    );
    ws.send(control_frame(&Control::Auth {
        key: Some(b64(&ctx.keys.public())),
        sig: b64(&sig),
    }))
    .await?;
    loop {
        match timeout(Duration::from_secs(10), ws.next())
            .await
            .context("no answer to auth")?
        {
            Some(Ok(Message::Binary(b))) => match Frame::decode(&b).and_then(|f| f.control_msg()) {
                Ok(Control::Ready { .. }) => break,
                Ok(Control::Error { code, message, .. }) => {
                    bail!(
                        "the relay refused the host: {code} {}",
                        message.unwrap_or_default()
                    )
                }
                _ => {}
            },
            Some(Ok(_)) => {}
            Some(Err(e)) => return Err(e.into()),
            None => bail!("the relay closed the connection during auth"),
        }
    }
    tracing::info!(relay = %ctx.url, "connected to the relay");
    let mut link = Link {
        ctx: ctx.clone(),
        ws,
        pacer: Pacer::new(),
        peers: HashMap::new(),
        lists_sent: Vec::new(),
        list_waiters: Vec::new(),
    };
    link.upload_devices(None).await?;
    if let Some((hash, left)) = ctx.pairing.open_ticket() {
        link.control(&Control::PairOpen {
            hash: b64(&hash),
            ttl: left.as_secs().max(1),
        })
        .await?;
    }

    let (out_tx, mut out_rx) = mpsc::channel::<Out>(PEER_QUEUE);
    let mut last_heard = Instant::now();
    let mut ping = tokio::time::interval(PING_EVERY);
    ping.tick().await;
    loop {
        tokio::select! {
            msg = link.ws.next() => {
                last_heard = Instant::now();
                let bytes = match msg {
                    Some(Ok(Message::Binary(b))) => b,
                    Some(Ok(Message::Close(_))) | None => return Ok(()),
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => return Err(e.into()),
                };
                let frame = match Frame::decode(&bytes) {
                    Ok(f) => f,
                    Err(e) => {
                        tracing::warn!(error = %e, "bad frame from the relay");
                        continue;
                    }
                };
                match frame.kind {
                    KIND_CONTROL => match frame.control_msg() {
                        Ok(Control::Peer { peer, device, online, pairing }) => {
                            let Ok(id) = decode_id(&peer) else { continue };
                            if online {
                                link.peers.insert(id, Peer { device, pairing, tx: None, task: None });
                            } else {
                                link.peers.remove(&id);
                            }
                        }
                        Ok(Control::Ack { what, version }) => {
                            if what.as_deref() == Some("devices")
                                && let Some(v) = version
                            {
                                link.list_acked(v).await?;
                            }
                        }
                        Ok(Control::Error { code, peer, message }) => {
                            if code == "peer_offline" {
                                if let Some(id) = peer.as_deref().and_then(|p| decode_id(p).ok()) {
                                    link.peers.remove(&id);
                                }
                            } else {
                                tracing::warn!(code, message = message.unwrap_or_default(), "relay error");
                                if code == "bad_request" {
                                    // Likely a refused device list: nobody should wait for it.
                                    link.lists_failed();
                                }
                            }
                        }
                        Ok(_) => {}
                        Err(e) => tracing::warn!(error = %e, "bad control message from the relay"),
                    },
                    KIND_DATA => {
                        let pairing_flag = frame.flags & FLAG_PAIRING != 0;
                        let peer = link.peers.entry(frame.peer).or_insert(Peer {
                            device: None,
                            pairing: pairing_flag,
                            tx: None,
                            task: None,
                        });
                        if peer.tx.is_none() {
                            let (tx, rx) = mpsc::channel(PEER_QUEUE);
                            peer.tx = Some(tx);
                            let task = PeerTask {
                                ctx: ctx.clone(),
                                peer: frame.peer,
                                device: peer.device.clone(),
                                pairing: peer.pairing,
                                out: out_tx.clone(),
                            };
                            let out = out_tx.clone();
                            peer.task = Some(tokio::spawn(async move {
                                let id = task.peer;
                                if let Err(e) = task.run(rx).await {
                                    tracing::info!(peer = encode_id(&id), error = %format!("{e:#}"), "device channel ended");
                                }
                                let _ = out.send(Out::Done(id)).await;
                            }));
                        }
                        let tx = peer.tx.as_ref().expect("set above");
                        if tx.try_send(frame.payload).is_err() {
                            // The peer sends faster than its channel is served.
                            link.kick(frame.peer).await?;
                        }
                    }
                    _ => {}
                }
            }
            Some(out) = out_rx.recv() => match out {
                Out::Data(peer, payload) => {
                    // Nothing more for a peer that is gone.
                    if link.peers.contains_key(&peer) {
                        link.write(Message::Binary(Frame::data(peer, payload).encode().into())).await?;
                    }
                }
                Out::Control(c) => link.control(&c).await?,
                Out::Devices(w) => link.upload_devices(Some(w)).await?,
                Out::Done(peer) => {
                    if link.peers.contains_key(&peer) {
                        link.kick(peer).await?;
                    }
                }
            },
            Some(cmd) = cmds.recv() => match cmd {
                LinkCmd::Control(c) => {
                    if let Control::Kick { peer } = &c
                        && let Ok(id) = decode_id(peer)
                    {
                        link.peers.remove(&id);
                    }
                    link.control(&c).await?;
                }
                LinkCmd::UploadDevices => link.upload_devices(None).await?,
            },
            _ = ping.tick() => {
                if last_heard.elapsed() > SILENCE_LIMIT {
                    bail!("the relay stopped answering");
                }
                link.write(Message::Text("ping".into())).await?;
            }
        }
    }
}

struct PeerTask {
    ctx: Arc<RelayCtx>,
    peer: PeerId,
    /// Device id the relay authenticated, for device connections.
    device: Option<String>,
    pairing: bool,
    out: mpsc::Sender<Out>,
}

impl PeerTask {
    async fn send_out(&self, out: Out) -> anyhow::Result<()> {
        self.out
            .send(out)
            .await
            .map_err(|_| anyhow::anyhow!("relay link closed"))
    }

    async fn refuse(&self, why: &str) -> anyhow::Result<()> {
        let _ = self.send_out(Out::Data(self.peer, abort(why))).await;
        bail!("handshake refused: {why}")
    }

    /// Ends the pairing slot if it is still `ticket`'s, and the relay's ticket with it.
    async fn close_pairing(&self, ticket: &[u8; 32]) {
        if self.ctx.pairing.close(ticket) {
            let _ = self.send_out(Out::Control(Control::PairClose)).await;
        }
    }

    async fn run(self, mut rx: mpsc::Receiver<Vec<u8>>) -> anyhow::Result<()> {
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
        // The relay authenticated device connections and marked pairing ones; the handshake
        // must agree with it.
        let (check_key, ticket, events) = match mode {
            Mode::Device => {
                if self.pairing || self.device.as_deref() != Some(device_text.as_str()) {
                    return self
                        .refuse("the device id does not match the connection")
                        .await;
                }
                let Some(rec) = lock(&self.ctx.engine).active_device(&device_text) else {
                    return self.refuse("this device is not paired").await;
                };
                (Some(parse_pub(&rec.sign_key)?), None, None)
            }
            Mode::Pairing => {
                if !self.pairing {
                    return self.refuse("pairing must use the pairing endpoint").await;
                }
                let Some((ticket, events)) = self.ctx.pairing.claim() else {
                    return self.refuse("no pairing is waiting; run rca pair").await;
                };
                (None, Some(ticket), Some(events))
            }
        };
        let (hs, m2) =
            HostHandshake::respond(&self.ctx.keys.sign, &m1, Ephemeral::random(&mut OsRng))?;
        self.send_out(Out::Data(self.peer, m2)).await?;
        let m3 = timeout(HANDSHAKE_TIMEOUT, rx.recv())
            .await
            .context("no handshake reply")?
            .context("peer left")?;
        let check = match (&check_key, &ticket) {
            (Some(k), _) => HostCheck::Key(k),
            (None, Some(t)) => HostCheck::Ticket(t),
            _ => unreachable!("one of them is set"),
        };
        let channel = match hs.finish(&m3, check) {
            Ok(c) => c,
            Err(_) => {
                let refused = self.refuse("handshake failed").await;
                if let (Some(t), Some(ev)) = (&ticket, &events) {
                    let _ = ev.try_send(PairEvent::Done {
                        ok: false,
                        message: "the pairing handshake failed (wrong ticket?)".into(),
                    });
                    self.close_pairing(t).await;
                }
                return refused;
            }
        };
        let mut io = ChannelIo {
            channel,
            rx,
            out: self.out.clone(),
            peer: self.peer,
            unacked: 0,
            unacked_bytes: 0,
            ack_due: None,
        };
        match (ticket, events) {
            (Some(ticket), Some(events)) => self.pair(&mut io, device_id, ticket, events).await,
            _ => {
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
                serve_client(self.ctx.engine.clone(), client, io).await
            }
        }
    }

    async fn pair(
        &self,
        io: &mut ChannelIo,
        device_id: rca_proto::ids::Id,
        ticket: [u8; 32],
        events: mpsc::Sender<PairEvent>,
    ) -> anyhow::Result<()> {
        let result = self.pair_inner(io, device_id, &ticket, &events).await;
        let (ok, message) = match &result {
            Ok(name) => (true, format!("paired {name}")),
            Err(e) => (false, format!("{e:#}")),
        };
        let response = PairResponse {
            t: "paired".into(),
            ok,
            host: ok.then(|| PairedHost {
                id: self.ctx.keys.id_text(),
                name: lock(&self.ctx.engine).host_name().to_owned(),
                box_key: b64(&self.ctx.keys.box_public()),
            }),
            message: (!ok).then(|| message.clone()),
        };
        // In this order on the relay link: the answer, then the end of the ticket (which
        // closes the pairing connection), then the peer's end.
        let sent = io.send_json(&response).await;
        let _ = events.send(PairEvent::Done { ok, message }).await;
        self.close_pairing(&ticket).await;
        sent?;
        result.map(|_| ())
    }

    /// Checks the device's request, asks the user, and adds the device once the relay holds
    /// the new device list. Returns the new device's name.
    async fn pair_inner(
        &self,
        io: &mut ChannelIo,
        device_id: rca_proto::ids::Id,
        ticket: &[u8; 32],
        events: &mpsc::Sender<PairEvent>,
    ) -> anyhow::Result<String> {
        let first = timeout(HANDSHAKE_TIMEOUT, io.recv())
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
        anyhow::ensure!(
            self.ctx.pairing.is_current(ticket),
            "another pairing started meanwhile"
        );
        let id = encode_id(&device_id);
        let rec = DeviceRec {
            id: id.clone(),
            name: name.clone(),
            model,
            sign_key,
            box_key,
            added_at: now_ms(),
            revoked_at: None,
            last_seen_at: None,
        };
        lock(&self.ctx.engine).add_device(rec)?;
        let (held_tx, held) = oneshot::channel();
        self.send_out(Out::Devices(held_tx)).await?;
        if !matches!(timeout(LIST_ACK_TIMEOUT, held).await, Ok(Ok(true))) {
            // The device couldn't connect: don't keep it.
            let _ = lock(&self.ctx.engine).revoke_device(&id);
            bail!("the relay did not confirm the new device list");
        }
        Ok(name)
    }
}

/// The application protocol over one encrypted channel.
pub struct ChannelIo {
    channel: Channel,
    rx: mpsc::Receiver<Vec<u8>>,
    out: mpsc::Sender<Out>,
    peer: PeerId,
    /// Records received and not yet acknowledged, and their size.
    unacked: u64,
    unacked_bytes: usize,
    /// When an ack-only record is due, if any.
    ack_due: Option<Instant>,
}

impl ChannelIo {
    async fn send_json<T: serde::Serialize>(&mut self, msg: &T) -> anyhow::Result<()> {
        let bytes = serde_json::to_vec(msg)?;
        // Room first: a sealed record that never leaves would leave a gap in the sequence.
        let permit = self
            .out
            .reserve()
            .await
            .map_err(|_| anyhow::anyhow!("relay link closed"))?;
        let record = self.channel.seal(&bytes)?;
        permit.send(Out::Data(self.peer, record));
        // Every record carries the current ack.
        self.unacked = 0;
        self.unacked_bytes = 0;
        self.ack_due = None;
        Ok(())
    }

    /// Sends an ack-only record now if there is room, or retries shortly.
    fn ack_now(&mut self) {
        match self.out.try_reserve() {
            Ok(permit) => match self.channel.seal(b"") {
                Ok(ack) => {
                    permit.send(Out::Data(self.peer, ack));
                    self.unacked = 0;
                    self.unacked_bytes = 0;
                    self.ack_due = None;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "cannot acknowledge");
                    self.ack_due = None;
                }
            },
            Err(_) => self.ack_due = Some(Instant::now() + Duration::from_millis(100)),
        }
    }

    /// Resolves when the peer is gone. Consumes nothing the protocol needs: used only while
    /// no message is expected.
    async fn closed(&mut self) {
        while self.rx.recv().await.is_some() {}
    }
}

impl ClientIo for ChannelIo {
    async fn recv(&mut self) -> anyhow::Result<Option<String>> {
        loop {
            let due = self.ack_due;
            let record = tokio::select! {
                r = self.rx.recv() => match r {
                    Some(r) => r,
                    None => return Ok(None),
                },
                () = tokio::time::sleep_until(due.unwrap_or_else(Instant::now)), if due.is_some() => {
                    self.ack_now();
                    continue;
                }
            };
            // From here on nothing awaits, so a cancelled recv never loses a message.
            match self.channel.open(&record)? {
                None => continue,
                Some(pt) if pt.is_empty() => continue,
                Some(pt) => {
                    self.unacked += 1;
                    self.unacked_bytes += record.len();
                    if self.unacked >= ACK_EVERY || self.unacked_bytes >= ACK_BYTES {
                        self.ack_now();
                    } else if self.ack_due.is_none() {
                        self.ack_due = Some(Instant::now() + ACK_DELAY);
                    }
                    return Ok(Some(String::from_utf8(pt).context("message is not UTF-8")?));
                }
            }
        }
    }

    async fn send(&mut self, msg: &ServerMessage) -> anyhow::Result<()> {
        match self.send_json(msg).await {
            Err(e)
                if e.downcast_ref::<ProtoError>()
                    .is_some_and(|p| matches!(p, ProtoError::TooLarge)) =>
            {
                // Chunking arrives later; don't end the channel over one message.
                tracing::warn!("dropped a message too large for one record");
                Ok(())
            }
            r => r,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            connect_url("https://r.example.dev", "/v1/x").unwrap(),
            "wss://r.example.dev/v1/x"
        );
        assert_eq!(
            connect_url("http://127.0.0.1:8787/", "/v1/x").unwrap(),
            "ws://127.0.0.1:8787/v1/x"
        );
        assert!(connect_url("ftp://x", "/").is_err());
    }
}
