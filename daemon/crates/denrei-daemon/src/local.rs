//! The local path: a TCP listener announced with Bonjour (docs/spec/04-transport.md#local-path).

pub(crate) mod lan;

use std::collections::{BTreeMap, HashMap};
use std::net::{Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use denrei_proto::local::{
    SERVICE_TYPE, day_of, discovery_tag, encode_frame, pairing_tag, take_frame,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::task::{AbortHandle, JoinHandle};
use tokio::time::{Instant, timeout, timeout_at};

use crate::bonjour::Registration;
use crate::channels::Moved;
use crate::link::{HANDSHAKE_TIMEOUT, LinkCtx, Out, PEER_QUEUE, PeerTask};

/// Connections that haven't finished the handshake (docs/spec/04-transport.md#limits).
const MAX_UNAUTHENTICATED: usize = 16;
/// A connection that hears nothing for this long is closed.
const SILENCE: Duration = Duration::from_secs(45);
/// Time to write one frame.
const WRITE_TIMEOUT: Duration = Duration::from_secs(20);
/// How often the announced tags are checked when nothing else changed.
const RETAG_EVERY: Duration = Duration::from_secs(30);
/// How long a tag whose registration failed waits before it is tried again.
const RETRY_AFTER: Duration = Duration::from_secs(60);
/// Yesterday's tag is announced this long into the day.
const YESTERDAY_GRACE: u64 = 3600;

/// The running local path.
#[derive(Clone)]
pub struct LocalHandle {
    inner: Arc<Inner>,
}

struct Inner {
    port: u16,
    next_id: AtomicU64,
    conns: Mutex<HashMap<u64, Conn>>,
    retag: Notify,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    /// Held by every connection and registration task, so shutdown can wait for them.
    live: Arc<()>,
}

struct Conn {
    device: Option<String>,
    abort: AbortHandle,
}

impl Inner {
    fn conns(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Conn>> {
        self.conns.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl LocalHandle {
    /// The TCP port the listener is bound to.
    pub fn port(&self) -> u16 {
        self.inner.port
    }

    /// Ends every connection of `device`. Call it with the engine locked, right after the
    /// revocation (see [`crate::link::Register`]).
    pub fn disconnect(&self, device: &str) {
        for c in self.inner.conns().values() {
            if c.device.as_deref() == Some(device) {
                c.abort.abort();
            }
        }
    }

    /// The discovery key changed: announce the new tags.
    pub fn retag(&self) {
        self.inner.retag.notify_one();
    }

    /// Stops listening and announcing, and ends every connection.
    pub async fn shutdown(&self) {
        let tasks =
            std::mem::take(&mut *self.inner.tasks.lock().unwrap_or_else(|e| e.into_inner()));
        for t in &tasks {
            t.abort();
        }
        for t in tasks {
            let _ = t.await;
        }
        for c in self.inner.conns().values() {
            c.abort.abort();
        }
        // Until their guards have run (a pairing taken back, a registration withdrawn).
        let until = Instant::now() + Duration::from_secs(5);
        while Arc::strong_count(&self.inner.live) > 1 && Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// Binds the listener and starts accepting and announcing. With `port` 0, the port used
/// last time is tried first, so a device can come back to a known address.
pub fn start(ctx: Arc<LinkCtx>, port: u16) -> anyhow::Result<LocalHandle> {
    let last = (port == 0)
        .then(|| {
            ctx.engine
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .last_local_port()
        })
        .flatten();
    let listener = match last.map(bind) {
        Some(Ok(l)) => l,
        _ => bind(port).with_context(|| format!("cannot listen on TCP port {port}"))?,
    };
    let port = listener.local_addr()?.port();
    {
        // Before the first connection: its `welcome` lists the addresses with the port.
        let mut e = ctx.engine.lock().unwrap_or_else(|e| e.into_inner());
        e.set_last_local_port(port);
        e.set_local_port(port);
    }
    let inner = Arc::new(Inner {
        port,
        next_id: AtomicU64::new(0),
        conns: Mutex::new(HashMap::new()),
        retag: Notify::new(),
        tasks: Mutex::new(Vec::new()),
        live: Arc::new(()),
    });
    let tasks = vec![
        tokio::spawn(accept_loop(listener, ctx.clone(), inner.clone())),
        tokio::spawn(announce(ctx, inner.clone())),
    ];
    *inner.tasks.lock().unwrap_or_else(|e| e.into_inner()) = tasks;
    tracing::info!(port, "local path listening");
    Ok(LocalHandle { inner })
}

/// All interfaces, IPv6 and IPv4 on one socket. Peers from beyond the local network are
/// turned away at accept ([`lan`]).
fn bind(port: u16) -> std::io::Result<TcpListener> {
    let socket = TcpSocket::new_v6()?;
    dual_stack(&socket)?;
    socket.set_reuseaddr(true)?;
    socket.bind(SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)))?;
    socket.listen(64)
}

/// Turns `IPV6_V6ONLY` off, which tokio's socket doesn't expose.
fn dual_stack(socket: &TcpSocket) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let off: libc::c_int = 0;
    // SAFETY: a valid socket descriptor and an int option of the right size.
    let r = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::IPPROTO_IPV6,
            libc::IPV6_V6ONLY,
            (&raw const off).cast(),
            size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if r == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

async fn accept_loop(listener: TcpListener, ctx: Arc<LinkCtx>, inner: Arc<Inner>) {
    let unauthenticated = Arc::new(Semaphore::new(MAX_UNAUTHENTICATED));
    let mut gate = lan::Gate::new();
    loop {
        let (stream, addr) = match listener.accept().await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "accept failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        // Closed without reading anything, and before it takes a place in the handshake.
        if !gate.admits(addr.ip(), Instant::now()) {
            drop(stream);
            continue;
        }
        // The handshake deadline counts from here.
        let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
        let Ok(permit) = unauthenticated.clone().try_acquire_owned() else {
            tracing::debug!(%addr, "too many connections in the handshake; refused");
            continue;
        };
        let _ = stream.set_nodelay(true);
        let id = inner.next_id.fetch_add(1, Ordering::Relaxed);
        // Registered before the task can end and remove itself.
        let mut conns = inner.conns();
        let task = tokio::spawn(serve_conn(
            ctx.clone(),
            inner.clone(),
            id,
            stream,
            permit,
            deadline,
        ));
        conns.insert(
            id,
            Conn {
                device: None,
                abort: task.abort_handle(),
            },
        );
    }
}

async fn serve_conn(
    ctx: Arc<LinkCtx>,
    inner: Arc<Inner>,
    id: u64,
    stream: TcpStream,
    permit: OwnedSemaphorePermit,
    deadline: Instant,
) {
    /// Removes the connection from the registry however the task ends.
    struct Registered(Arc<Inner>, u64);
    impl Drop for Registered {
        fn drop(&mut self) {
            self.0.conns().remove(&self.1);
        }
    }
    // Dropped last, after the guards of the connection's task.
    let _live = inner.live.clone();
    let _registered = Registered(inner.clone(), id);

    let (rd, wr) = stream.into_split();
    let (in_tx, in_rx) = mpsc::channel(PEER_QUEUE);
    let (out_tx, out_rx) = mpsc::channel(PEER_QUEUE);
    let registry = inner.clone();
    let moved = Moved::default();
    let peer = PeerTask {
        ctx,
        out: out_tx,
        moved: moved.clone(),
        deadline,
        unauthenticated: Some(permit),
        register: Some(Box::new(move |device: &str| {
            if let Some(c) = registry.conns().get_mut(&id) {
                c.device = Some(device.to_owned());
            }
        })),
        expect: None,
    };
    // At the end of the stream the reader drops its sender, and the peer sees the end of
    // input. A silent or broken connection ends at once.
    let reader = async {
        match read_frames(rd, in_tx).await {
            Ok(()) => std::future::pending::<anyhow::Error>().await,
            Err(e) => e,
        }
    };
    let session = async {
        let mut writer = std::pin::pin!(write_frames(wr, out_rx, moved));
        tokio::select! {
            r = peer.run(in_rx) => {
                // What the peer queued last (a refusal, a final answer) still goes out.
                let _ = timeout(WRITE_TIMEOUT, &mut writer).await;
                r
            }
            // Writing failed: the peer task is dropped, and its guards clean up.
            r = &mut writer => r.and(Err(anyhow::anyhow!("the connection closed"))),
        }
    };
    tokio::select! {
        r = session => if let Err(e) = r {
            tracing::debug!(error = %format!("{e:#}"), "local connection ended");
        },
        e = reader => {
            tracing::debug!(error = %format!("{e:#}"), "local connection read failed");
        }
    }
}

/// Reads frames until the end of the stream. Fails when nothing was heard for
/// [`SILENCE`], or a frame took longer than that to arrive whole.
pub(crate) async fn read_frames(
    mut rd: OwnedReadHalf,
    tx: mpsc::Sender<Vec<u8>>,
) -> anyhow::Result<()> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    let mut last_heard = Instant::now();
    let mut partial_since: Option<Instant> = None;
    loop {
        while let Some(frame) = take_frame(&mut buf)? {
            if tx.send(frame).await.is_err() {
                return Ok(());
            }
            partial_since = None;
        }
        if buf.is_empty() {
            partial_since = None;
        } else if partial_since.is_none() {
            partial_since = Some(Instant::now());
        }
        let deadline = partial_since.map_or(last_heard, |p| p.min(last_heard)) + SILENCE;
        let n = timeout_at(deadline, rd.read(&mut chunk))
            .await
            .with_context(|| format!("silent for {}s", SILENCE.as_secs()))??;
        // Bytes that arrive only after the deadline are late all the same.
        anyhow::ensure!(
            Instant::now() <= deadline,
            "silent for {}s",
            SILENCE.as_secs()
        );
        if n == 0 {
            return Ok(());
        }
        last_heard = Instant::now();
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// Writes what the peer queues, until it stops, or its channel moved to another
/// connection: what is still queued then is dropped.
async fn write_frames(
    mut wr: OwnedWriteHalf,
    mut rx: mpsc::Receiver<Out>,
    moved: Moved,
) -> anyhow::Result<()> {
    while let Some(out) = rx.recv().await {
        if moved.is_set() {
            break;
        }
        match out {
            Out::Frame(payload) => {
                let frame = encode_frame(&payload)?;
                timeout(WRITE_TIMEOUT, wr.write_all(&frame))
                    .await
                    .context("a write stalled")??;
            }
            Out::Commit {
                frame,
                deadline,
                then,
                done,
            } => {
                // Its sender gave up: dropping `then` undoes what it would commit, and the
                // connection closes rather than send the frame.
                anyhow::ensure!(
                    !done.is_closed() && Instant::now() < deadline,
                    "a final answer was not written in time"
                );
                let frame = encode_frame(&frame)?;
                timeout_at(deadline, wr.write_all(&frame))
                    .await
                    .context("a final answer stalled")??;
                then();
                let _ = done.send(());
            }
        }
    }
    let _ = wr.shutdown().await;
    Ok(())
}

/// The tags to announce now: today's and, early in the day, yesterday's, plus the pairing
/// tag while a ticket is open.
fn wanted_tags(
    discovery_key: Option<&[u8; 32]>,
    ticket: Option<&[u8; 32]>,
    now: u64,
) -> Vec<String> {
    let mut tags = Vec::new();
    if let Some(key) = discovery_key {
        let day = day_of(now);
        tags.push(discovery_tag(key, day));
        if now % 86_400 < YESTERDAY_GRACE && day > 0 {
            tags.push(discovery_tag(key, day - 1));
        }
    }
    if let Some(t) = ticket {
        tags.push(pairing_tag(t));
    }
    tags
}

/// A registration followed by its own task; unregistered when dropped.
struct Announced(JoinHandle<()>);

impl Drop for Announced {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn announce(ctx: Arc<LinkCtx>, inner: Arc<Inner>) {
    let mut registered: BTreeMap<String, Announced> = BTreeMap::new();
    let mut retry_at: HashMap<String, Instant> = HashMap::new();
    let (failed_tx, mut failed_rx) = mpsc::unbounded_channel::<String>();
    loop {
        let key = ctx
            .engine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .discovery_key();
        let key = match key {
            Ok(k) => Some(k),
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "no discovery key");
                None
            }
        };
        let ticket = ctx.pairing.open_ticket();
        let wanted = wanted_tags(
            key.as_ref(),
            ticket.as_ref().map(|(t, _)| t),
            (crate::util::now_ms() / 1000).max(0) as u64,
        );
        registered.retain(|tag, _| wanted.contains(tag));
        let now = Instant::now();
        retry_at.retain(|_, at| *at > now);
        for tag in wanted {
            if registered.contains_key(&tag) || retry_at.contains_key(&tag) {
                continue;
            }
            // The registration's thread holds `live` until it has withdrawn the tag.
            match Registration::new(&tag, SERVICE_TYPE, inner.port, inner.live.clone()) {
                Ok(mut r) => {
                    let failed = failed_tx.clone();
                    let name = tag.clone();
                    let task = tokio::spawn(async move {
                        let e = r.run().await;
                        tracing::warn!(error = %format!("{e:#}"), tag = name, "a Bonjour tag is not announced");
                        let _ = failed.send(name);
                    });
                    registered.insert(tag, Announced(task));
                }
                Err(e) => {
                    tracing::warn!(error = %format!("{e:#}"), "cannot announce the local path");
                    retry_at.insert(tag, now + RETRY_AFTER);
                }
            }
        }
        // Until something changes: the discovery key, the pairing slot, the ticket's
        // expiry, a failed registration, or the time of day.
        let next = ticket.map_or(RETAG_EVERY, |(_, left)| left.min(RETAG_EVERY));
        tokio::select! {
            () = inner.retag.notified() => {}
            () = ctx.pairing.wait_changed() => {}
            Some(tag) = failed_rx.recv() => {
                registered.remove(&tag);
                retry_at.insert(tag, Instant::now() + RETRY_AFTER);
            }
            () = tokio::time::sleep(next) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_over_the_day() {
        let key = [1u8; 32];
        let day = 20_000u64;
        let start = day * 86_400;
        let early = wanted_tags(Some(&key), None, start + 10);
        assert_eq!(
            early,
            vec![discovery_tag(&key, day), discovery_tag(&key, day - 1)]
        );
        let later = wanted_tags(Some(&key), Some(&[2; 32]), start + 3600);
        assert_eq!(later, vec![discovery_tag(&key, day), pairing_tag(&[2; 32])]);
        assert!(wanted_tags(None, None, start).is_empty());
    }
}
