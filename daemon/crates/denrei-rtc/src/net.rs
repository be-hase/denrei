//! UDP sockets bound to one address and its interface, and how their errors are classified.

use std::io;
use std::net::{IpAddr, SocketAddr};

use socket2::{Domain, Protocol, Socket, Type};

/// Binds a non-blocking UDP socket to `ip` on a port the system chooses, and to the interface
/// `index` (`IP_BOUND_IF`, `IPV6_BOUND_IF`), so its packets leave through that interface.
pub fn bind(ip: IpAddr, index: u32) -> io::Result<mio::net::UdpSocket> {
    let addr = SocketAddr::new(ip, 0);
    let s = Socket::new(Domain::for_address(addr), Type::DGRAM, Some(Protocol::UDP))?;
    if ip.is_ipv6() {
        s.set_only_v6(true)?;
    }
    bind_interface(&s, ip, index)?;
    s.set_nonblocking(true)?;
    s.bind(&addr.into())?;
    let std: std::net::UdpSocket = s.into();
    Ok(mio::net::UdpSocket::from_std(std))
}

#[cfg(target_vendor = "apple")]
fn bind_interface(s: &Socket, ip: IpAddr, index: u32) -> io::Result<()> {
    let index = std::num::NonZeroU32::new(index);
    if ip.is_ipv4() {
        s.bind_device_by_index_v4(index)
    } else {
        s.bind_device_by_index_v6(index)
    }
}

#[cfg(not(target_vendor = "apple"))]
fn bind_interface(_: &Socket, _: IpAddr, _: u32) -> io::Result<()> {
    Ok(())
}

/// What a failed send means for the socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendError {
    /// The datagram is lost; counts toward the socket's failures for that destination.
    Transient,
    /// Concerns this destination only: its pairs are marked as failed.
    Destination,
    /// The socket itself is broken: it is dropped from the attempt.
    Socket,
}

pub fn classify(e: &io::Error) -> SendError {
    if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::Interrupted {
        return SendError::Transient;
    }
    match e.raw_os_error() {
        Some(libc::ENOBUFS) => SendError::Transient,
        Some(libc::EHOSTUNREACH | libc::ENETUNREACH | libc::EADDRNOTAVAIL | libc::EPERM) => {
            SendError::Destination
        }
        _ => SendError::Socket,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binds_to_loopback_interface() {
        let lo = crate::iface::enumerate()
            .into_iter()
            .find(|a| a.ip.is_loopback() && a.ip.is_ipv4())
            .unwrap();
        let a = bind(lo.ip, lo.index).unwrap();
        let b = bind(lo.ip, lo.index).unwrap();
        let to = b.local_addr().unwrap();
        assert_ne!(to.port(), 0);
        a.send_to(b"x", to).unwrap();
        let mut buf = [0u8; 4];
        let mut got = None;
        for _ in 0..100 {
            match b.recv_from(&mut buf) {
                Ok(r) => {
                    got = Some(r);
                    break;
                }
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
            }
        }
        assert_eq!(got, Some((1, a.local_addr().unwrap())));
    }

    #[test]
    fn classifies_errors() {
        let e = |n| io::Error::from_raw_os_error(n);
        assert_eq!(classify(&e(libc::EHOSTUNREACH)), SendError::Destination);
        assert_eq!(classify(&e(libc::EPERM)), SendError::Destination);
        assert_eq!(classify(&e(libc::ENOBUFS)), SendError::Transient);
        assert_eq!(classify(&e(libc::EBADF)), SendError::Socket);
        assert_eq!(classify(&e(libc::ENOTCONN)), SendError::Socket);
    }
}
