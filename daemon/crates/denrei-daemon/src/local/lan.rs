//! Which peers the local path talks to: only those on the local network
//! (docs/spec/04-transport.md#local-path).
//!
//! The listener is on every interface, so a peer from beyond the local network (over routed
//! IPv6, or a VPN) could reach the handshake. Such a connection is closed at accept, before
//! anything is read. A peer is local when its address is loopback, link-local, or inside the
//! prefix of one of the Mac's own addresses, on an interface that is up and isn't a
//! point-to-point link (tunnels and VPNs); an IPv6 prefix counts as /64 at the longest. An
//! IPv4-mapped IPv6 address counts as its IPv4 address.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use tokio::time::Instant;

/// The interfaces' prefixes are read again at accept when they are older than this: a
/// network joined or left counts this soon, and however many peers come, they are read no
/// more often.
const MAX_AGE: Duration = Duration::from_millis(250);
/// At most one log line about dropped peers in this time.
const LOG_EVERY: Duration = Duration::from_secs(10);

/// A prefix of one of the Mac's own addresses: the address and its netmask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Net {
    V4 { addr: u32, mask: u32 },
    V6 { addr: u128, mask: u128 },
}

impl Net {
    /// The prefix of `ip` under `mask`, if both are of one family and the mask isn't empty
    /// (which would take in every address). An IPv6 prefix other than link-local is no
    /// longer than /64, the size of a LAN: an address given alone (a /128 from DHCPv6)
    /// still takes in the peers on its /64.
    pub fn new(ip: IpAddr, mask: IpAddr) -> Option<Net> {
        match (ip, mask) {
            (IpAddr::V4(a), IpAddr::V4(m)) if m.to_bits() != 0 => Some(Net::V4 {
                addr: a.to_bits(),
                mask: m.to_bits(),
            }),
            (IpAddr::V6(a), IpAddr::V6(m)) if m.to_bits() != 0 => Some(Net::V6 {
                addr: a.to_bits(),
                mask: if a.is_unicast_link_local() {
                    m.to_bits()
                } else {
                    m.to_bits() & (u128::MAX << 64)
                },
            }),
            _ => None,
        }
    }

    /// The interface's own address.
    pub fn own(&self) -> IpAddr {
        match *self {
            Net::V4 { addr, .. } => IpAddr::V4(addr.into()),
            Net::V6 { addr, .. } => IpAddr::V6(addr.into()),
        }
    }

    /// The prefix's length in bits.
    pub fn len(&self) -> u32 {
        match *self {
            Net::V4 { mask, .. } => mask.count_ones(),
            Net::V6 { mask, .. } => mask.count_ones(),
        }
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        match (*self, ip) {
            (Net::V4 { addr, mask }, IpAddr::V4(p)) => (p.to_bits() ^ addr) & mask == 0,
            (Net::V6 { addr, mask }, IpAddr::V6(p)) => (p.to_bits() ^ addr) & mask == 0,
            _ => false,
        }
    }
}

/// Whether `peer` is on the local network, given the prefixes of the Mac's own addresses.
pub fn is_local(peer: IpAddr, nets: &[Net]) -> bool {
    let peer = peer.to_canonical();
    let fixed = match peer {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unicast_link_local(),
    };
    fixed || (!peer.is_unspecified() && nets.iter().any(|n| n.contains(peer)))
}

/// Decides at accept, with the interfaces' prefixes read now and then.
pub struct Gate {
    nets: Vec<Net>,
    read_at: Option<Instant>,
    read: fn() -> Vec<Net>,
    dropped: u64,
    logged_at: Option<Instant>,
}

impl Gate {
    pub fn new() -> Self {
        Self::with_reader(interface_nets)
    }

    fn with_reader(read: fn() -> Vec<Net>) -> Self {
        Self {
            nets: Vec::new(),
            read_at: None,
            read,
            dropped: 0,
            logged_at: None,
        }
    }

    /// Whether a connection from `peer` is served. One that isn't is counted, and logged
    /// now and then.
    pub fn admits(&mut self, peer: IpAddr, now: Instant) -> bool {
        if self
            .read_at
            .is_none_or(|at| now.saturating_duration_since(at) >= MAX_AGE)
        {
            self.nets = (self.read)();
            self.read_at = Some(now);
        }
        let local = is_local(peer, &self.nets);
        if !local {
            self.dropped += 1;
            if self
                .logged_at
                .is_none_or(|at| now.saturating_duration_since(at) >= LOG_EVERY)
            {
                tracing::debug!(
                    %peer,
                    dropped = self.dropped,
                    "a connection from beyond the local network; closed"
                );
                self.dropped = 0;
                self.logged_at = Some(now);
            }
        }
        local
    }
}

/// The prefixes of the addresses of the interfaces that are up and not point-to-point.
pub fn interface_nets() -> Vec<Net> {
    let mut out = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `head` with a list freed below with freeifaddrs.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return out;
    }
    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: `cur` is a node of the list getifaddrs returned, not yet freed.
        let ifa = unsafe { &*cur };
        cur = ifa.ifa_next;
        let flags = ifa.ifa_flags as libc::c_int;
        if flags & libc::IFF_UP == 0 || flags & libc::IFF_POINTOPOINT != 0 {
            continue;
        }
        // SAFETY: the pointers are null or point at sockaddrs owned by the list.
        let (ip, mask) = unsafe { (ip_of(ifa.ifa_addr), mask_of(ifa.ifa_addr, ifa.ifa_netmask)) };
        if let Some(net) = ip.zip(mask).and_then(|(ip, mask)| Net::new(ip, mask)) {
            out.push(net);
        }
    }
    // SAFETY: `head` came from getifaddrs and is freed once.
    unsafe { libc::freeifaddrs(head) };
    out
}

/// At most this many addresses in `welcome`.
const MAX_OWN: usize = 8;

/// The Mac's own addresses that a device on its network could reach the local path at, with
/// `port`, as `welcome` lists them: IPv4 first, without loopback, link-local or multicast
/// addresses, at most [`MAX_OWN`].
pub fn own_addresses(port: u16) -> Vec<String> {
    listed(&interface_nets(), port)
}

fn listed(nets: &[Net], port: u16) -> Vec<String> {
    let mut v4 = Vec::new();
    let mut v6 = Vec::new();
    for n in nets {
        match n.own() {
            IpAddr::V4(a)
                if !(a.is_loopback()
                    || a.is_link_local()
                    || a.is_unspecified()
                    || a.is_multicast()) =>
            {
                v4.push(format!("{a}:{port}"))
            }
            IpAddr::V6(a)
                if !(a.is_loopback()
                    || a.is_unicast_link_local()
                    || a.is_unspecified()
                    || a.is_multicast()) =>
            {
                v6.push(format!("[{a}]:{port}"))
            }
            _ => {}
        }
    }
    v4.extend(v6);
    v4.dedup();
    v4.truncate(MAX_OWN);
    v4
}

/// The index of the interface that has address `own`, if one that is up has it.
pub fn interface_index(own: IpAddr) -> Option<u32> {
    let mut found = None;
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `head` with a list freed below with freeifaddrs.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return None;
    }
    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: `cur` is a node of the list getifaddrs returned, not yet freed.
        let ifa = unsafe { &*cur };
        cur = ifa.ifa_next;
        if ifa.ifa_flags as libc::c_int & libc::IFF_UP == 0 {
            continue;
        }
        // SAFETY: the pointer is null or points at a sockaddr owned by the list.
        if unsafe { ip_of(ifa.ifa_addr) } == Some(own) {
            // SAFETY: `ifa_name` is the interface's NUL-terminated name, owned by the list.
            let index = unsafe { libc::if_nametoindex(ifa.ifa_name) };
            if index != 0 {
                found = Some(index);
                break;
            }
        }
    }
    // SAFETY: `head` came from getifaddrs and is freed once.
    unsafe { libc::freeifaddrs(head) };
    found
}

/// The address in an AF_INET or AF_INET6 sockaddr.
///
/// SAFETY: `sa` is null or points at a sockaddr of the size its family says.
unsafe fn ip_of(sa: *const libc::sockaddr) -> Option<IpAddr> {
    if sa.is_null() {
        return None;
    }
    // SAFETY: as the caller promises.
    unsafe {
        match i32::from((*sa).sa_family) {
            libc::AF_INET => {
                let sin = &*sa.cast::<libc::sockaddr_in>();
                Some(IpAddr::V4(Ipv4Addr::from(u32::from_be(
                    sin.sin_addr.s_addr,
                ))))
            }
            libc::AF_INET6 => {
                let sin6 = &*sa.cast::<libc::sockaddr_in6>();
                Some(IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr)))
            }
            _ => None,
        }
    }
}

/// The netmask of an address, in the address's family. The BSDs may give a netmask
/// sockaddr with no family and only as long as its nonzero bytes: the bytes past its
/// length are zero.
///
/// SAFETY: `addr` points at a sockaddr as for [`ip_of`]; `mask` is null or points at a
/// sockaddr whose length byte (on the BSDs) or family (elsewhere) says how long it is.
unsafe fn mask_of(addr: *const libc::sockaddr, mask: *const libc::sockaddr) -> Option<IpAddr> {
    if addr.is_null() || mask.is_null() {
        return None;
    }
    // SAFETY: as the caller promises.
    let family = i32::from(unsafe { (*addr).sa_family });
    let (size, at, len) = match family {
        libc::AF_INET => (size_of::<libc::sockaddr_in>(), 4, 4),
        libc::AF_INET6 => (size_of::<libc::sockaddr_in6>(), 8, 16),
        _ => return None,
    };
    let mut raw = [0u8; size_of::<libc::sockaddr_in6>()];
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
    // SAFETY: the length byte says how many bytes the sockaddr has.
    let n = usize::from(unsafe { (*mask).sa_len }).min(size);
    #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "freebsd")))]
    let n = size;
    // SAFETY: `n` bytes are readable at `mask`, and `raw` has room for them.
    unsafe { std::ptr::copy_nonoverlapping(mask.cast::<u8>(), raw.as_mut_ptr(), n) };
    let bytes = &raw[at..at + len];
    Some(match family {
        libc::AF_INET => IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(bytes).ok()?)),
        _ => IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(bytes).ok()?)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn net(addr: &str, mask: &str) -> Net {
        Net::new(ip(addr), ip(mask)).unwrap()
    }

    fn v6(addr: &str, len: u32) -> Net {
        let mask = u128::MAX.checked_shl(128 - len).unwrap_or(0);
        net(addr, &Ipv6Addr::from_bits(mask).to_string())
    }

    #[test]
    fn loopback_and_link_local_are_always_local() {
        for p in [
            "127.0.0.1",
            "127.3.2.1",
            "::1",
            "::ffff:127.0.0.1",
            "169.254.10.20",
            "::ffff:169.254.10.20",
            "fe80::1",
            "febf::1",
        ] {
            assert!(is_local(ip(p), &[]), "{p}");
        }
        for p in ["0.0.0.0", "::", "::ffff:0.0.0.0", "fec0::1", "203.0.113.5"] {
            assert!(!is_local(ip(p), &[]), "{p}");
        }
    }

    #[test]
    fn a_personal_hotspot_is_local() {
        // The iPhone's hotspot gives the Mac an address in 172.20.10.0/28.
        let nets = [net("172.20.10.2", "255.255.255.240")];
        for p in ["172.20.10.1", "172.20.10.14", "::ffff:172.20.10.1"] {
            assert!(is_local(ip(p), &nets), "{p}");
        }
        for p in [
            "172.20.10.17",
            "172.20.11.1",
            "10.0.0.1",
            "::ffff:172.20.10.17",
        ] {
            assert!(!is_local(ip(p), &nets), "{p}");
        }
    }

    #[test]
    fn home_wifi_with_global_ipv6_is_local() {
        let nets = [
            net("192.168.1.20", "255.255.255.0"),
            v6("2001:db8:1:2::20", 64),
            v6("2001:db8:1:2:a1b2:c3d4:e5f6:789", 64),
            v6("fd00:1:2:3::20", 64),
        ];
        for p in [
            "192.168.1.30",
            "::ffff:192.168.1.30",
            "2001:db8:1:2:abcd::1",
            "2001:db8:1:2:ffff:ffff:ffff:ffff",
            "fd00:1:2:3::99",
        ] {
            assert!(is_local(ip(p), &nets), "{p}");
        }
        for p in [
            "192.168.2.30",
            "203.0.113.5",
            "::ffff:203.0.113.5",
            "2001:db8:1:3::1",
            "2001:db8:2:2::1",
            "2606:4700::1",
            "fd00:1:2:4::1",
            // An IPv4 address as an IPv6 prefix's member, or the other way round, isn't.
            "::c0a8:11e",
        ] {
            assert!(!is_local(ip(p), &nets), "{p}");
        }
    }

    #[test]
    fn an_ipv6_address_alone_takes_in_its_64() {
        // DHCPv6 without SLAAC: the Mac's global address is a /128.
        let nets = [v6("2001:db8:1:2::20", 128), v6("fd00:1:2:3::20", 96)];
        for p in ["2001:db8:1:2:abcd::1", "fd00:1:2:3:ffff::1"] {
            assert!(is_local(ip(p), &nets), "{p}");
        }
        for p in ["2001:db8:1:3::20", "fd00:1:2:4::20"] {
            assert!(!is_local(ip(p), &nets), "{p}");
        }
        // A shorter prefix stays as it is.
        let wide = [v6("2001:db8:1:2::20", 48)];
        assert!(is_local(ip("2001:db8:1:ffff::1"), &wide));
        assert!(!is_local(ip("2001:db8:2::1"), &wide));
        // Link-local prefixes are kept as given (link-local peers are local anyway).
        assert_eq!(
            v6("fe80::1", 128),
            Net::V6 {
                addr: ip6("fe80::1"),
                mask: u128::MAX
            }
        );
    }

    fn ip6(s: &str) -> u128 {
        s.parse::<Ipv6Addr>().unwrap().to_bits()
    }

    #[test]
    fn prefixes_need_a_mask_of_their_own_family() {
        assert_eq!(Net::new(ip("10.0.0.2"), ip("0.0.0.0")), None);
        assert_eq!(Net::new(ip("2001:db8::2"), ip("::")), None);
        assert_eq!(Net::new(ip("10.0.0.2"), ip("ffff::")), None);
        // A netmask that isn't contiguous is taken bit by bit.
        let odd = [net("10.1.0.2", "255.0.255.0")];
        assert!(is_local(ip("10.9.0.7"), &odd));
        assert!(!is_local(ip("10.1.1.2"), &odd));
    }

    #[test]
    fn this_macs_interfaces_are_read() {
        // Whatever the machine's network: the loopback interface is up and has a prefix.
        let nets = interface_nets();
        assert!(nets.iter().any(|n| n.contains(ip("127.0.0.1"))), "{nets:?}");
        assert!(nets.iter().all(|n| match n {
            Net::V4 { mask, .. } => *mask != 0,
            Net::V6 { mask, .. } => *mask != 0,
        }));
    }

    #[test]
    fn welcome_lists_the_addresses_a_device_on_the_network_could_reach() {
        let nets = [
            v6("2001:db8:1:2::7", 64),
            net("127.0.0.1", "255.0.0.0"),
            v6("fe80::1", 64),
            net("192.168.1.7", "255.255.255.0"),
            net("169.254.3.4", "255.255.0.0"),
        ];
        assert_eq!(
            listed(&nets, 63335),
            vec!["192.168.1.7:63335", "[2001:db8:1:2::7]:63335"]
        );
    }

    #[test]
    fn the_gate_reads_the_prefixes_again_when_needed() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static READS: AtomicUsize = AtomicUsize::new(0);
        fn reader() -> Vec<Net> {
            // A network that comes up at the second read.
            match READS.fetch_add(1, Ordering::SeqCst) {
                0 => Vec::new(),
                _ => vec![
                    Net::new(
                        "192.168.1.20".parse().unwrap(),
                        "255.255.255.0".parse().unwrap(),
                    )
                    .unwrap(),
                ],
            }
        }
        let reads = || READS.load(Ordering::SeqCst);
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut gate = Gate::with_reader(reader);
        // Loopback needs no prefixes, but they are read the first time.
        assert!(gate.admits(ip("::1"), t0));
        assert_eq!(reads(), 1);
        // Within MAX_AGE of the last read, no read again, whoever comes.
        assert!(!gate.admits(ip("192.168.1.30"), ms(100)));
        for i in 0..100 {
            assert!(!gate.admits(ip("203.0.113.5"), ms(100 + i)));
        }
        assert_eq!(reads(), 1);
        // After it, read again: the new network's peer is in.
        assert!(gate.admits(ip("192.168.1.30"), t0 + MAX_AGE));
        assert_eq!(reads(), 2);
        assert!(!gate.admits(ip("203.0.113.5"), t0 + MAX_AGE * 2));
        assert_eq!(reads(), 3);
    }
}
