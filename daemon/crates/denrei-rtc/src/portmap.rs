//! Port mapping on the router: PCP (RFC 6887), falling back to NAT-PMP (RFC 6886), for an
//! attempt's IPv4 socket behind a NAT (docs/spec/04-transport.md#port-mapping).
//!
//! The requests go from the attempt's own socket to the default gateway's port 5351, so the
//! answers come back on it and the mapping is for exactly that socket. A mapping that
//! succeeds while the attempt gathers is signaled as a server-reflexive candidate. It is
//! renewed at half its lifetime and deleted when the attempt closes.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::{Duration, Instant};

/// The port PCP and NAT-PMP servers listen on.
pub const SERVER_PORT: u16 = 5351;
/// The lifetime asked for, in seconds.
pub const LIFETIME: u32 = 7200;
/// Waits before each retransmission; after the last, the router counts as not mapping.
const RETRANSMITS: [Duration; 3] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_millis(1000),
];
/// A renewal that isn't answered is tried again after half the time left, between these.
const RENEW_RETRY: Duration = Duration::from_secs(30);
const MIN_RETRY: Duration = Duration::from_secs(4);
/// A first grant shorter than this isn't used (too short to renew reliably).
const MIN_GRANT: Duration = Duration::from_secs(60);
/// The longest PCP message (RFC 6887, 7).
const PCP_MAX: usize = 1100;

const PCP_VERSION: u8 = 2;
const PCP_MAP: u8 = 1;
const PCP_RESPONSE: u8 = 0x80;
const PCP_UNSUPP_VERSION: u8 = 1;
/// The length of a MAP request or response (a 24-byte header and 36 of MAP).
const PCP_LEN: usize = 60;
const PMP_EXTERNAL: u8 = 0;
const PMP_MAP_UDP: u8 = 1;
const PMP_RESPONSE: u8 = 128;
const PMP_UNSUPP_VERSION: u16 = 1;
const UDP: u8 = 17;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Proto {
    Pcp,
    NatPmp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    /// Waiting for an answer: requests sent so far, and when the next goes.
    Asking { sent: usize, next: Instant },
    /// Mapped: the external address, renewed at `renew_at`, gone at `expires`.
    Mapped {
        external: SocketAddrV4,
        renew_at: Instant,
        expires: Instant,
    },
    /// The router doesn't map (no answer, or an error).
    Failed,
}

/// What an answer changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Not an answer to this mapping.
    Ignored,
    /// An answer, but the mapping isn't complete yet (NAT-PMP needs two).
    Partial,
    /// The mapping holds, at this external address.
    Mapped(SocketAddrV4),
    /// The router refused it.
    Failed,
}

/// One socket's mapping.
#[derive(Debug)]
pub struct Mapping {
    pub sock: usize,
    pub gateway: SocketAddr,
    internal: SocketAddrV4,
    proto: Proto,
    nonce: [u8; 12],
    state: State,
    /// A request went out: the router may hold a mapping, whatever it answered.
    asked: bool,
    /// A request was made since the last grant (if not always sent): without one, a refusal
    /// is a late answer to a request sent before the grant. (Neither protocol says which
    /// request it answers.)
    waiting: bool,
    /// The external address last granted, asked for again by renewals.
    granted: Option<SocketAddrV4>,
    /// A renewal was refused: the mapping holds until it expires, and a late answer to an
    /// earlier request doesn't take it up again.
    refused: bool,
    /// NAT-PMP: the router's external address and the mapped port, as their answers come;
    /// the port's lifetime counts from when its answer came.
    pmp_ip: Option<Ipv4Addr>,
    pmp_port: Option<(u16, u32, Instant)>,
}

impl Mapping {
    /// A mapping for socket `sock` (bound to `internal`), asked of `gateway`.
    pub fn new(sock: usize, internal: SocketAddrV4, gateway: SocketAddr, now: Instant) -> Self {
        let mut nonce = [0u8; 12];
        getrandom::fill(&mut nonce).expect("the OS random source is available");
        Self {
            sock,
            gateway,
            internal,
            proto: Proto::Pcp,
            nonce,
            state: State::Asking { sent: 0, next: now },
            asked: false,
            waiting: false,
            granted: None,
            refused: false,
            pmp_ip: None,
            pmp_port: None,
        }
    }

    /// Still waiting for the first answer (gathering waits for it).
    pub fn pending(&self) -> bool {
        matches!(self.state, State::Asking { .. })
    }

    /// The external address, while mapped.
    pub fn external(&self) -> Option<SocketAddrV4> {
        match self.state {
            State::Mapped { external, .. } => Some(external),
            _ => None,
        }
    }

    /// When something is due.
    pub fn deadline(&self) -> Option<Instant> {
        match self.state {
            State::Asking { next, .. } => Some(next),
            State::Mapped { renew_at, .. } => Some(renew_at),
            State::Failed => None,
        }
    }

    /// The datagrams due at `now`, if any: a request, a retransmission or a renewal. Gives up
    /// after the last retransmission, or when a mapping's lifetime ran out.
    pub fn poll(&mut self, now: Instant) -> Vec<Vec<u8>> {
        match self.state.clone() {
            State::Asking { sent, next } if now >= next => {
                // Sent at 0, 250 and 750 ms; no answer 1 s after the last is a router that
                // doesn't map.
                let Some(wait) = RETRANSMITS.get(sent) else {
                    self.state = State::Failed;
                    return Vec::new();
                };
                self.state = State::Asking {
                    sent: sent + 1,
                    next: now + *wait,
                };
                self.requests(LIFETIME)
            }
            State::Mapped {
                external,
                renew_at,
                expires,
            } if now >= renew_at => {
                if now >= expires {
                    self.state = State::Failed;
                    return Vec::new();
                }
                self.state = State::Mapped {
                    external,
                    renew_at: retry_at(now, expires),
                    expires,
                };
                // NAT-PMP: the address last answered stands until another comes, so the
                // mapping request's answer alone renews.
                self.pmp_port = None;
                self.requests(LIFETIME)
            }
            _ => Vec::new(),
        }
    }

    /// The datagrams that delete the mapping (lifetime 0), if one may exist: once anything
    /// was asked, since an answer can be lost after the router mapped.
    pub fn delete(&self) -> Vec<Vec<u8>> {
        if !self.asked {
            return Vec::new();
        }
        match self.proto {
            Proto::Pcp => vec![self.pcp_request(0)],
            Proto::NatPmp => vec![pmp_map(self.internal.port(), 0, 0)],
        }
    }

    fn requests(&mut self, lifetime: u32) -> Vec<Vec<u8>> {
        self.asked = true;
        self.waiting = true;
        // The port granted last, or else the socket's own.
        let port = self.granted.map_or(self.internal.port(), |g| g.port());
        match self.proto {
            Proto::Pcp => vec![self.pcp_request(lifetime)],
            Proto::NatPmp => vec![
                vec![0, PMP_EXTERNAL],
                pmp_map(self.internal.port(), port, lifetime),
            ],
        }
    }

    fn pcp_request(&self, lifetime: u32) -> Vec<u8> {
        // The suggested external address and port: the ones granted last, or else any
        // address and the socket's own port; zero in a delete.
        let (ip, port) = match (lifetime, self.granted) {
            (0, _) => (Ipv4Addr::UNSPECIFIED, 0),
            (_, Some(g)) => (*g.ip(), g.port()),
            (_, None) => (Ipv4Addr::UNSPECIFIED, self.internal.port()),
        };
        let mut m = Vec::with_capacity(PCP_LEN);
        m.extend_from_slice(&[PCP_VERSION, PCP_MAP, 0, 0]);
        m.extend_from_slice(&lifetime.to_be_bytes());
        m.extend_from_slice(&self.internal.ip().to_ipv6_mapped().octets());
        m.extend_from_slice(&self.nonce);
        m.extend_from_slice(&[UDP, 0, 0, 0]);
        m.extend_from_slice(&self.internal.port().to_be_bytes());
        m.extend_from_slice(&port.to_be_bytes());
        m.extend_from_slice(&ip.to_ipv6_mapped().octets());
        m
    }

    /// An answer from `from` on socket `sock`, at `now`.
    pub fn input(&mut self, sock: usize, from: SocketAddr, data: &[u8], now: Instant) -> Outcome {
        if sock != self.sock || from != self.gateway || matches!(self.state, State::Failed) {
            return Outcome::Ignored;
        }
        let answer = match data.first() {
            // Once the mapping is asked for in NAT-PMP, a late PCP answer says nothing about it.
            Some(1..) if self.proto == Proto::Pcp => self.pcp_answer(data, now),
            Some(0) => self.pmp_answer(data, now),
            _ => Answer::Ignored,
        };
        match answer {
            Answer::Ignored => Outcome::Ignored,
            Answer::Partial => Outcome::Partial,
            Answer::Refused if self.external().is_some() && !self.waiting => Outcome::Ignored,
            Answer::Refused => {
                // A renewal refused: the mapping holds until it expires, and isn't asked
                // for again.
                match self.state {
                    State::Mapped {
                        external, expires, ..
                    } => {
                        self.refused = true;
                        self.state = State::Mapped {
                            external,
                            renew_at: expires,
                            expires,
                        };
                    }
                    _ => self.state = State::Failed,
                }
                Outcome::Failed
            }
            Answer::UseNatPmp => {
                if self.proto == Proto::Pcp && self.pending() {
                    self.proto = Proto::NatPmp;
                    self.state = State::Asking { sent: 0, next: now };
                }
                Outcome::Partial
            }
            Answer::Mapped(..) if self.refused => Outcome::Ignored,
            Answer::Mapped(external, lifetime, at) => {
                let lifetime = Duration::from_secs(u64::from(lifetime));
                self.granted = Some(external);
                self.waiting = false;
                let renewal = matches!(self.state, State::Mapped { .. });
                if !renewal && lifetime < MIN_GRANT {
                    // Deleted when the attempt closes, as anything asked for is.
                    self.state = State::Failed;
                    return Outcome::Failed;
                }
                // Renewed at half the lifetime granted, however short a renewal's grant; a
                // second after the grant at the least, so a router granting near nothing
                // isn't asked again at once (the mapping is then given up at its expiry).
                let expires = at + lifetime;
                if expires <= now {
                    // Lapsed already (NAT-PMP's address came too late).
                    self.state = State::Failed;
                    return Outcome::Failed;
                }
                let renew_at = (at + (lifetime / 2).max(Duration::from_secs(1))).min(expires);
                self.state = State::Mapped {
                    external,
                    renew_at,
                    expires,
                };
                Outcome::Mapped(external)
            }
        }
    }

    fn pcp_answer(&self, d: &[u8], now: Instant) -> Answer {
        // The whole answer is checked before its result counts, "version not supported"
        // included: a MAP response (RFC 6887, 7.3 and 11.4) at least as long as one, in whole
        // words, that echoes this mapping's nonce, protocol and internal port. Anything else,
        // such as a header alone, is ignored as if it never came. Options aren't read.
        let shaped = (PCP_LEN..=PCP_MAX).contains(&d.len()) && d.len().is_multiple_of(4);
        if !shaped
            || d[1] != PCP_RESPONSE | PCP_MAP
            || d[24..36] != self.nonce
            || d[36] != UDP
            || u16::from_be_bytes([d[40], d[41]]) != self.internal.port()
        {
            return Answer::Ignored;
        }
        let result = d[3];
        // "Version not supported" has the server's version instead of ours; anything else
        // has ours.
        if result == PCP_UNSUPP_VERSION {
            return if d[0] == PCP_VERSION {
                Answer::Ignored
            } else {
                Answer::UseNatPmp
            };
        }
        if d[0] != PCP_VERSION {
            return Answer::Ignored;
        }
        if result != 0 {
            return Answer::Refused;
        }
        let lifetime = u32::from_be_bytes(d[4..8].try_into().expect("4 bytes"));
        let port = u16::from_be_bytes([d[42], d[43]]);
        let ip = std::net::Ipv6Addr::from(<[u8; 16]>::try_from(&d[44..60]).expect("16 bytes"));
        match ip.to_ipv4_mapped() {
            Some(v4) if !v4.is_unspecified() && port != 0 && lifetime != 0 => {
                Answer::Mapped(SocketAddrV4::new(v4, port), lifetime, now)
            }
            _ => Answer::Refused,
        }
    }

    fn pmp_answer(&mut self, d: &[u8], now: Instant) -> Answer {
        if d.len() < 4 {
            return Answer::Ignored;
        }
        let result = u16::from_be_bytes([d[2], d[3]]);
        match d[1] {
            // A NAT-PMP router's answer to a PCP request: version not supported, with the
            // opcode 0 or 128 (RFC 6886, erratum 3618), or 129 (the MAP request's answer, as
            // some routers send). NAT-PMP has no nonce, so only the source address (the
            // gateway's) vouches for this answer, as for every NAT-PMP answer.
            op if self.proto == Proto::Pcp => {
                let unsupported = [0, PMP_RESPONSE, PMP_RESPONSE + PMP_MAP_UDP];
                if unsupported.contains(&op) && result == PMP_UNSUPP_VERSION && d.len() >= 8 {
                    Answer::UseNatPmp
                } else {
                    Answer::Ignored
                }
            }
            // The same answer to another PCP request, after the first turned to NAT-PMP.
            _ if result == PMP_UNSUPP_VERSION => Answer::Ignored,
            o if o == PMP_RESPONSE + PMP_EXTERNAL && d.len() >= 12 => {
                let ip = Ipv4Addr::new(d[8], d[9], d[10], d[11]);
                if result != 0 || ip.is_unspecified() {
                    // A renewal keeps the address last answered: only the mapping
                    // request's answer decides it.
                    if self.pmp_ip.is_some() {
                        return Answer::Ignored;
                    }
                    return Answer::Refused;
                }
                self.pmp_ip = Some(ip);
                self.pmp_done()
            }
            o if o == PMP_RESPONSE + PMP_MAP_UDP && d.len() >= 16 => {
                if u16::from_be_bytes([d[8], d[9]]) != self.internal.port() {
                    return Answer::Ignored;
                }
                // A port granted since the last renewal stands: this is a late answer, or the
                // same one again, which grants no more time.
                if self.pmp_port.is_some() {
                    return Answer::Ignored;
                }
                let port = u16::from_be_bytes([d[10], d[11]]);
                let lifetime = u32::from_be_bytes(d[12..16].try_into().expect("4 bytes"));
                // A first grant too short to be used is a refusal, as in PCP, whether the
                // address came already or not.
                let short = self.pending() && Duration::from_secs(lifetime.into()) < MIN_GRANT;
                if result != 0 || port == 0 || lifetime == 0 || short {
                    return Answer::Refused;
                }
                self.pmp_port = Some((port, lifetime, now));
                self.pmp_done()
            }
            _ => Answer::Ignored,
        }
    }

    fn pmp_done(&self) -> Answer {
        match (self.pmp_ip, self.pmp_port) {
            (Some(ip), Some((port, lifetime, at))) => {
                Answer::Mapped(SocketAddrV4::new(ip, port), lifetime, at)
            }
            _ => Answer::Partial,
        }
    }
}

/// When an unanswered renewal goes again: after half the time left, within bounds, and at
/// the expiry at the latest (when the mapping is given up).
fn retry_at(now: Instant, expires: Instant) -> Instant {
    let left = expires.saturating_duration_since(now);
    (now + (left / 2).clamp(MIN_RETRY, RENEW_RETRY)).min(expires)
}

enum Answer {
    Ignored,
    Partial,
    Refused,
    UseNatPmp,
    /// The external address, the lifetime granted and when it was granted.
    Mapped(SocketAddrV4, u32, Instant),
}

fn pmp_map(internal: u16, external: u16, lifetime: u32) -> Vec<u8> {
    let mut m = vec![0, PMP_MAP_UDP, 0, 0];
    m.extend_from_slice(&internal.to_be_bytes());
    m.extend_from_slice(&external.to_be_bytes());
    m.extend_from_slice(&lifetime.to_be_bytes());
    m
}

/// The IPv4 default gateway, from the routing table.
pub fn default_gateway() -> Option<Ipv4Addr> {
    sys::default_gateway()
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod sys {
    use std::net::Ipv4Addr;

    // From <net/route.h>, which the libc crate doesn't carry for these targets.
    const RTM_VERSION: u8 = 5;
    const RTM_GET: u8 = 0x4;
    const RTF_UP: i32 = 0x1;
    const RTF_GATEWAY: i32 = 0x2;
    const RTA_DST: i32 = 0x1;
    const RTA_GATEWAY: i32 = 0x2;
    const RTA_NETMASK: i32 = 0x4;

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct RtMetrics {
        rmx_locks: u32,
        rmx_mtu: u32,
        rmx_hopcount: u32,
        rmx_expire: i32,
        rmx_recvpipe: u32,
        rmx_sendpipe: u32,
        rmx_ssthresh: u32,
        rmx_rtt: u32,
        rmx_rttvar: u32,
        rmx_pksent: u32,
        rmx_state: u32,
        rmx_filler: [u32; 3],
    }

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct RtMsghdr {
        rtm_msglen: u16,
        rtm_version: u8,
        rtm_type: u8,
        rtm_index: u16,
        rtm_flags: i32,
        rtm_addrs: i32,
        rtm_pid: i32,
        rtm_seq: i32,
        rtm_errno: i32,
        rtm_use: i32,
        rtm_inits: u32,
        rtm_rmx: RtMetrics,
    }

    fn sockaddr_in(ip: [u8; 4]) -> libc::sockaddr_in {
        // SAFETY: sockaddr_in is plain data; all zeros is a valid value.
        let mut a: libc::sockaddr_in = unsafe { std::mem::zeroed() };
        a.sin_len = std::mem::size_of::<libc::sockaddr_in>() as u8;
        a.sin_family = libc::AF_INET as u8;
        a.sin_addr.s_addr = u32::from_ne_bytes(ip);
        a
    }

    /// Asks the routing socket for the route to 0.0.0.0/0 (RTM_GET).
    pub fn default_gateway() -> Option<Ipv4Addr> {
        let hdr = std::mem::size_of::<RtMsghdr>();
        let sin = std::mem::size_of::<libc::sockaddr_in>();
        // Lookups can overlap (one thread each): each has its own sequence number, to tell
        // its answer from another's.
        static SEQ: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(1);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut msg = RtMsghdr {
            rtm_msglen: (hdr + 2 * sin) as u16,
            rtm_version: RTM_VERSION,
            rtm_type: RTM_GET,
            rtm_flags: RTF_UP | RTF_GATEWAY,
            rtm_addrs: RTA_DST | RTA_NETMASK,
            rtm_seq: seq,
            // SAFETY: getpid has no preconditions.
            rtm_pid: unsafe { libc::getpid() },
            ..Default::default()
        };
        msg.rtm_msglen = (hdr + 2 * sin) as u16;
        let mut buf = vec![0u8; 2048];
        let dst = sockaddr_in([0; 4]);
        let mask = sockaddr_in([0; 4]);
        // SAFETY: copying plain-data structs into a byte buffer large enough for them.
        unsafe {
            std::ptr::copy_nonoverlapping((&raw const msg).cast::<u8>(), buf.as_mut_ptr(), hdr);
            std::ptr::copy_nonoverlapping(
                (&raw const dst).cast::<u8>(),
                buf.as_mut_ptr().add(hdr),
                sin,
            );
            std::ptr::copy_nonoverlapping(
                (&raw const mask).cast::<u8>(),
                buf.as_mut_ptr().add(hdr + sin),
                sin,
            );
        }
        // SAFETY: a routing socket; closed below on every path.
        let fd = unsafe { libc::socket(libc::PF_ROUTE, libc::SOCK_RAW, libc::AF_INET) };
        if fd < 0 {
            return None;
        }
        let result = (|| {
            // The kernel answers within the write. The wait for it is bounded, as this runs on
            // the worker: 100 ms a read, 250 ms in all.
            let wait = libc::timeval {
                tv_sec: 0,
                tv_usec: 100_000,
            };
            let until = std::time::Instant::now() + std::time::Duration::from_millis(250);
            // SAFETY: `wait` is a timeval, as SO_RCVTIMEO takes.
            let set = unsafe {
                libc::setsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    libc::SO_RCVTIMEO,
                    (&raw const wait).cast(),
                    std::mem::size_of::<libc::timeval>() as libc::socklen_t,
                )
            };
            if set != 0 {
                return None;
            }
            let len = hdr + 2 * sin;
            // SAFETY: `buf` holds `len` initialized bytes.
            if unsafe { libc::write(fd, buf.as_ptr().cast(), len) } != len as isize {
                return None;
            }
            // SAFETY: the pid has no preconditions.
            let me = unsafe { libc::getpid() };
            while std::time::Instant::now() < until {
                // SAFETY: `buf` has room for `buf.len()` bytes.
                let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
                if n < hdr as isize {
                    return None;
                }
                // SAFETY: at least `hdr` bytes were read; read_unaligned copes with alignment.
                let reply: RtMsghdr = unsafe { std::ptr::read_unaligned(buf.as_ptr().cast()) };
                if reply.rtm_pid != me || reply.rtm_seq != seq || reply.rtm_type != RTM_GET {
                    continue;
                }
                if reply.rtm_errno != 0 || reply.rtm_addrs & RTA_GATEWAY == 0 {
                    return None;
                }
                return gateway_of(&buf[..n as usize], hdr, reply.rtm_addrs);
            }
            None
        })();
        // SAFETY: `fd` is ours.
        unsafe { libc::close(fd) };
        result
    }

    /// The RTA_GATEWAY sockaddr among the ones after the header, in RTA bit order, each
    /// padded to 4 bytes.
    fn gateway_of(msg: &[u8], mut at: usize, addrs: i32) -> Option<Ipv4Addr> {
        for bit in 0..8 {
            let flag = 1 << bit;
            if addrs & flag == 0 {
                continue;
            }
            let len = *msg.get(at)? as usize;
            let family = *msg.get(at + 1)?;
            if flag == RTA_GATEWAY {
                if i32::from(family) != libc::AF_INET || len < 8 {
                    return None;
                }
                let ip = msg.get(at + 4..at + 8)?;
                return Some(Ipv4Addr::new(ip[0], ip[1], ip[2], ip[3]));
            }
            at += if len == 0 { 4 } else { len.div_ceil(4) * 4 };
        }
        None
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn the_gateway_is_found_or_absent_without_failing() {
            // Whatever the machine's network: an answer is an IPv4 address that isn't
            // unspecified, and no answer is fine (no default route).
            if let Some(g) = super::default_gateway() {
                assert!(!g.is_unspecified(), "{g}");
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod sys {
    use std::net::Ipv4Addr;

    /// The default route in /proc/net/route: destination 0, the gateway in host order hex.
    pub fn default_gateway() -> Option<Ipv4Addr> {
        let table = std::fs::read_to_string("/proc/net/route").ok()?;
        table.lines().skip(1).find_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() < 3 || f[1] != "00000000" {
                return None;
            }
            let g = u32::from_str_radix(f[2], 16).ok()?;
            let ip = Ipv4Addr::from(g.to_le_bytes());
            (!ip.is_unspecified()).then_some(ip)
        })
    }
}

#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "linux")))]
mod sys {
    pub fn default_gateway() -> Option<std::net::Ipv4Addr> {
        None
    }
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const INTERNAL: SocketAddrV4 =
        SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 20), 50000);

    fn gateway() -> SocketAddr {
        "192.168.1.1:5351".parse().unwrap()
    }

    /// A PCP server's answer to `req`.
    pub(crate) fn pcp_answer(
        req: &[u8],
        result: u8,
        external: SocketAddrV4,
        lifetime: u32,
    ) -> Vec<u8> {
        let mut a = vec![PCP_VERSION, PCP_RESPONSE | PCP_MAP, 0, result];
        a.extend_from_slice(&lifetime.to_be_bytes());
        a.extend_from_slice(&7u32.to_be_bytes()); // epoch
        a.extend_from_slice(&[0; 12]);
        a.extend_from_slice(&req[24..36]); // nonce
        a.extend_from_slice(&[UDP, 0, 0, 0]);
        a.extend_from_slice(&req[40..42]); // internal port
        a.extend_from_slice(&external.port().to_be_bytes());
        a.extend_from_slice(&external.ip().to_ipv6_mapped().octets());
        a
    }

    /// A NAT-PMP server's answers to `req`.
    pub(crate) fn pmp_answer(req: &[u8], external: SocketAddrV4, lifetime: u32) -> Vec<u8> {
        if req[0] != 0 {
            // A NAT-PMP-only router: PCP's version isn't supported.
            return vec![0, PMP_RESPONSE, 0, 1, 0, 0, 0, 7];
        }
        match req[1] {
            PMP_EXTERNAL => {
                let mut a = vec![0, PMP_RESPONSE, 0, 0];
                a.extend_from_slice(&7u32.to_be_bytes());
                a.extend_from_slice(&external.ip().octets());
                a
            }
            PMP_MAP_UDP => {
                let mut a = vec![0, PMP_RESPONSE + PMP_MAP_UDP, 0, 0];
                a.extend_from_slice(&7u32.to_be_bytes());
                a.extend_from_slice(&req[4..6]);
                a.extend_from_slice(&external.port().to_be_bytes());
                a.extend_from_slice(&lifetime.to_be_bytes());
                a
            }
            _ => unreachable!("not a NAT-PMP request"),
        }
    }

    #[test]
    fn pcp_maps_renews_and_deletes() {
        let t0 = Instant::now();
        let mut m = Mapping::new(0, INTERNAL, gateway(), t0);
        let reqs = m.poll(t0);
        assert_eq!(reqs.len(), 1);
        let req = &reqs[0];
        assert_eq!(req.len(), PCP_LEN);
        assert_eq!(&req[..2], &[2, 1]);
        assert_eq!(u32::from_be_bytes(req[4..8].try_into().unwrap()), LIFETIME);
        assert_eq!(&req[8..24], &INTERNAL.ip().to_ipv6_mapped().octets());
        let ext = SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, 7), 61000);
        // Not from the gateway, another socket, another nonce: ignored.
        let ans = pcp_answer(req, 0, ext, 600);
        assert_eq!(
            m.input(0, "192.168.1.2:5351".parse().unwrap(), &ans, t0),
            Outcome::Ignored
        );
        assert_eq!(m.input(1, gateway(), &ans, t0), Outcome::Ignored);
        let mut other = ans.clone();
        other[30] ^= 1;
        assert_eq!(m.input(0, gateway(), &other, t0), Outcome::Ignored);
        assert!(m.pending());
        assert_eq!(m.input(0, gateway(), &ans, t0), Outcome::Mapped(ext));
        assert_eq!(m.external(), Some(ext));
        assert_eq!(m.deadline(), Some(t0 + Duration::from_secs(300)));
        // Renewed at half the lifetime, with the same nonce, asking for what was granted.
        assert!(m.poll(t0 + Duration::from_secs(299)).is_empty());
        let renew = m.poll(t0 + Duration::from_secs(300));
        assert_eq!(&renew[0][..42], &req[..42]);
        assert_eq!(&renew[0][42..44], &61000u16.to_be_bytes());
        assert_eq!(&renew[0][44..60], &ext.ip().to_ipv6_mapped().octets());
        let del = m.delete();
        assert_eq!(u32::from_be_bytes(del[0][4..8].try_into().unwrap()), 0);
        assert_eq!(&del[0][24..36], &req[24..36]);
        assert_eq!(&del[0][40..44], &[req[40], req[41], 0, 0]);
        assert_eq!(
            &del[0][44..60],
            &Ipv4Addr::UNSPECIFIED.to_ipv6_mapped().octets()
        );
    }

    #[test]
    fn grants_are_kept_as_granted_and_renewals_retried_until_expiry() {
        let t0 = Instant::now();
        let ext = SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, 7), 61000);
        // Too short to use: deleted at the end anyway.
        let mut m = Mapping::new(0, INTERNAL, gateway(), t0);
        let req = m.poll(t0).remove(0);
        assert_eq!(
            m.input(0, gateway(), &pcp_answer(&req, 0, ext, 30), t0),
            Outcome::Failed
        );
        assert_eq!(m.delete().len(), 1);

        let mut m = Mapping::new(0, INTERNAL, gateway(), t0);
        let req = m.poll(t0).remove(0);
        assert_eq!(
            m.input(0, gateway(), &pcp_answer(&req, 0, ext, 60), t0),
            Outcome::Mapped(ext)
        );
        let at = |s: u64| t0 + Duration::from_secs(s);
        assert_eq!(m.deadline(), Some(at(30)));
        // Unanswered renewals after half the time left, 4 s apart at least, until 60 s.
        let mut sent = Vec::new();
        while let Some(due) = m.deadline() {
            if !m.poll(due).is_empty() {
                sent.push(due.duration_since(t0).as_millis());
            }
        }
        assert_eq!(sent, [30_000, 45_000, 52_500, 56_500]);
        assert_eq!(m.external(), None);
        // Renewed with a short grant meanwhile: kept until it ends.
        let mut m = Mapping::new(0, INTERNAL, gateway(), t0);
        let req = m.poll(t0).remove(0);
        m.input(0, gateway(), &pcp_answer(&req, 0, ext, 60), t0);
        let renew = m.poll(at(30)).remove(0);
        assert_eq!(
            m.input(0, gateway(), &pcp_answer(&renew, 0, ext, 10), at(30)),
            Outcome::Mapped(ext)
        );
        assert_eq!(m.deadline(), Some(at(35)));
        // And again with a shorter one: still renewed at half of it, before it ends.
        let renew = m.poll(at(35)).remove(0);
        m.input(0, gateway(), &pcp_answer(&renew, 0, ext, 4), at(35));
        assert_eq!(m.deadline(), Some(at(37)));
        assert_eq!(m.poll(at(37)).len(), 1);
        assert_eq!(m.external(), Some(ext));
    }

    #[test]
    fn a_late_pcp_answer_leaves_a_nat_pmp_mapping_alone() {
        let t0 = Instant::now();
        let ext = SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, 7), 61001);
        let mut m = Mapping::new(0, INTERNAL, gateway(), t0);
        let pcp = m.poll(t0).remove(0);
        m.input(0, gateway(), &pmp_answer(&pcp, INTERNAL, 0), t0);
        for req in m.poll(t0) {
            m.input(0, gateway(), &pmp_answer(&req, ext, 3600), t0);
        }
        assert_eq!(m.external(), Some(ext));
        let renew = m.deadline().unwrap();
        // A refusal would stop the renewals, and a grant would move the mapping.
        let other = SocketAddrV4::new(*ext.ip(), 7);
        for late in [
            pcp_answer(&pcp, 2, ext, 600),
            pcp_answer(&pcp, 0, other, 600),
        ] {
            assert_eq!(m.input(0, gateway(), &late, t0), Outcome::Ignored);
        }
        let reqs = m.poll(renew);
        assert_eq!(
            m.input(0, gateway(), &pmp_answer(&reqs[1], ext, 3600), renew),
            Outcome::Mapped(ext)
        );
    }

    #[test]
    fn a_refusal_from_before_the_grant_doesnt_stop_renewals() {
        let t0 = Instant::now();
        let ext = SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, 7), 61000);
        let mut m = Mapping::new(0, INTERNAL, gateway(), t0);
        let req = m.poll(t0).remove(0);
        m.input(0, gateway(), &pcp_answer(&req, 0, ext, 600), t0);
        let refusal = pcp_answer(&req, 2, ext, 0);
        assert_eq!(m.input(0, gateway(), &refusal, t0), Outcome::Ignored);
        let renew = t0 + Duration::from_secs(300);
        assert_eq!(m.deadline(), Some(renew));
        // Of the renewal itself, it counts.
        assert_eq!(m.poll(renew).len(), 1);
        assert_eq!(m.input(0, gateway(), &refusal, renew), Outcome::Failed);
        assert_eq!(m.deadline(), Some(t0 + Duration::from_secs(600)));
    }

    #[test]
    fn a_mapping_asked_for_is_deleted_even_unanswered() {
        let t0 = Instant::now();
        let mut m = Mapping::new(0, INTERNAL, gateway(), t0);
        assert!(m.delete().is_empty(), "nothing asked yet");
        let mut now = t0;
        while m.pending() {
            m.poll(now);
            now += Duration::from_millis(250);
        }
        assert_eq!(m.delete().len(), 1);
    }

    #[test]
    fn a_nat_pmp_router_is_asked_again_in_its_protocol() {
        let t0 = Instant::now();
        let mut m = Mapping::new(0, INTERNAL, gateway(), t0);
        let req = m.poll(t0).remove(0);
        assert_eq!(
            m.input(0, gateway(), &pmp_answer(&req, INTERNAL, 0), t0),
            Outcome::Partial
        );
        // Answers to two PCP requests, however long: the second changes nothing.
        for op in [PMP_RESPONSE, PMP_RESPONSE + PMP_MAP_UDP] {
            let mut again = vec![0, op, 0, 1];
            again.resize(16, 0);
            again[8..10].copy_from_slice(&INTERNAL.port().to_be_bytes());
            assert_eq!(m.input(0, gateway(), &again, t0), Outcome::Ignored);
        }
        let reqs = m.poll(t0);
        assert_eq!(reqs.len(), 2);
        let ext = SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, 7), 61001);
        // The port's answer first, the address's later: the lifetime counts from the port's.
        assert_eq!(
            m.input(0, gateway(), &pmp_answer(&reqs[1], ext, 3600), t0),
            Outcome::Partial
        );
        // A refusal of an earlier request, in any form, changes nothing now, and neither does
        // the same grant again.
        let mut refusal = pmp_answer(&reqs[1], ext, 3600);
        refusal[3] = 2;
        let no_port = pmp_answer(&reqs[1], SocketAddrV4::new(*ext.ip(), 0), 3600);
        let grant = pmp_answer(&reqs[1], ext, 3600);
        for late in [
            refusal,
            no_port,
            pmp_answer(&reqs[1], ext, 0),
            grant.clone(),
        ] {
            let soon = t0 + Duration::from_secs(1);
            assert_eq!(m.input(0, gateway(), &late, soon), Outcome::Ignored);
        }
        assert_eq!(
            m.input(
                0,
                gateway(),
                &pmp_answer(&reqs[0], ext, 3600),
                t0 + Duration::from_secs(2)
            ),
            Outcome::Mapped(ext)
        );
        let late = t0 + Duration::from_secs(10);
        assert_eq!(m.input(0, gateway(), &grant, late), Outcome::Ignored);
        assert_eq!(m.deadline(), Some(t0 + Duration::from_secs(1800)));
        let del = m.delete();
        assert_eq!(del, vec![pmp_map(INTERNAL.port(), 0, 0)]);
        // Others answer an unknown version with opcode 0, or 129.
        for op in [0, 129] {
            let mut m = Mapping::new(0, INTERNAL, gateway(), t0);
            m.poll(t0);
            assert_eq!(
                m.input(0, gateway(), &[0, op, 0, 1, 0, 0, 0, 7], t0),
                Outcome::Partial
            );
            assert_eq!(m.poll(t0).len(), 2, "asked again in NAT-PMP");
        }
    }

    #[test]
    fn a_forged_version_not_supported_doesnt_turn_to_nat_pmp() {
        let t0 = Instant::now();
        let ext = SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, 7), 61000);
        let mut m = Mapping::new(0, INTERNAL, gateway(), t0);
        let req = m.poll(t0).remove(0);
        let mut genuine = pcp_answer(&req, PCP_UNSUPP_VERSION, ext, 0);
        genuine[0] = 1;
        // Every field that ties it to this request, wrong in turn; and our own version, which
        // a server that doesn't support it can't have.
        let mut forged = Vec::new();
        for (at, flip) in [
            (24, 1),
            (35, 0x80),
            (36, 1),
            (40, 1),
            (41, 1),
            (1, 1),
            (0, 3),
        ] {
            let mut f = genuine.clone();
            f[at] ^= flip;
            forged.push(f);
        }
        forged.push(genuine[..PCP_LEN - 4].to_vec());
        let mut padded = genuine.clone();
        padded.push(0);
        forged.push(padded);
        // As from no gateway, or to another socket.
        let elsewhere: SocketAddr = "192.168.1.2:5351".parse().unwrap();
        assert_eq!(m.input(0, elsewhere, &genuine, t0), Outcome::Ignored);
        assert_eq!(m.input(1, gateway(), &genuine, t0), Outcome::Ignored);
        for f in &forged {
            assert_eq!(m.input(0, gateway(), f, t0), Outcome::Ignored, "{f:?}");
            assert_eq!(m.proto, Proto::Pcp);
            assert!(m.pending());
        }
        // So the router's real grant still maps it in PCP.
        assert_eq!(
            m.input(0, gateway(), &pcp_answer(&req, 0, ext, 600), t0),
            Outcome::Mapped(ext)
        );
        // A refusal with another nonce is ignored alike, and the genuine "version not
        // supported" turns to NAT-PMP.
        let mut m = Mapping::new(0, INTERNAL, gateway(), t0);
        let req = m.poll(t0).remove(0);
        let mut refusal = pcp_answer(&req, 2, ext, 0);
        refusal[24] ^= 1;
        assert_eq!(m.input(0, gateway(), &refusal, t0), Outcome::Ignored);
        assert!(m.pending());
        let mut genuine = pcp_answer(&req, PCP_UNSUPP_VERSION, ext, 0);
        genuine[0] = 1;
        assert_eq!(m.input(0, gateway(), &genuine, t0), Outcome::Partial);
        assert_eq!((m.proto, m.poll(t0).len()), (Proto::NatPmp, 2));
    }

    #[test]
    fn nat_pmp_renewals_need_only_the_mapping_answer() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let ext = SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, 7), 61001);
        let pmp = |m: &mut Mapping, now: Instant| {
            let req = m.poll(now).remove(0);
            assert_eq!(
                m.input(0, gateway(), &pmp_answer(&req, INTERNAL, 0), now),
                Outcome::Partial
            );
            m.poll(now)
        };
        let mut m = Mapping::new(0, INTERNAL, gateway(), t0);
        let reqs = pmp(&mut m, t0);
        m.input(0, gateway(), &pmp_answer(&reqs[0], ext, 60), t0);
        m.input(0, gateway(), &pmp_answer(&reqs[1], ext, 60), t0);
        assert_eq!(m.deadline(), Some(at(30_000)));
        // The address answer of the renewal is lost: the mapping answer alone renews, with
        // a short grant renewed at half of it.
        let reqs = m.poll(at(30_000));
        assert_eq!(
            m.input(0, gateway(), &pmp_answer(&reqs[1], ext, 4), at(30_000)),
            Outcome::Mapped(ext)
        );
        assert_eq!(m.deadline(), Some(at(32_000)));
        // Its address answer failing then changes nothing.
        let mut failed = pmp_answer(&reqs[0], ext, 0);
        failed[3] = 3;
        assert_eq!(m.input(0, gateway(), &failed, at(30_100)), Outcome::Ignored);
        assert_eq!(m.deadline(), Some(at(32_000)));
        // A grant whose address comes after it lapsed isn't a mapping.
        let mut m = Mapping::new(0, INTERNAL, gateway(), t0);
        let reqs = pmp(&mut m, t0);
        m.input(0, gateway(), &pmp_answer(&reqs[1], ext, 60), t0);
        m.input(0, gateway(), &pmp_answer(&reqs[0], ext, 60), at(400));
        let reqs = m.poll(at(30_000));
        let mut fresh = Mapping::new(0, INTERNAL, gateway(), t0);
        let first = pmp(&mut fresh, t0);
        assert_eq!(
            fresh.input(0, gateway(), &pmp_answer(&first[1], ext, 60), t0),
            Outcome::Partial
        );
        assert_eq!(
            fresh.input(0, gateway(), &pmp_answer(&first[0], ext, 60), at(61_000)),
            Outcome::Failed
        );
        assert_eq!(fresh.external(), None);
        // A first grant too short to be used ends it, before the address comes or after.
        for address_first in [false, true] {
            let mut short = Mapping::new(0, INTERNAL, gateway(), t0);
            let reqs = pmp(&mut short, t0);
            if address_first {
                short.input(0, gateway(), &pmp_answer(&reqs[0], ext, 0), t0);
            }
            let grant = pmp_answer(&reqs[1], ext, 59);
            assert_eq!(short.input(0, gateway(), &grant, t0), Outcome::Failed);
            assert!(!short.pending() && short.external().is_none());
        }
        // A refused renewal: kept until it expires, and not asked for again.
        let mut refused = pmp_answer(&reqs[1], ext, 0);
        refused[3] = 2;
        assert_eq!(m.input(0, gateway(), &refused, at(30_000)), Outcome::Failed);
        assert_eq!(m.external(), Some(ext));
        assert_eq!(m.deadline(), Some(at(60_000)));
        // A late grant answering an earlier request doesn't take renewals up again.
        assert_eq!(
            m.input(0, gateway(), &pmp_answer(&reqs[1], ext, 60), at(30_200)),
            Outcome::Ignored
        );
        assert_eq!(m.deadline(), Some(at(60_000)));
        assert!(m.poll(at(60_000)).is_empty());
        assert_eq!(m.external(), None);
    }

    #[test]
    fn a_silent_router_doesnt_map() {
        let t0 = Instant::now();
        let mut m = Mapping::new(0, INTERNAL, gateway(), t0);
        let mut sent = 0;
        let mut now = t0;
        while m.pending() {
            sent += m.poll(now).len();
            now = m.deadline().unwrap_or(now);
        }
        assert_eq!(sent, RETRANSMITS.len());
        assert!(now - t0 <= Duration::from_secs(3));
        assert!(m.delete().is_empty() || m.external().is_none());
        assert_eq!(m.deadline(), None);
    }

    #[test]
    fn refusals_and_bad_answers() {
        let t0 = Instant::now();
        let mut m = Mapping::new(0, INTERNAL, gateway(), t0);
        let req = m.poll(t0).remove(0);
        let ext = SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, 7), 61000);
        // Truncated, padded to no multiple of 4, or an unspecified address: not a mapping.
        assert_eq!(
            m.input(0, gateway(), &pcp_answer(&req, 0, ext, 600)[..40], t0),
            Outcome::Ignored
        );
        let mut long = pcp_answer(&req, 0, ext, 600);
        long.push(0);
        assert_eq!(m.input(0, gateway(), &long, t0), Outcome::Ignored);
        // "Version not supported" counts only in a whole answer to this request.
        let mut other = pcp_answer(&req, PCP_UNSUPP_VERSION, ext, 0);
        other[0] = 1;
        assert_eq!(m.input(0, gateway(), &other[..4], t0), Outcome::Ignored);
        assert_eq!(m.input(0, gateway(), &other[..24], t0), Outcome::Ignored);
        assert_eq!(m.proto, Proto::Pcp);
        // It may have the router's version instead of ours, which nothing else may.
        let mut v1 = pcp_answer(&req, 0, ext, 600);
        v1[0] = 1;
        assert_eq!(m.input(0, gateway(), &v1, t0), Outcome::Ignored);
        v1[3] = PCP_UNSUPP_VERSION;
        assert_eq!(m.input(0, gateway(), &v1, t0), Outcome::Partial);
        assert_eq!((m.proto, m.poll(t0).len()), (Proto::NatPmp, 2));
        for (ip, port) in [
            (Ipv4Addr::UNSPECIFIED, 0),
            (Ipv4Addr::UNSPECIFIED, 61000),
            (*ext.ip(), 0),
        ] {
            let mut m = Mapping::new(0, INTERNAL, gateway(), t0);
            let req = m.poll(t0).remove(0);
            let none = pcp_answer(&req, 0, SocketAddrV4::new(ip, port), 600);
            assert_eq!(m.input(0, gateway(), &none, t0), Outcome::Failed);
            assert!(!m.pending());
        }
        let mut m = Mapping::new(0, INTERNAL, gateway(), t0);
        let req = m.poll(t0).remove(0);
        // NOT_AUTHORIZED.
        assert_eq!(
            m.input(0, gateway(), &pcp_answer(&req, 2, ext, 0), t0),
            Outcome::Failed
        );
        assert_eq!(m.deadline(), None);
    }
}
