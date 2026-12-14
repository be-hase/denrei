//! The daemon's connection to its relay (docs/spec/04-transport.md#relay).
//!
//! One WebSocket per daemon. The relay tells which device connections (peers) come and go
//! and forwards their frames. Each peer gets a task that runs the channel handshake and then
//! the application protocol over encrypted records, the same as a local client.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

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
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

use crate::control::{ClientIo, SharedEngine, serve_client};
use crate::keys::HostKeys;
use crate::pairing::{PairEvent, PairRequest, PairResponse, PairedHost, Pairing};
use crate::store::DeviceRec;
use crate::util::now_ms;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const PAIR_DECISION_TIMEOUT: Duration = Duration::from_secs(300);
const PING_EVERY: Duration = Duration::from_secs(30);
/// Records a peer may have queued at the daemon before it is disconnected.
const PEER_QUEUE: usize = 256;
/// Send an ack-only record when this many records are unacknowledged.
const ACK_EVERY: u64 = 32;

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
    let link = handle.clone();
    tokio::spawn(async move {
        let mut backoff = Duration::from_secs(1);
        loop {
            let started = Instant::now();
            match run(&ctx, &link, &mut rx).await {
                Ok(()) => tracing::info!("relay connection closed"),
                Err(e) => tracing::warn!(error = %format!("{e:#}"), "relay connection failed"),
            }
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

struct Peer {
    device: Option<String>,
    pairing: bool,
    tx: Option<mpsc::Sender<Vec<u8>>>,
}

fn control_frame(msg: &Control) -> Message {
    Message::Binary(Frame::control([0; 16], msg).encode().into())
}

async fn run(
    ctx: &Arc<RelayCtx>,
    link: &RelayHandle,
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
    upload_devices(ctx, &mut ws).await?;
    if let Some((hash, left)) = ctx.pairing.open_ticket() {
        ws.send(control_frame(&Control::PairOpen {
            hash: b64(&hash),
            ttl: left.as_secs().max(1),
        }))
        .await?;
    }

    let (out_tx, mut out_rx) = mpsc::channel::<(PeerId, Vec<u8>)>(PEER_QUEUE);
    let mut peers: HashMap<PeerId, Peer> = HashMap::new();
    let mut ping = tokio::time::interval(PING_EVERY);
    ping.tick().await;
    loop {
        tokio::select! {
            msg = ws.next() => {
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
                                peers.insert(id, Peer { device, pairing, tx: None });
                            } else {
                                peers.remove(&id);
                            }
                        }
                        Ok(Control::Error { code, peer, message }) => {
                            if code == "peer_offline" {
                                if let Some(id) = peer.as_deref().and_then(|p| decode_id(p).ok()) {
                                    peers.remove(&id);
                                }
                            } else if message.as_deref() == Some("stale version") {
                                // The relay already has this device list.
                            } else {
                                tracing::warn!(code, message = message.unwrap_or_default(), "relay error");
                            }
                        }
                        Ok(_) => {}
                        Err(e) => tracing::warn!(error = %e, "bad control message from the relay"),
                    },
                    KIND_DATA => {
                        let pairing_flag = frame.flags & FLAG_PAIRING != 0;
                        let peer = peers.entry(frame.peer).or_insert(Peer { device: None, pairing: pairing_flag, tx: None });
                        if peer.tx.is_none() {
                            let (tx, rx) = mpsc::channel(PEER_QUEUE);
                            peer.tx = Some(tx);
                            let task = PeerTask {
                                ctx: ctx.clone(),
                                link: link.clone(),
                                peer: frame.peer,
                                device: peer.device.clone(),
                                pairing: peer.pairing,
                                out: out_tx.clone(),
                            };
                            tokio::spawn(async move {
                                let peer = encode_id(&task.peer);
                                if let Err(e) = task.run(rx).await {
                                    tracing::info!(peer, error = %format!("{e:#}"), "device channel ended");
                                }
                            });
                        }
                        let tx = peer.tx.as_ref().expect("set above");
                        if tx.try_send(frame.payload).is_err() {
                            // The peer sends faster than its channel is served.
                            peers.remove(&frame.peer);
                            ws.send(control_frame(&Control::Kick { peer: encode_id(&frame.peer) })).await?;
                        }
                    }
                    _ => {}
                }
            }
            Some((peer, payload)) = out_rx.recv() => {
                ws.send(Message::Binary(Frame::data(peer, payload).encode().into())).await?;
            }
            Some(cmd) = cmds.recv() => match cmd {
                LinkCmd::Control(c) => {
                    if let Control::Kick { peer } = &c
                        && let Ok(id) = decode_id(peer)
                    {
                        peers.remove(&id);
                    }
                    ws.send(control_frame(&c)).await?;
                }
                LinkCmd::UploadDevices => upload_devices(ctx, &mut ws).await?,
            },
            _ = ping.tick() => {
                ws.send(Message::Ping(Vec::new().into())).await?;
            }
        }
    }
}

async fn upload_devices<S>(ctx: &RelayCtx, ws: &mut S) -> anyhow::Result<()>
where
    S: SinkExt<Message> + Unpin,
    S::Error: std::error::Error + Send + Sync + 'static,
{
    let list = lock(&ctx.engine).device_list(&ctx.keys.sign, &ctx.keys.id)?;
    ws.send(control_frame(&Control::Devices {
        list: list.text,
        sig: b64(&list.sig),
    }))
    .await?;
    Ok(())
}

struct PeerTask {
    ctx: Arc<RelayCtx>,
    link: RelayHandle,
    peer: PeerId,
    /// Device id the relay authenticated, for device connections.
    device: Option<String>,
    pairing: bool,
    out: mpsc::Sender<(PeerId, Vec<u8>)>,
}

impl PeerTask {
    async fn send_raw(&self, bytes: Vec<u8>) -> anyhow::Result<()> {
        self.out
            .send((self.peer, bytes))
            .await
            .map_err(|_| anyhow::anyhow!("relay link closed"))
    }

    async fn refuse(&self, why: &str) -> anyhow::Result<()> {
        let _ = self.send_raw(abort(why)).await;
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
        self.send_raw(m2).await?;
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
                if let (Some(t), Some(ev)) = (&ticket, &events) {
                    self.ctx.pairing.close(t);
                    self.link.send(LinkCmd::Control(Control::PairClose));
                    let _ = ev.try_send(PairEvent::Done {
                        ok: false,
                        message: "the pairing handshake failed (wrong ticket?)".into(),
                    });
                }
                return self.refuse("handshake failed").await;
            }
        };
        let mut io = ChannelIo {
            channel,
            rx,
            out: self.out.clone(),
            peer: self.peer,
            unacked: 0,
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
                serve_client(self.ctx.engine.clone(), name, io).await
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
        let result = self.pair_inner(io, device_id, &events).await;
        self.ctx.pairing.close(&ticket);
        self.link.send(LinkCmd::Control(Control::PairClose));
        let (ok, message) = match &result {
            Ok(name) => (true, format!("paired {name}")),
            Err(e) => (false, format!("{e:#}")),
        };
        let _ = events
            .send(PairEvent::Done {
                ok,
                message: message.clone(),
            })
            .await;
        let response = PairResponse {
            t: "paired".into(),
            ok,
            host: ok.then(|| PairedHost {
                id: self.ctx.keys.id_text(),
                name: lock(&self.ctx.engine).host_name().to_owned(),
                box_key: b64(&self.ctx.keys.box_public()),
            }),
            message: (!ok).then_some(message),
        };
        io.send_json(&response).await?;
        // Let the device read the answer, then end the pairing connection.
        tokio::time::sleep(Duration::from_secs(2)).await;
        self.link.send(LinkCmd::Control(Control::Kick {
            peer: encode_id(&self.peer),
        }));
        result.map(|_| ())
    }

    /// Checks the device's request and asks the user. Returns the new device's name.
    async fn pair_inner(
        &self,
        io: &mut ChannelIo,
        device_id: rca_proto::ids::Id,
        events: &mpsc::Sender<PairEvent>,
    ) -> anyhow::Result<String> {
        let first = timeout(HANDSHAKE_TIMEOUT, io.recv())
            .await
            .context("no pair request")??
            .context("the device left")?;
        let req: PairRequest = serde_json::from_str(&first).context("bad pair request")?;
        anyhow::ensure!(req.t == "pair", "expected a pair request");
        let name = req.name.trim().to_owned();
        anyhow::ensure!(
            !name.is_empty() && name.chars().count() <= 64,
            "a device name has 1 to 64 characters"
        );
        let model: String = req.model.chars().take(64).collect();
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
        lock(&self.ctx.engine).add_device(rec)?;
        self.link.send(LinkCmd::UploadDevices);
        Ok(name)
    }
}

/// The application protocol over one encrypted channel.
pub struct ChannelIo {
    channel: Channel,
    rx: mpsc::Receiver<Vec<u8>>,
    out: mpsc::Sender<(PeerId, Vec<u8>)>,
    peer: PeerId,
    unacked: u64,
}

impl ChannelIo {
    async fn send_json<T: serde::Serialize>(&mut self, msg: &T) -> anyhow::Result<()> {
        let bytes = serde_json::to_vec(msg)?;
        let record = self.channel.seal(&bytes)?;
        self.unacked = 0;
        self.out
            .send((self.peer, record))
            .await
            .map_err(|_| anyhow::anyhow!("relay link closed"))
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
            let Some(record) = self.rx.recv().await else {
                return Ok(None);
            };
            // From here on nothing awaits, so a cancelled recv never loses a message.
            match self.channel.open(&record)? {
                None => continue,
                Some(pt) if pt.is_empty() => continue,
                Some(pt) => {
                    self.unacked += 1;
                    if self.unacked >= ACK_EVERY
                        && let Ok(ack) = self.channel.seal(b"")
                    {
                        self.unacked = 0;
                        let _ = self.out.try_send((self.peer, ack));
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
