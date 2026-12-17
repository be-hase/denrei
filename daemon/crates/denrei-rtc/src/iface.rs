//! Local interfaces and the addresses an attempt binds its sockets to
//! (docs/spec/04-transport.md#denrei-rtc, Interfaces).

use std::ffi::CStr;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};

use denrei_proto::rtc::is_signaled_ip;

/// At most this many local addresses per attempt.
pub const MAX_ADDRESSES: usize = 4;

/// Tunnels and VPNs, peer-to-peer Wi-Fi, bridges, and `anpi*`.
const EXCLUDED_PREFIXES: &[&str] = &[
    "utun", "ipsec", "gif", "stf", "awdl", "llw", "bridge", "anpi",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IfAddr {
    pub name: String,
    pub index: u32,
    pub ip: IpAddr,
    pub up: bool,
}

/// Every address of every interface, in the system's order.
pub fn enumerate() -> Vec<IfAddr> {
    let mut out = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `head` with a list we free below with freeifaddrs.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return out;
    }
    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: `cur` is a node of the list getifaddrs returned, not yet freed.
        let ifa = unsafe { &*cur };
        cur = ifa.ifa_next;
        if ifa.ifa_addr.is_null() || ifa.ifa_name.is_null() {
            continue;
        }
        // SAFETY: a non-null ifa_addr points at a sockaddr whose family says its type.
        let ip = unsafe {
            match i32::from((*ifa.ifa_addr).sa_family) {
                libc::AF_INET => {
                    let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    IpAddr::V4(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)))
                }
                libc::AF_INET6 => {
                    let sin6 = &*(ifa.ifa_addr as *const libc::sockaddr_in6);
                    IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr))
                }
                _ => continue,
            }
        };
        // SAFETY: ifa_name is a NUL-terminated string owned by the list.
        let cname = unsafe { CStr::from_ptr(ifa.ifa_name) };
        // SAFETY: if_nametoindex reads the NUL-terminated name.
        let index = unsafe { libc::if_nametoindex(cname.as_ptr()) };
        out.push(IfAddr {
            name: cname.to_string_lossy().into_owned(),
            index,
            ip,
            up: ifa.ifa_flags & libc::IFF_UP as u32 != 0,
        });
    }
    // SAFETY: `head` came from getifaddrs and is freed once.
    unsafe { libc::freeifaddrs(head) };
    out
}

/// The local address the default route uses, per family. Connecting a UDP socket sends
/// nothing; it only looks up the route.
pub fn default_route_addresses() -> Vec<IpAddr> {
    let probes: [(&str, &str); 2] = [("0.0.0.0:0", "192.0.2.1:9"), ("[::]:0", "[2001:db8::1]:9")];
    probes
        .iter()
        .filter_map(|(bind, to)| {
            let s = UdpSocket::bind(bind).ok()?;
            s.connect(to.parse::<SocketAddr>().ok()?).ok()?;
            Some(s.local_addr().ok()?.ip())
        })
        .collect()
}

fn usable_ip(ip: IpAddr, allow_loopback: bool) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            (allow_loopback || !v4.is_loopback()) && !v4.is_link_local() && !v4.is_unspecified()
        }
        IpAddr::V6(v6) => (allow_loopback && v6.is_loopback()) || is_signaled_ip(IpAddr::V6(v6)),
    }
}

/// What a selection starts from besides the addresses.
#[derive(Debug, Clone, Default)]
pub struct Selection<'a> {
    /// Names to use instead of the default ones, in order (the configuration).
    pub only: Option<&'a [String]>,
    /// Names to put first, in order (on iOS, `NWPathMonitor`'s order).
    pub order: &'a [String],
    /// Addresses of the default route, whose interfaces go first otherwise.
    pub default_route: &'a [IpAddr],
    pub allow_loopback: bool,
}

/// The addresses an attempt binds: at most 4, at most one per family per interface.
pub fn select(all: &[IfAddr], sel: &Selection) -> Vec<IfAddr> {
    let named = |a: &IfAddr| match sel.only {
        Some(names) => names.contains(&a.name),
        None => !EXCLUDED_PREFIXES.iter().any(|p| a.name.starts_with(p)),
    };
    let mut cands: Vec<&IfAddr> = all
        .iter()
        .filter(|a| a.up && a.index != 0 && named(a) && usable_ip(a.ip, sel.allow_loopback))
        .collect();
    // Interface rank: the configured order, else the given order, then the default route's
    // interfaces, then the system's order (a stable sort keeps it).
    let order: &[String] = sel.only.unwrap_or(sel.order);
    let default_ifaces: Vec<&str> = all
        .iter()
        .filter(|a| sel.default_route.contains(&a.ip))
        .map(|a| a.name.as_str())
        .collect();
    let rank = |a: &IfAddr| -> (usize, usize) {
        let pos = order
            .iter()
            .position(|n| *n == a.name)
            .unwrap_or(usize::MAX);
        let def = if default_ifaces.contains(&a.name.as_str()) {
            0
        } else {
            1
        };
        (pos, def)
    };
    cands.sort_by_key(|a| rank(a));
    let mut out: Vec<IfAddr> = Vec::new();
    for a in cands {
        if out.len() == MAX_ADDRESSES {
            break;
        }
        if out
            .iter()
            .any(|o| o.name == a.name && o.ip.is_ipv4() == a.ip.is_ipv4())
        {
            continue;
        }
        out.push(a.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(name: &str, index: u32, ip: &str) -> IfAddr {
        IfAddr {
            name: name.into(),
            index,
            ip: ip.parse().unwrap(),
            up: true,
        }
    }

    #[test]
    fn selection_rules() {
        let all = vec![
            a("lo0", 1, "127.0.0.1"),
            a("lo0", 1, "::1"),
            a("en0", 4, "192.168.1.5"),
            a("en0", 4, "169.254.3.3"),
            a("en0", 4, "fe80::1"),
            a("en0", 4, "fd00::5"),
            a("en0", 4, "2606:4700::5"),
            a("en0", 4, "2606:4700::6"),
            a("utun3", 9, "10.8.0.2"),
            a("awdl0", 10, "2606:4700::7"),
            a("bridge100", 11, "192.168.2.1"),
            IfAddr {
                up: false,
                ..a("en1", 5, "203.0.113.9")
            },
            a("pdp_ip0", 6, "100.70.0.1"),
            a("pdp_ip0", 6, "2a00:1450::1"),
            a("en7", 7, "172.20.0.4"),
        ];
        let names = |v: Vec<IfAddr>| -> Vec<String> {
            v.into_iter()
                .map(|x| format!("{} {}", x.name, x.ip))
                .collect()
        };
        let def: Vec<IpAddr> = vec!["100.70.0.1".parse().unwrap()];
        let got = select(
            &all,
            &Selection {
                default_route: &def,
                ..Default::default()
            },
        );
        assert_eq!(
            names(got),
            [
                "pdp_ip0 100.70.0.1",
                "pdp_ip0 2a00:1450::1",
                "en0 192.168.1.5",
                "en0 2606:4700::5"
            ]
        );
        let order = vec!["en7".to_string(), "en0".to_string()];
        let got = select(
            &all,
            &Selection {
                order: &order,
                default_route: &def,
                ..Default::default()
            },
        );
        assert_eq!(
            names(got),
            [
                "en7 172.20.0.4",
                "en0 192.168.1.5",
                "en0 2606:4700::5",
                "pdp_ip0 100.70.0.1"
            ]
        );
        let only = vec!["utun3".to_string()];
        let got = select(
            &all,
            &Selection {
                only: Some(&only),
                ..Default::default()
            },
        );
        assert_eq!(names(got), ["utun3 10.8.0.2"]);
        let only = vec!["lo0".to_string()];
        let sel = Selection {
            only: Some(&only),
            ..Default::default()
        };
        assert!(select(&all, &sel).is_empty());
        let got = select(
            &all,
            &Selection {
                allow_loopback: true,
                ..sel
            },
        );
        assert_eq!(names(got), ["lo0 127.0.0.1", "lo0 ::1"]);
    }

    #[test]
    fn enumerates_loopback() {
        let all = enumerate();
        assert!(
            all.iter()
                .any(|a| a.ip == IpAddr::V4(Ipv4Addr::LOCALHOST) && a.index != 0)
        );
    }
}
