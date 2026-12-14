//! The daemon's connection to its relay (docs/spec/04-transport.md#relay).
//!
//! One WebSocket per daemon. The relay tells which device connections (peers) come and go
//! and forwards their frames. Each peer gets a task that runs the channel handshake and then
//! the application protocol over encrypted records, the same as a local client.
//!
//! Everything a peer task sends to the relay (records, control messages, device lists, its
//! own end) goes through one ordered queue, so the relay sees it in the order it was meant.
//! A separate writer task paces and writes, so a slow write never stops the reading.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use rand_core::OsRng;
use rca_proto::frame::{Control, FLAG_PAIRING, Frame, KIND_CONTROL, KIND_DATA, PeerId};
use rca_proto::handshake::{
    Channel, Ephemeral, HostCheck, HostHandshake, Mode, abort, verify_pairing_proof,
};
use rca_proto::ids::{
    b64, decode_id, encode_id, id_of, parse_pub, relay_auth_message, sha256, sign, unb64,
};
use rca_proto::{ProtoError, ServerMessage, fingerprint};
use tokio::sync::mpsc::OwnedPermit;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout};
use tokio_tungstenite::tungstenite::Message;

use crate::control::{Client, ClientIo, SharedEngine, serve_client};
use crate::engine::check_device_name;
use crate::keys::HostKeys;
use crate::pairing::{PairEvent, PairRequest, PairResponse, PairedHost, Pairing, ticket_hash};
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
/// Messages waiting for the writer.
const WRITE_QUEUE: usize = 64;
/// Messages waiting for room at the writer before the connection is given up.
const BACKLOG_LIMIT: usize = 4096;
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
    /// A device was revoked: end its connections now, whatever the list says by the time
    /// it is uploaded (the device may be paired again meanwhile).
    Disconnect(String),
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
    /// For pairing connections: the hash of the ticket the relay admitted them with.
    ticket: Option<String>,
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

/// A message for the writer. Data for a device is dropped there if the device was revoked
/// after it was queued.
struct WriteItem {
    msg: Message,
    device: Option<String>,
}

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

/// Writes queued messages in order, paced, each within `WRITE_TIMEOUT`.
async fn writer(
    engine: SharedEngine,
    mut sink: SplitSink<Ws, Message>,
    mut rx: mpsc::Receiver<WriteItem>,
) -> anyhow::Result<()> {
    let mut pacer = Pacer::new();
    while let Some(item) = rx.recv().await {
        if let Message::Binary(b) = &item.msg {
            pacer.wait(b.len()).await;
        }
        if let Some(d) = &item.device
            && lock(&engine).device_revoked(d)
        {
            continue;
        }
        timeout(WRITE_TIMEOUT, sink.send(item.msg))
            .await
            .context("writing to the relay timed out")??;
    }
    let _ = timeout(Duration::from_secs(2), sink.close()).await;
    Ok(())
}

/// Waits for room at the writer, then for `next`: work is taken only when it can be written
/// without waiting, so reading from the relay never stops behind a write.
async fn with_room<F: Future>(
    wr: &mpsc::Sender<WriteItem>,
    next: F,
) -> (Option<OwnedPermit<WriteItem>>, F::Output) {
    let permit = wr.clone().reserve_owned().await.ok();
    (permit, next.await)
}

fn list_digest(text: &str) -> String {
    b64(&sha256(&[text.as_bytes()]))
}

struct Link {
    ctx: Arc<RelayCtx>,
    wr: mpsc::Sender<WriteItem>,
    /// Room already reserved at the writer.
    spare: Option<OwnedPermit<WriteItem>>,
    /// Writes waiting for room, in order: the loop hands them over as room frees up, and
    /// takes no new work meanwhile.
    backlog: VecDeque<WriteItem>,
    peers: HashMap<PeerId, Peer>,
    /// Device lists sent and not yet acknowledged: version and digest.
    lists_sent: Vec<(u64, String)>,
    /// Who waits for the relay to hold a list version.
    list_waiters: Vec<(u64, String, oneshot::Sender<bool>)>,
}

impl Link {
    /// Hands a message to the writer without waiting: if there is no room, it waits in the
    /// backlog.
    async fn write_item(&mut self, item: WriteItem) -> anyhow::Result<()> {
        if !self.backlog.is_empty() {
            return self.defer(item);
        }
        if let Some(permit) = self.spare.take() {
            permit.send(item);
            return Ok(());
        }
        match self.wr.try_send(item) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(item)) => self.defer(item),
            Err(mpsc::error::TrySendError::Closed(_)) => bail!("the relay writer stopped"),
        }
    }

    fn defer(&mut self, item: WriteItem) -> anyhow::Result<()> {
        if self.backlog.len() >= BACKLOG_LIMIT {
            bail!("the relay doesn't take writes fast enough");
        }
        self.backlog.push_back(item);
        Ok(())
    }

    async fn control(&mut self, msg: &Control) -> anyhow::Result<()> {
        self.write_item(WriteItem {
            msg: control_frame(msg),
            device: None,
        })
        .await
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
        let digest = list_digest(&list.text);
        if let Some(w) = waiter {
            self.list_waiters.push((list.version, digest.clone(), w));
        }
        self.lists_sent.push((list.version, digest));
        // Peers of devices no longer paired go first: nothing more reaches them.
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
        self.control(&Control::Devices {
            list: list.text,
            sig: b64(&list.sig),
        })
        .await
    }

    /// The relay acknowledged a device list: it holds version `held` with `digest`.
    async fn list_acked(&mut self, held: u64, digest: Option<String>) -> anyhow::Result<()> {
        let Some(digest) = digest else {
            tracing::warn!("the relay acknowledged a device list without its digest; update it");
            return Ok(());
        };
        if self.lists_sent.is_empty() {
            return Ok(());
        }
        let ours = self
            .lists_sent
            .iter()
            .any(|(v, d)| *v == held && *d == digest);
        // Settled by this ack: older lists, and this one. Another list of the same version
        // (sent when the version couldn't be raised) is still to be answered.
        let settled = |v: u64, d: &str| v < held || (v == held && d == digest);
        if ours {
            self.lists_sent.retain(|(v, d)| !settled(*v, d));
            for (_, _, w) in self.list_waiters.extract_if(.., |(v, d, _)| settled(*v, d)) {
                let _ = w.send(true);
            }
        } else if self.lists_sent.iter().all(|(v, _)| *v <= held) {
            // The relay kept a list from an earlier database (newer, or the same version
            // with other contents): move past it.
            tracing::info!(
                held,
                "the relay holds another device list; sending a newer one"
            );
            lock(&self.ctx.engine).raise_list_version(held)?;
            self.lists_sent.clear();
            self.upload_devices(None).await?;
        }
        Ok(())
    }

    fn lists_failed(&mut self) {
        self.lists_sent.clear();
        for (_, _, w) in self.list_waiters.drain(..) {
            let _ = w.send(false);
        }
    }

    /// Handles what a peer task sent.
    async fn out(&mut self, out: Out) -> anyhow::Result<()> {
        match out {
            Out::Data(peer, payload) => {
                let Some(p) = self.peers.get(&peer) else {
                    // Nothing more for a peer that is gone.
                    return Ok(());
                };
                let device = p.device.clone();
                if device
                    .as_deref()
                    .is_some_and(|d| lock(&self.ctx.engine).device_revoked(d))
                {
                    return self.kick(peer).await;
                }
                self.write_item(WriteItem {
                    msg: Message::Binary(Frame::data(peer, payload).encode().into()),
                    device,
                })
                .await
            }
            Out::Control(c) => self.control(&c).await,
            Out::Devices(w) => self.upload_devices(Some(w)).await,
            Out::Done(peer) => {
                if self.peers.contains_key(&peer) {
                    self.kick(peer).await?;
                }
                Ok(())
            }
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
    timeout(
        WRITE_TIMEOUT,
        ws.send(control_frame(&Control::Auth {
            key: Some(b64(&ctx.keys.public())),
            sig: b64(&sig),
        })),
    )
    .await
    .context("writing to the relay timed out")??;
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
    let (sink, mut stream) = ws.split();
    let (wr, wr_rx) = mpsc::channel(WRITE_QUEUE);
    let mut writer = tokio::spawn(writer(ctx.engine.clone(), sink, wr_rx));
    let mut link = Link {
        ctx: ctx.clone(),
        wr,
        spare: None,
        backlog: VecDeque::new(),
        peers: HashMap::new(),
        lists_sent: Vec::new(),
        list_waiters: Vec::new(),
    };
    let result = serve_link(ctx, cmds, &mut link, &mut stream, &mut writer).await;
    writer.abort();
    result
}

async fn serve_link(
    ctx: &Arc<RelayCtx>,
    cmds: &mut mpsc::UnboundedReceiver<LinkCmd>,
    link: &mut Link,
    stream: &mut SplitStream<Ws>,
    writer: &mut JoinHandle<anyhow::Result<()>>,
) -> anyhow::Result<()> {
    link.upload_devices(None).await?;
    if let Some((ticket, left)) = ctx.pairing.open_ticket() {
        link.control(&Control::PairOpen {
            hash: ticket_hash(&ticket),
            ttl: left.as_secs().max(1),
        })
        .await?;
    }

    let wr = link.wr.clone();
    let (out_tx, mut out_rx) = mpsc::channel::<Out>(PEER_QUEUE);
    let mut last_heard = Instant::now();
    let mut ping = tokio::time::interval(PING_EVERY);
    ping.tick().await;
    loop {
        tokio::select! {
            w = &mut *writer => {
                return match w {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(e)) => Err(e),
                    Err(e) => Err(anyhow::anyhow!("the relay writer failed: {e}")),
                };
            }
            msg = stream.next() => {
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
                        Ok(Control::Peer { peer, device, online, pairing, ticket }) => {
                            let Ok(id) = decode_id(&peer) else { continue };
                            if online {
                                link.peers.insert(id, Peer { device, pairing, ticket, tx: None, task: None });
                            } else {
                                link.peers.remove(&id);
                            }
                        }
                        Ok(Control::Ack { what, version, digest }) => {
                            if what.as_deref() == Some("devices")
                                && let Some(v) = version
                            {
                                link.list_acked(v, digest).await?;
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
                            ticket: None,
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
                                ticket: peer.ticket.clone(),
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
            permit = wr.clone().reserve_owned(), if !link.backlog.is_empty() => {
                let permit = permit.map_err(|_| anyhow::anyhow!("the relay writer stopped"))?;
                permit.send(link.backlog.pop_front().expect("not empty"));
            }
            (permit, out) = with_room(&wr, out_rx.recv()), if link.backlog.is_empty() => {
                link.spare = permit;
                if let Some(out) = out {
                    link.out(out).await?;
                }
            }
            (permit, cmd) = with_room(&wr, cmds.recv()), if link.backlog.is_empty() => {
                link.spare = permit;
                match cmd {
                    Some(LinkCmd::Control(c)) => {
                        if let Control::Kick { peer } = &c
                            && let Ok(id) = decode_id(peer)
                        {
                            link.peers.remove(&id);
                        }
                        link.control(&c).await?;
                    }
                    Some(LinkCmd::UploadDevices) => link.upload_devices(None).await?,
                    Some(LinkCmd::Disconnect(device)) => {
                        let peers: Vec<PeerId> = link
                            .peers
                            .iter()
                            .filter(|(_, p)| p.device.as_deref() == Some(device.as_str()))
                            .map(|(id, _)| *id)
                            .collect();
                        for peer in peers {
                            tracing::info!(peer = encode_id(&peer), "disconnecting a revoked device");
                            link.kick(peer).await?;
                        }
                    }
                    // The daemon is going away.
                    None => return Ok(()),
                }
            }
            _ = ping.tick() => {
                if last_heard.elapsed() > SILENCE_LIMIT {
                    bail!("the relay stopped answering");
                }
                // A busy writer is traffic enough.
                let _ = link.wr.try_send(WriteItem { msg: Message::Text("ping".into()), device: None });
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
    /// Ticket hash the relay admitted a pairing connection with.
    ticket: Option<String>,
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
        match mode {
            Mode::Device => {
                if self.pairing || self.device.as_deref() != Some(device_text.as_str()) {
                    return self
                        .refuse("the device id does not match the connection")
                        .await;
                }
                let Some(rec) = lock(&self.ctx.engine).active_device(&device_text) else {
                    return self.refuse("this device is not paired").await;
                };
                let key = parse_pub(&rec.sign_key)?;
                let channel = self.handshake(&m1, &mut rx, HostCheck::Key(&key)).await?;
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
                    ChannelIo::new(&self, channel, rx),
                )
                .await
            }
            Mode::Pairing => {
                if !self.pairing {
                    return self.refuse("pairing must use the pairing endpoint").await;
                }
                let Some((ticket, events)) = self.ctx.pairing.claim(self.ticket.as_deref()) else {
                    return self.refuse("no pairing is waiting; run rca pair").await;
                };
                // From the claim on, however it ends: `rca pair` learns the outcome, and the
                // ticket and its pairing connection are closed (after the device's answer).
                let result = self.pairing(&m1, rx, device_id, &ticket, &events).await;
                let (ok, message) = match &result {
                    Ok(name) => (true, format!("paired {name}")),
                    Err(e) => (false, format!("{e:#}")),
                };
                let _ = events.send(PairEvent::Done { ok, message }).await;
                self.ctx.pairing.close(&ticket);
                let _ = self
                    .send_out(Out::Control(Control::PairClose {
                        hash: Some(ticket_hash(&ticket)),
                    }))
                    .await;
                result.map(|_| ())
            }
        }
    }

    /// Answers M1 and checks M3.
    async fn handshake(
        &self,
        m1: &[u8],
        rx: &mut mpsc::Receiver<Vec<u8>>,
        check: HostCheck<'_>,
    ) -> anyhow::Result<Channel> {
        let (hs, m2) =
            HostHandshake::respond(&self.ctx.keys.sign, m1, Ephemeral::random(&mut OsRng))?;
        self.send_out(Out::Data(self.peer, m2)).await?;
        let m3 = timeout(HANDSHAKE_TIMEOUT, rx.recv())
            .await
            .context("no handshake reply")?
            .context("peer left")?;
        match hs.finish(&m3, check) {
            Ok(c) => Ok(c),
            Err(_) => self
                .refuse("handshake failed")
                .await
                .map(|()| unreachable!()),
        }
    }

    /// The pairing exchange after the claim. Returns the new device's name; the device has
    /// been answered either way once the channel exists.
    async fn pairing(
        &self,
        m1: &[u8],
        mut rx: mpsc::Receiver<Vec<u8>>,
        device_id: rca_proto::ids::Id,
        ticket: &[u8; 32],
        events: &mpsc::Sender<PairEvent>,
    ) -> anyhow::Result<String> {
        let channel = self
            .handshake(m1, &mut rx, HostCheck::Ticket(ticket))
            .await
            .context("the pairing handshake failed (wrong ticket?)")?;
        let mut io = ChannelIo::new(self, channel, rx);
        let result = self.pair_inner(&mut io, device_id, ticket, events).await;
        let response = PairResponse {
            t: "paired".into(),
            ok: result.is_ok(),
            host: result.is_ok().then(|| PairedHost {
                id: self.ctx.keys.id_text(),
                name: lock(&self.ctx.engine).host_name().to_owned(),
                box_key: b64(&self.ctx.keys.box_public()),
            }),
            message: result.as_ref().err().map(|e| format!("{e:#}")),
        };
        let sent = io.send_json(&response).await;
        let enrolled = result?;
        if let Err(e) = sent {
            // The device never learned it was paired: take the enrollment back.
            self.take_back(&enrolled.rec, enrolled.previous).await;
            return Err(e);
        }
        Ok(enrolled.rec.name)
    }

    /// Undoes an enrollment that didn't complete, and tells the relay.
    async fn take_back(&self, rec: &DeviceRec, previous: Option<DeviceRec>) {
        if let Err(u) = lock(&self.ctx.engine).undo_add_device(rec, previous) {
            tracing::error!(error = %u, "cannot take back an unfinished pairing");
        }
        let (tx, _) = oneshot::channel();
        let _ = self.send_out(Out::Devices(tx)).await;
    }

    /// Checks the device's request, asks the user, and adds the device once the relay holds
    /// the new device list.
    async fn pair_inner(
        &self,
        io: &mut ChannelIo,
        device_id: rca_proto::ids::Id,
        ticket: &[u8; 32],
        events: &mpsc::Sender<PairEvent>,
    ) -> anyhow::Result<Enrolled> {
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
        let rec = DeviceRec {
            id: encode_id(&device_id),
            name: name.clone(),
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
        let held = async {
            let (held_tx, held) = oneshot::channel();
            self.send_out(Out::Devices(held_tx)).await?;
            tokio::select! {
                h = timeout(LIST_ACK_TIMEOUT, held) => {
                    anyhow::ensure!(matches!(h, Ok(Ok(true))), "the relay did not confirm the new device list");
                    Ok(())
                }
                _ = io.closed() => bail!("the device left"),
            }
        }
        .await;
        if let Err(e) = held {
            // Not completed: the device's earlier record comes back (or it is revoked).
            self.take_back(&rec, previous).await;
            return Err(e);
        }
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
    out: mpsc::Sender<Out>,
    peer: PeerId,
    /// Messages read early (while sending), not yet returned by `recv`.
    inbox: VecDeque<String>,
    /// Records received and not yet acknowledged, and their size.
    unacked: u64,
    unacked_bytes: usize,
    /// When an ack-only record is due, if any.
    ack_due: Option<Instant>,
}

impl ChannelIo {
    fn new(task: &PeerTask, channel: Channel, rx: mpsc::Receiver<Vec<u8>>) -> Self {
        Self {
            channel,
            rx,
            out: task.out.clone(),
            peer: task.peer,
            inbox: VecDeque::new(),
            unacked: 0,
            unacked_bytes: 0,
            ack_due: None,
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
                p = out.reserve() => break p.map_err(|_| anyhow::anyhow!("relay link closed"))?,
                r = self.rx.recv() => match r {
                    Some(record) => self.accept(&record)?,
                    None => bail!("the device left"),
                },
            }
        };
        let record = self.channel.seal(&bytes)?;
        permit.send(Out::Data(self.peer, record));
        // Every record carries the current ack.
        self.unacked = 0;
        self.unacked_bytes = 0;
        self.ack_due = None;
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

    /// Waits for the next record, sending a due acknowledgement meanwhile. `None` when the
    /// peer is gone. Cancel-safe.
    async fn next_record(&mut self) -> Option<Vec<u8>> {
        loop {
            let due = self.ack_due;
            tokio::select! {
                r = self.rx.recv() => return r,
                () = tokio::time::sleep_until(due.unwrap_or_else(Instant::now)), if due.is_some() => {
                    self.ack_now();
                }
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
