//! The local path: a TCP listener announced with Bonjour (docs/spec/04-transport.md#local-path).

use std::collections::{BTreeMap, HashMap};
use std::net::{Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use rca_proto::local::{
    MAX_FRAME, SERVICE_TYPE, day_of, discovery_tag, encode_frame, frame_len, pairing_tag,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::{Notify, Semaphore, mpsc, oneshot};
use tokio::task::AbortHandle;
use tokio::time::timeout;

use crate::bonjour::Registration;
use crate::link::{LinkCtx, PEER_QUEUE, PeerTask};

/// Connections that haven't finished the handshake (docs/spec/04-transport.md#limits).
const MAX_UNAUTHENTICATED: usize = 16;
/// A connection that hears nothing for this long is closed.
const SILENCE: Duration = Duration::from_secs(45);
/// Time to write one frame.
const WRITE_TIMEOUT: Duration = Duration::from_secs(20);
/// How often the announced tags are checked when nothing else changed.
const RETAG_EVERY: Duration = Duration::from_secs(30);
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

    /// Ends every connection of `device`.
    pub fn disconnect(&self, device: &str) {
        for c in self.inner.conns().values() {
            if c.device.as_deref() == Some(device) {
                c.abort.abort();
            }
        }
    }

    /// The tags to announce may have changed (a pairing ticket, a new discovery key).
    pub fn retag(&self) {
        self.inner.retag.notify_one();
    }
}

/// Binds the listener and starts accepting and announcing.
pub fn start(ctx: Arc<LinkCtx>, port: u16) -> anyhow::Result<LocalHandle> {
    let listener = bind(port).with_context(|| format!("cannot listen on TCP port {port}"))?;
    let port = listener.local_addr()?.port();
    let inner = Arc::new(Inner {
        port,
        next_id: AtomicU64::new(0),
        conns: Mutex::new(HashMap::new()),
        retag: Notify::new(),
    });
    tokio::spawn(accept_loop(listener, ctx.clone(), inner.clone()));
    tokio::spawn(announce(ctx, inner.clone()));
    tracing::info!(port, "local path listening");
    Ok(LocalHandle { inner })
}

/// All interfaces, IPv6 and IPv4 on one socket.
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
    loop {
        let (stream, addr) = match listener.accept().await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "accept failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let Ok(permit) = unauthenticated.clone().try_acquire_owned() else {
            tracing::debug!(%addr, "too many connections in the handshake; refused");
            continue;
        };
        let _ = stream.set_nodelay(true);
        let id = inner.next_id.fetch_add(1, Ordering::Relaxed);
        // Registered before the task can end and remove itself.
        let mut conns = inner.conns();
        let task = tokio::spawn(serve_conn(ctx.clone(), inner.clone(), id, stream, permit));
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
    permit: tokio::sync::OwnedSemaphorePermit,
) {
    /// Removes the connection from the registry however the task ends.
    struct Registered(Arc<Inner>, u64);
    impl Drop for Registered {
        fn drop(&mut self) {
            self.0.conns().remove(&self.1);
        }
    }
    let _registered = Registered(inner.clone(), id);

    let (rd, wr) = stream.into_split();
    let (in_tx, in_rx) = mpsc::channel(PEER_QUEUE);
    let (out_tx, out_rx) = mpsc::channel(PEER_QUEUE);
    let (dev_tx, dev_rx) = oneshot::channel::<String>();
    let peer = PeerTask {
        ctx,
        out: out_tx,
        unauthenticated: Some(permit),
        device: Some(dev_tx),
    };
    let register = async {
        if let Ok(device) = dev_rx.await
            && let Some(c) = inner.conns().get_mut(&id)
        {
            c.device = Some(device);
        }
        std::future::pending::<()>().await
    };
    // The reader ends by dropping its sender: the peer then sees the end of input.
    let reader = async {
        if let Err(e) = read_frames(rd, in_tx).await {
            tracing::debug!(error = %e, "local connection read ended");
        }
        std::future::pending::<()>().await
    };
    let session = async {
        let mut writer = std::pin::pin!(write_frames(wr, out_rx));
        tokio::select! {
            r = peer.run(in_rx) => {
                // What the peer queued last (a refusal, a final answer) still goes out.
                let _ = timeout(WRITE_TIMEOUT, &mut writer).await;
                r
            }
            r = &mut writer => r.and(Err(anyhow::anyhow!("the connection closed"))),
        }
    };
    tokio::select! {
        r = session => if let Err(e) = r {
            tracing::debug!(error = %format!("{e:#}"), "local connection ended");
        },
        () = reader => {}
        () = register => {}
    }
}

async fn read_frames(mut rd: OwnedReadHalf, tx: mpsc::Sender<Vec<u8>>) -> anyhow::Result<()> {
    loop {
        let mut header = [0u8; 4];
        match timeout(SILENCE, rd.read_exact(&mut header)).await {
            Err(_) => anyhow::bail!("silent for {}s", SILENCE.as_secs()),
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            Ok(r) => r?,
        };
        let len = frame_len(header)?;
        debug_assert!(len <= MAX_FRAME);
        let mut payload = vec![0u8; len];
        timeout(SILENCE, rd.read_exact(&mut payload))
            .await
            .context("a frame stalled")??;
        if tx.send(payload).await.is_err() {
            return Ok(());
        }
    }
}

async fn write_frames(
    mut wr: OwnedWriteHalf,
    mut rx: mpsc::Receiver<Vec<u8>>,
) -> anyhow::Result<()> {
    while let Some(payload) = rx.recv().await {
        let frame = encode_frame(&payload)?;
        timeout(WRITE_TIMEOUT, wr.write_all(&frame))
            .await
            .context("a write stalled")??;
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

async fn announce(ctx: Arc<LinkCtx>, inner: Arc<Inner>) {
    let mut registered: BTreeMap<String, Registration> = BTreeMap::new();
    let mut warned = false;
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
        let ticket = ctx.pairing.open_ticket().map(|(t, _)| t);
        let wanted = wanted_tags(
            key.as_ref(),
            ticket.as_ref(),
            (crate::util::now_ms() / 1000).max(0) as u64,
        );
        registered.retain(|tag, _| wanted.contains(tag));
        for tag in wanted {
            if registered.contains_key(&tag) {
                continue;
            }
            match Registration::new(&tag, SERVICE_TYPE, inner.port) {
                Ok(r) => {
                    registered.insert(tag, r);
                    warned = false;
                }
                Err(e) if !warned => {
                    tracing::warn!(error = %format!("{e:#}"), "cannot announce the local path");
                    warned = true;
                }
                Err(_) => {}
            }
        }
        tokio::select! {
            () = inner.retag.notified() => {}
            () = tokio::time::sleep(RETAG_EVERY) => {}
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
