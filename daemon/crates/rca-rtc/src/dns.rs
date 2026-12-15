//! Resolving STUN server names per path: through one interface, for one address family. On
//! Apple platforms this is `DNSServiceGetAddrInfo` with the interface index, so an IPv6-only
//! path gets the addresses its network synthesizes for an IPv4-only server (NAT64). It
//! blocks, so it runs on a helper thread.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

/// Addresses of `host` of the family of `v6`, reachable through interface `index`.
pub fn resolve(host: &str, port: u16, index: u32, v6: bool, timeout: Duration) -> Vec<SocketAddr> {
    let addrs = imp::resolve(host, index, v6, timeout);
    let mut out: Vec<SocketAddr> = Vec::new();
    for ip in addrs {
        let a = SocketAddr::new(ip, port);
        if ip.is_ipv6() == v6 && !out.contains(&a) {
            out.push(a);
        }
    }
    out
}

#[cfg(target_vendor = "apple")]
mod imp {
    use std::ffi::{CString, c_char, c_int, c_void};
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use std::time::{Duration, Instant};

    type DNSServiceRef = *mut c_void;
    type DNSServiceFlags = u32;
    type DNSServiceErrorType = i32;
    type DNSServiceProtocol = u32;

    const FLAGS_MORE_COMING: DNSServiceFlags = 0x1;
    const FLAGS_ADD: DNSServiceFlags = 0x2;
    const FLAGS_TIMEOUT: DNSServiceFlags = 0x10000;
    const PROTOCOL_IPV4: DNSServiceProtocol = 0x01;
    const PROTOCOL_IPV6: DNSServiceProtocol = 0x02;
    const NO_ERROR: DNSServiceErrorType = 0;

    type Reply = extern "C" fn(
        sd: DNSServiceRef,
        flags: DNSServiceFlags,
        interface: u32,
        error: DNSServiceErrorType,
        hostname: *const c_char,
        address: *const libc::sockaddr,
        ttl: u32,
        context: *mut c_void,
    );

    // dns_sd.h, in libSystem on every Apple platform.
    unsafe extern "C" {
        fn DNSServiceGetAddrInfo(
            sd: *mut DNSServiceRef,
            flags: DNSServiceFlags,
            interface: u32,
            protocol: DNSServiceProtocol,
            hostname: *const c_char,
            callback: Reply,
            context: *mut c_void,
        ) -> DNSServiceErrorType;
        fn DNSServiceRefSockFD(sd: DNSServiceRef) -> c_int;
        fn DNSServiceProcessResult(sd: DNSServiceRef) -> DNSServiceErrorType;
        fn DNSServiceRefDeallocate(sd: DNSServiceRef);
    }

    #[derive(Default)]
    struct State {
        addrs: Vec<IpAddr>,
        done: bool,
    }

    extern "C" fn reply(
        _sd: DNSServiceRef,
        flags: DNSServiceFlags,
        _interface: u32,
        error: DNSServiceErrorType,
        _hostname: *const c_char,
        address: *const libc::sockaddr,
        _ttl: u32,
        context: *mut c_void,
    ) {
        // A panic must not unwind into the system library.
        let _ = std::panic::catch_unwind(|| {
            // SAFETY: `context` is the `State` that `resolve` passed and keeps alive.
            let st = unsafe { &mut *(context as *mut State) };
            if error != NO_ERROR {
                st.done = true;
                return;
            }
            if flags & FLAGS_ADD != 0 && !address.is_null() {
                // SAFETY: a non-null address is a sockaddr of the family it names.
                let ip = unsafe {
                    match i32::from((*address).sa_family) {
                        libc::AF_INET => {
                            let sin = &*(address as *const libc::sockaddr_in);
                            Some(IpAddr::V4(Ipv4Addr::from(u32::from_be(
                                sin.sin_addr.s_addr,
                            ))))
                        }
                        libc::AF_INET6 => {
                            let sin6 = &*(address as *const libc::sockaddr_in6);
                            Some(IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr)))
                        }
                        _ => None,
                    }
                };
                if let Some(ip) = ip
                    && !ip.is_unspecified()
                {
                    st.addrs.push(ip);
                }
            }
            if flags & FLAGS_MORE_COMING == 0 {
                st.done = true;
            }
        });
    }

    pub fn resolve(host: &str, index: u32, v6: bool, timeout: Duration) -> Vec<IpAddr> {
        let Ok(name) = CString::new(host) else {
            return Vec::new();
        };
        // The callback writes through this pointer, so the state is only touched through it.
        let st: *mut State = Box::into_raw(Box::default());
        let mut sd: DNSServiceRef = std::ptr::null_mut();
        let protocol = if v6 { PROTOCOL_IPV6 } else { PROTOCOL_IPV4 };
        // SAFETY: the arguments are valid for the call; `st` lives until after the reference
        // is deallocated below.
        let err = unsafe {
            DNSServiceGetAddrInfo(
                &mut sd,
                FLAGS_TIMEOUT,
                index,
                protocol,
                name.as_ptr(),
                reply,
                st as *mut c_void,
            )
        };
        // SAFETY: `st` came from Box::into_raw; read through it only while no call runs.
        let done = || unsafe { (*st).done };
        if err != NO_ERROR || sd.is_null() {
            // SAFETY: from Box::into_raw, freed once.
            drop(unsafe { Box::from_raw(st) });
            return Vec::new();
        }
        let deadline = Instant::now() + timeout;
        // SAFETY: `sd` is a live reference until DNSServiceRefDeallocate.
        let fd = unsafe { DNSServiceRefSockFD(sd) };
        while fd >= 0 && !done() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let mut p = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd.
            let n = unsafe { libc::poll(&mut p, 1, left.as_millis().clamp(1, 60_000) as c_int) };
            if n < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if n == 0 {
                continue;
            }
            // SAFETY: `sd` is live; the callback runs during this call with `st`.
            if unsafe { DNSServiceProcessResult(sd) } != NO_ERROR {
                break;
            }
        }
        // SAFETY: deallocated once; no callback runs after this.
        unsafe { DNSServiceRefDeallocate(sd) };
        // SAFETY: from Box::into_raw, freed once, after the last callback.
        unsafe { Box::from_raw(st) }.addrs
    }
}

#[cfg(not(target_vendor = "apple"))]
mod imp {
    use std::net::{IpAddr, ToSocketAddrs};
    use std::time::Duration;

    pub fn resolve(host: &str, _index: u32, _v6: bool, _timeout: Duration) -> Vec<IpAddr> {
        (host, 0)
            .to_socket_addrs()
            .map(|it| it.map(|a| a.ip()).collect())
            .unwrap_or_default()
    }
}

/// Whether `host` is an address literal of the given family, which needs no resolution.
pub fn literal(host: &str, v6: bool) -> Option<IpAddr> {
    host.parse::<IpAddr>().ok().filter(|ip| ip.is_ipv6() == v6)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_localhost() {
        let got = resolve("localhost", 3478, 0, false, Duration::from_secs(2));
        assert!(got.contains(&"127.0.0.1:3478".parse().unwrap()), "{got:?}");
        assert!(got.iter().all(|a| a.is_ipv4()));
        assert!(literal("192.0.2.1", false).is_some());
        assert!(literal("192.0.2.1", true).is_none());
    }
}
