//! A hub's relayed attempts (docs/spec/04-transport.md#through-a-hub): the data channel of
//! an attempt a device asked to forward, joined to a TCP connection to the target Mac on this
//! network. Frames pass unchanged and unread; the device and the target run the channel
//! handshake and the records end to end.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use denrei_rtc::AttemptId;
use tokio::io::AsyncWriteExt;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpSocket, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, timeout};

use super::Backend;
use super::session::{SEND_WINDOW, SILENCE, WRITE_TIMEOUT, queue, written_up_to};
use crate::channels::Moved;
use crate::local::lan::{self, Net};

/// A TCP connection to the target is made within this, at the check and at the relay.
pub const CONNECT_WITHIN: Duration = Duration::from_secs(2);

/// Whether `addr` may be forwarded to: inside the prefix of one of this Mac's interfaces,
/// neither loopback, link-local nor unspecified, not one of its own addresses, and with a
/// port.
pub fn forwardable(addr: SocketAddr, nets: &[Net]) -> bool {
    let ip = addr.ip().to_canonical();
    let special = match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback() || v4.is_link_local() || v4.is_unspecified() || v4.is_multicast()
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unicast_link_local()
                || v6.is_unspecified()
                || v6.is_multicast()
        }
    };
    addr.port() != 0 && !special && !nets.iter().any(|n| n.own() == ip) && lan::is_local(ip, nets)
}

/// Whether a connection that reached `target` from `local` went out on the interface whose
/// prefix takes in the target, with the interfaces as they are now: not through a route to
/// a VPN or a router.
pub fn routed(target: IpAddr, local: IpAddr, nets: &[Net]) -> bool {
    let (target, local) = (target.to_canonical(), local.to_canonical());
    nets.iter().any(|n| n.own() == local && n.contains(target))
}

/// What decides whether an address may be forwarded to: [`forwardable`] with this Mac's
/// interfaces, or a stand-in in tests.
pub type Check = Arc<dyn Fn(SocketAddr) -> bool + Send + Sync>;

/// A TCP connection to `addr`, made within [`CONNECT_WITHIN`] out of the interface whose
/// prefix takes it in (the longest such prefix), with the interfaces as they are now, and
/// to it directly, past every route. The address is checked again first: the interfaces
/// may have changed since the offer.
pub(crate) async fn connect(addr: SocketAddr, check: &Check) -> anyhow::Result<TcpStream> {
    let addr = SocketAddr::new(addr.ip().to_canonical(), addr.port());
    anyhow::ensure!(check(addr), "the address isn't one to forward to");
    let nets = lan::interface_nets();
    let own = nets
        .iter()
        .filter(|n| n.contains(addr.ip()))
        .max_by_key(|n| n.len())
        .map(Net::own)
        .context("no interface on the target's network")?;
    let socket = if addr.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    socket.bind(SocketAddr::new(own, 0))?;
    bind_to_interface(&socket, own)?;
    // Only a host on the interface's own link is reached: no gateway carries it.
    set_option(&socket, libc::SOL_SOCKET, libc::SO_DONTROUTE, 1)
        .context("keeping the connection off routes")?;
    let stream = timeout(CONNECT_WITHIN, socket.connect(addr))
        .await
        .context("no connection in time")??;
    let local = stream.local_addr()?.ip();
    anyhow::ensure!(
        routed(addr.ip(), local, &lan::interface_nets()),
        "the connection went out from {local}, off the target's network"
    );
    Ok(stream)
}

/// Keeps the socket's packets on the interface that has address `own`, whatever the routes
/// say (a VPN's among them).
#[cfg(target_os = "macos")]
fn bind_to_interface(socket: &TcpSocket, own: IpAddr) -> anyhow::Result<()> {
    let index = lan::interface_index(own).context("the interface went away")?;
    let (level, name) = match own {
        IpAddr::V4(_) => (libc::IPPROTO_IP, libc::IP_BOUND_IF),
        IpAddr::V6(_) => (libc::IPPROTO_IPV6, libc::IPV6_BOUND_IF),
    };
    set_option(socket, level, name, index as libc::c_int).context("binding to the interface")
}

#[cfg(not(target_os = "macos"))]
fn bind_to_interface(_: &TcpSocket, _: IpAddr) -> anyhow::Result<()> {
    Ok(())
}

/// Sets an integer socket option.
fn set_option(
    socket: &TcpSocket,
    level: libc::c_int,
    name: libc::c_int,
    value: libc::c_int,
) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: the descriptor is the socket's, open for this call, and the option's value is
    // a c_int that outlives it.
    let r = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            level,
            name,
            (&value as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if r != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Whether a TCP connection to `addr` can be made now. It is closed at once.
pub async fn reachable(addr: SocketAddr, check: &Check) -> bool {
    match connect(addr, check).await {
        Ok(_) => true,
        Err(e) => {
            tracing::info!(target = %addr, error = %format!("{e:#}"), "the hub couldn't reach the target");
            false
        }
    }
}

/// Relays attempt `id`'s frames to and from `addr` until either side ends, then closes the
/// attempt.
pub(super) async fn relay(
    rtc: Arc<dyn Backend>,
    id: AttemptId,
    addr: SocketAddr,
    check: Check,
    frames: mpsc::UnboundedReceiver<Vec<u8>>,
    written: watch::Receiver<u64>,
) {
    /// Closes the attempt however the task ends, aborted included.
    struct CloseOnDrop(Arc<dyn Backend>, AttemptId);
    impl Drop for CloseOnDrop {
        fn drop(&mut self) {
            self.0.close(self.1);
        }
    }
    let _close = CloseOnDrop(rtc.clone(), id);
    let stream = match connect(addr, &check).await {
        Ok(s) => s,
        Err(e) => {
            tracing::info!(attempt = id, error = %format!("{e:#}"), "the hub couldn't reach the target");
            return;
        }
    };
    let _ = stream.set_nodelay(true);
    let (rd, wr) = stream.into_split();
    tracing::info!(attempt = id, target = %addr, "relaying a channel");
    let result = tokio::select! {
        r = to_target(rtc.as_ref(), id, frames, wr) => r.context("to the target"),
        r = from_target(rtc.as_ref(), id, rd, written) => r.context("from the target"),
    };
    match result {
        Ok(()) => tracing::info!(attempt = id, "a relayed channel ended"),
        Err(e) => {
            tracing::info!(attempt = id, error = %format!("{e:#}"), "a relayed channel ended")
        }
    }
}

/// Frames from the data channel to the target, each reported consumed once TCP took it.
async fn to_target(
    rtc: &dyn Backend,
    id: AttemptId,
    mut frames: mpsc::UnboundedReceiver<Vec<u8>>,
    mut wr: OwnedWriteHalf,
) -> anyhow::Result<()> {
    loop {
        let frame = timeout(SILENCE, frames.recv())
            .await
            .with_context(|| format!("silent for {}s", SILENCE.as_secs()))?;
        let Some(frame) = frame else {
            return Ok(());
        };
        let bytes = denrei_proto::local::encode_frame(&frame)?;
        timeout(WRITE_TIMEOUT, wr.write_all(&bytes))
            .await
            .context("a write stalled")??;
        let _ = rtc.consumed(id, 1);
    }
}

/// Frames from the target to the data channel, while fewer than [`SEND_WINDOW`] wait for
/// SCTP.
async fn from_target(
    rtc: &dyn Backend,
    id: AttemptId,
    rd: OwnedReadHalf,
    mut written: watch::Receiver<u64>,
) -> anyhow::Result<()> {
    let (tx, mut rx) = mpsc::channel(1);
    let reader = crate::local::read_frames(rd, tx);
    // Owns the receiver, so a sender that stops also stops the reader.
    let sender = async move {
        let moved = Moved::default();
        let mut queued: u64 = 0;
        while let Some(frame) = rx.recv().await {
            let by = Instant::now() + WRITE_TIMEOUT;
            let room = written_up_to(&mut written, (queued + 1).saturating_sub(SEND_WINDOW));
            tokio::time::timeout_at(by, room)
                .await
                .context("a write stalled")??;
            queue(rtc, id, frame, by, &moved).await?;
            queued += 1;
        }
        // What SCTP still holds goes out before the attempt closes.
        let _ = timeout(WRITE_TIMEOUT, written_up_to(&mut written, queued)).await;
        anyhow::Ok(())
    };
    let (r, s) = tokio::join!(reader, sender);
    r.and(s)
}
