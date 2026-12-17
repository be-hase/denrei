//! Wire forms of the internet path: the compact `ice` object of the signaling messages, its
//! candidate strings and their classes, and the fragments a frame travels in on the data
//! channel (docs/spec/05-protocol.md#signaling-messages, docs/spec/04-transport.md#ice).
//!
//! Everything here is pure: `denrei-rtc` uses it for its sessions, and the signaling code uses it
//! to check an `ice` before reserving anything for it.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::ops::RangeInclusive;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ProtoError;
use crate::ids::{b64, unb64};
use crate::local::MAX_FRAME;

/// At most this many candidates in `ice.c`.
pub const MAX_CANDIDATES: usize = 8;
/// A candidate string is at most this many bytes.
pub const MAX_CANDIDATE_LEN: usize = 128;
/// Length of the ICE username fragment, in ice-chars.
pub const UFRAG_LEN: RangeInclusive<usize> = 4..=32;
/// Length of the ICE password, in ice-chars.
pub const PWD_LEN: RangeInclusive<usize> = 22..=64;
/// Length of a candidate's foundation, in ice-chars.
pub const FOUNDATION_LEN: RangeInclusive<usize> = 1..=32;

/// `A-Z`, `a-z`, `0-9`, `+` and `/` (RFC 8839).
pub fn is_ice_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'+' || b == b'/'
}

fn ice_chars(s: &str, len: RangeInclusive<usize>) -> bool {
    len.contains(&s.len()) && s.bytes().all(is_ice_char)
}

/// The compact `ice` object: `{"u", "p", "fp", "c"}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ice {
    pub ufrag: String,
    pub pwd: String,
    /// SHA-256 of the sender's DTLS certificate (DER).
    pub fingerprint: [u8; 32],
    /// Candidate strings, in the sender's order.
    pub candidates: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Wire {
    u: String,
    p: String,
    fp: String,
    c: Vec<String>,
}

impl Ice {
    /// The JSON object as it goes into an offer or answer.
    pub fn to_value(&self) -> Value {
        serde_json::to_value(Wire {
            u: self.ufrag.clone(),
            p: self.pwd.clone(),
            fp: b64(&self.fingerprint),
            c: self.candidates.clone(),
        })
        .expect("plain strings serialize")
    }

    pub fn to_json(&self) -> String {
        self.to_value().to_string()
    }

    /// Parses and checks an `ice` object against every limit. An error means the `ice` is
    /// malformed: the message carrying it is dropped.
    pub fn from_value(v: &Value) -> Result<Ice, ProtoError> {
        let w: Wire =
            serde_json::from_value(v.clone()).map_err(|_| ProtoError::Malformed("ice"))?;
        let fingerprint: [u8; 32] = unb64(&w.fp)
            .ok()
            .and_then(|b| b.try_into().ok())
            .ok_or(ProtoError::Malformed("ice fingerprint"))?;
        let ice = Ice {
            ufrag: w.u,
            pwd: w.p,
            fingerprint,
            candidates: w.c,
        };
        ice.validate()?;
        Ok(ice)
    }

    pub fn parse(json: &[u8]) -> Result<Ice, ProtoError> {
        let v: Value = serde_json::from_slice(json).map_err(|_| ProtoError::Malformed("ice"))?;
        Ice::from_value(&v)
    }

    /// Checks the limits of 05-protocol. Candidates of classes that aren't signaled are not
    /// errors here; [`Ice::usable_candidates`] drops them.
    pub fn validate(&self) -> Result<(), ProtoError> {
        if !ice_chars(&self.ufrag, UFRAG_LEN) {
            return Err(ProtoError::Malformed("ice ufrag"));
        }
        if !ice_chars(&self.pwd, PWD_LEN) {
            return Err(ProtoError::Malformed("ice password"));
        }
        if self.candidates.len() > MAX_CANDIDATES {
            return Err(ProtoError::Malformed("ice candidate count"));
        }
        for c in &self.candidates {
            Candidate::parse(c)?;
        }
        Ok(())
    }

    /// The candidates of signaled classes, in order. `allow_any_class` keeps every well-formed
    /// candidate; only tests set it.
    pub fn usable_candidates(&self, allow_any_class: bool) -> Vec<Candidate> {
        self.candidates
            .iter()
            .filter_map(|s| Candidate::parse(s).ok())
            .filter(|c| allow_any_class || c.is_signaled_class())
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CandidateType {
    Host,
    Srflx,
}

impl CandidateType {
    pub fn as_str(self) -> &'static str {
        match self {
            CandidateType::Host => "host",
            CandidateType::Srflx => "srflx",
        }
    }
}

/// One candidate string: `"<foundation> <component> <priority> <ip> <port> <type>"`, UDP only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub foundation: String,
    /// Always 1.
    pub component: u16,
    pub priority: u32,
    pub addr: SocketAddr,
    pub kind: CandidateType,
}

/// A decimal without sign or leading zeros, in `range`.
fn decimal(s: &str, range: RangeInclusive<u64>) -> Option<u64> {
    if s.is_empty() || s.len() > 10 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if s.len() > 1 && s.starts_with('0') {
        return None;
    }
    let n: u64 = s.parse().ok()?;
    range.contains(&n).then_some(n)
}

impl Candidate {
    pub fn parse(s: &str) -> Result<Candidate, ProtoError> {
        let bad = ProtoError::Malformed("ice candidate");
        if s.len() > MAX_CANDIDATE_LEN {
            return Err(bad);
        }
        let f: Vec<&str> = s.split(' ').collect();
        let [foundation, component, priority, ip, port, kind] = f[..] else {
            return Err(bad);
        };
        if !ice_chars(foundation, FOUNDATION_LEN) || component != "1" {
            return Err(bad);
        }
        let priority = decimal(priority, 1..=u32::MAX as u64).ok_or(bad)? as u32;
        // `IpAddr` accepts plain literals only: no zone id, no brackets, no octal octets.
        let ip: IpAddr = ip
            .parse()
            .map_err(|_| ProtoError::Malformed("ice candidate"))?;
        let port = decimal(port, 1..=65535).ok_or(ProtoError::Malformed("ice candidate"))? as u16;
        let kind = match kind {
            "host" => CandidateType::Host,
            "srflx" => CandidateType::Srflx,
            _ => return Err(ProtoError::Malformed("ice candidate")),
        };
        Ok(Candidate {
            foundation: foundation.to_owned(),
            component: 1,
            priority,
            addr: SocketAddr::new(ip, port),
            kind,
        })
    }

    /// Whether this candidate may be signaled and paired: its address is global unicast.
    pub fn is_signaled_class(&self) -> bool {
        is_signaled_ip(self.addr.ip())
    }
}

impl fmt::Display for Candidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {} {} {} {} {}",
            self.foundation,
            self.component,
            self.priority,
            self.addr.ip(),
            self.addr.port(),
            self.kind.as_str()
        )
    }
}

/// Global unicast: the class of addresses that may be signaled and paired
/// (docs/spec/04-transport.md#ice). Private, unique local, loopback, link-local, shared
/// (100.64/10), multicast, broadcast, unspecified, documentation, benchmarking and every other
/// special-purpose address are not.
pub fn is_signaled_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_global_v4(v4),
        IpAddr::V6(v6) => is_global_v6(v6),
    }
}

/// Every block of the IANA IPv4 Special-Purpose Address Registry, and multicast. A block is
/// left out whatever its "Globally Reachable" column says: the reachable ones are anycast
/// service addresses (PCP, TURN, AS112, AMT), never a host's own address.
const SPECIAL_V4: &[([u8; 4], u32)] = &[
    ([0, 0, 0, 0], 8),          // "this network"
    ([10, 0, 0, 0], 8),         // private use
    ([100, 64, 0, 0], 10),      // shared address space (carrier NAT)
    ([127, 0, 0, 0], 8),        // loopback
    ([169, 254, 0, 0], 16),     // link local
    ([172, 16, 0, 0], 12),      // private use
    ([192, 0, 0, 0], 24),       // IETF protocol assignments (PCP and TURN anycast, NAT64 discovery)
    ([192, 0, 2, 0], 24),       // documentation
    ([192, 31, 196, 0], 24),    // AS112-v4
    ([192, 52, 193, 0], 24),    // AMT
    ([192, 88, 99, 0], 24),     // deprecated 6to4 relay anycast, 6a44 relay anycast
    ([192, 168, 0, 0], 16),     // private use
    ([192, 175, 48, 0], 24),    // direct delegation AS112 service
    ([198, 18, 0, 0], 15),      // benchmarking
    ([198, 51, 100, 0], 24),    // documentation
    ([203, 0, 113, 0], 24),     // documentation
    ([224, 0, 0, 0], 4),        // multicast (its own registry)
    ([240, 0, 0, 0], 4),        // reserved
    ([255, 255, 255, 255], 32), // limited broadcast
];

/// The blocks of the IANA IPv6 Special-Purpose Address Registry inside global unicast
/// (2000::/3), left out whatever their "Globally Reachable" column says, as for IPv4. The
/// registry's other blocks (loopback, unspecified, IPv4-mapped, the IPv4-IPv6 translation
/// prefixes, discard-only, the dummy prefix, SRv6 SIDs, unique local, link-local) and multicast
/// lie outside 2000::/3.
const SPECIAL_V6: &[([u16; 3], u32)] = &[
    ([0x2001, 0x0000, 0], 23), // IETF protocol assignments: Teredo, PCP, TURN and DNS-SD
    //                            anycast, benchmarking, AMT, AS112-v6, ORCHID, ORCHIDv2, DETs
    ([0x2001, 0x0db8, 0], 32),      // documentation
    ([0x2002, 0x0000, 0], 16),      // 6to4
    ([0x2620, 0x004f, 0x8000], 48), // direct delegation AS112 service
    ([0x3fff, 0x0000, 0], 20),      // documentation
];

fn in_v4(ip: Ipv4Addr, net: [u8; 4], bits: u32) -> bool {
    let mask = if bits == 0 {
        0
    } else {
        u32::MAX << (32 - bits)
    };
    u32::from(ip) & mask == u32::from(Ipv4Addr::from(net)) & mask
}

fn is_global_v4(ip: Ipv4Addr) -> bool {
    !SPECIAL_V4.iter().any(|&(net, bits)| in_v4(ip, net, bits))
}

fn in_v6(ip: Ipv6Addr, net: [u16; 3], bits: u32) -> bool {
    let a = u128::from(ip);
    let n = (u128::from(net[0]) << 112) | (u128::from(net[1]) << 96) | (u128::from(net[2]) << 80);
    let mask = u128::MAX << (128 - bits);
    a & mask == n & mask
}

fn is_global_v6(ip: Ipv6Addr) -> bool {
    in_v6(ip, [0x2000, 0, 0], 3) && !SPECIAL_V6.iter().any(|&(net, bits)| in_v6(ip, net, bits))
}

/// A data channel message is at most this many bytes, the flags byte included.
pub const MAX_MESSAGE: usize = 65536;
/// Payload bytes per message.
pub const MAX_CHUNK: usize = MAX_MESSAGE - 1;
/// Bit 0: more messages of this frame follow.
pub const FLAG_MORE: u8 = 0x01;
/// Bit 1: the first message of a frame.
pub const FLAG_FIRST: u8 = 0x02;
/// A frame must be complete this long after its first message.
pub const PARTIAL_FRAME_LIMIT: Duration = Duration::from_secs(10);

/// The message of `frame` that starts at payload offset `offset`, and the offset after it.
/// The frame's last message is the one whose next offset is `frame.len()`. An empty frame is
/// one message with no payload.
pub fn message_at(frame: &[u8], offset: usize) -> (Vec<u8>, usize) {
    let end = (offset + MAX_CHUNK).min(frame.len());
    let mut flags = 0;
    if offset == 0 {
        flags |= FLAG_FIRST;
    }
    if end < frame.len() {
        flags |= FLAG_MORE;
    }
    let mut m = Vec::with_capacity(1 + end - offset);
    m.push(flags);
    m.extend_from_slice(&frame[offset..end]);
    (m, end)
}

/// Every message of `frame`, in order.
pub fn split(frame: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut offset = 0;
    loop {
        let (m, next) = message_at(frame, offset);
        out.push(m);
        if next == frame.len() {
            return out;
        }
        offset = next;
    }
}

/// Reassembles received messages into frames, one frame at a time.
#[derive(Debug, Default)]
pub struct Reassembler {
    buf: Vec<u8>,
    started: Option<Instant>,
}

impl Reassembler {
    /// Adds one message. Returns the frame once its last message is in. Every error is a
    /// protocol violation that closes the attempt.
    pub fn push(&mut self, msg: &[u8], now: Instant) -> Result<Option<Vec<u8>>, ProtoError> {
        let (more, payload) = self.admit(msg, now)?;
        self.buf.extend_from_slice(payload);
        if more {
            return Ok(None);
        }
        self.started = None;
        Ok(Some(std::mem::take(&mut self.buf)))
    }

    /// Checks one message against the frame under way, or starts one with it. Returns
    /// whether more messages follow, and the payload to add.
    fn admit<'a>(&mut self, msg: &'a [u8], now: Instant) -> Result<(bool, &'a [u8]), ProtoError> {
        let bad = ProtoError::Malformed("data channel message");
        let (&flags, payload) = msg.split_first().ok_or(bad)?;
        if msg.len() > MAX_MESSAGE || flags & !(FLAG_MORE | FLAG_FIRST) != 0 {
            return Err(ProtoError::Malformed("data channel message"));
        }
        match (flags & FLAG_FIRST != 0, self.started) {
            (true, Some(_)) => return Err(ProtoError::Malformed("interleaved frame")),
            (false, None) => return Err(ProtoError::Malformed("data channel message")),
            (true, None) => self.started = Some(now),
            (false, Some(_)) => {}
        }
        self.check(now)?;
        if self.buf.len() + payload.len() > MAX_FRAME {
            return Err(ProtoError::TooLarge);
        }
        Ok((flags & FLAG_MORE != 0, payload))
    }

    /// When the frame under way must be complete, if one is.
    pub fn deadline(&self) -> Option<Instant> {
        self.started.map(|t| t + PARTIAL_FRAME_LIMIT)
    }

    /// Fails once the frame under way is older than [`PARTIAL_FRAME_LIMIT`].
    pub fn check(&self, now: Instant) -> Result<(), ProtoError> {
        match self.deadline() {
            Some(d) if now >= d => Err(ProtoError::Malformed("unfinished frame")),
            _ => Ok(()),
        }
    }

    /// Bytes held for the frame under way.
    pub fn pending(&self) -> usize {
        self.buf.len()
    }
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ice() -> Ice {
        Ice {
            ufrag: "abcd".into(),
            pwd: "abcdefghijklmnopqrstuv".into(),
            fingerprint: [7; 32],
            candidates: vec![
                "1 1 2130706431 8.8.8.8 50000 host".into(),
                "2 1 1694498815 2606:4700:4700::1111 61000 srflx".into(),
            ],
        }
    }

    #[test]
    fn ice_round_trip() {
        let i = ice();
        assert_eq!(Ice::parse(i.to_json().as_bytes()).unwrap(), i);
        for s in &i.candidates {
            assert_eq!(Candidate::parse(s).unwrap().to_string(), *s);
        }
    }

    #[test]
    fn ice_limits() {
        let ok = ice().to_value();
        let with = |k: &str, v: Value| {
            let mut x = ok.clone();
            x[k] = v;
            Ice::from_value(&x)
        };
        assert!(with("u", json!("abc")).is_err());
        assert!(with("u", json!("a".repeat(33))).is_err());
        assert!(with("u", json!("ab-d")).is_err());
        assert!(with("u", json!("a".repeat(32))).is_ok());
        assert!(with("p", json!("a".repeat(21))).is_err());
        assert!(with("p", json!("a".repeat(65))).is_err());
        assert!(with("p", json!("+/".repeat(32))).is_ok());
        assert!(with("fp", json!(b64(&[1; 31]))).is_err());
        assert!(with("fp", json!(b64(&[1; 33]))).is_err());
        assert!(with("fp", json!("AAAA=")).is_err());
        assert!(with("c", json!(vec!["1 1 1 8.8.8.8 1 host"; 9])).is_err());
        assert!(with("c", json!(vec!["1 1 1 8.8.8.8 1 host"; 8])).is_ok());
        assert!(with("c", json!([])).is_ok());
        assert!(Ice::parse(b"{").is_err());
        assert!(Ice::parse(br#"{"u":"abcd"}"#).is_err());
    }

    #[test]
    fn candidate_syntax() {
        for bad in [
            "",
            "1 1 1 8.8.8.8 1",
            "1 1 1 8.8.8.8 1 host x",
            "1  1 1 8.8.8.8 1 host",
            "1 2 1 8.8.8.8 1 host",
            "1 1 0 8.8.8.8 1 host",
            "1 1 01 8.8.8.8 1 host",
            "1 1 4294967296 8.8.8.8 1 host",
            "1 1 +1 8.8.8.8 1 host",
            "1 1 1 8.8.8.8 0 host",
            "1 1 1 8.8.8.8 65536 host",
            "1 1 1 8.8.8.8 1 relay",
            "1 1 1 8.8.8.8 1 prflx",
            "1 1 1 example.com 1 host",
            "1 1 1 fe80::1%en0 1 host",
            "1 1 1 [2606:4700::1] 1 host",
            "1 1 1 010.0.0.1 1 host",
            "a-b 1 1 8.8.8.8 1 host",
            "1 1 1 8.8.8.8 1 HOST",
        ] {
            assert!(Candidate::parse(bad).is_err(), "{bad:?}");
        }
        let long = format!("{} 1 4294967295 8.8.8.8 65535 srflx", "f".repeat(32));
        assert!(Candidate::parse(&long).is_ok());
        assert!(Candidate::parse(&format!("{} 1 1 8.8.8.8 1 host", "f".repeat(33))).is_err());
    }

    #[test]
    fn classes() {
        for ip in [
            "8.8.8.8",
            "1.1.1.1",
            "100.63.255.255",
            "100.128.0.0",
            "172.32.0.1",
            "2606:4700:4700::1111",
            "2a00:1450::1",
            "2001:200::1",
            // Just outside special-purpose blocks.
            "192.0.1.255",
            "192.0.3.0",
            "192.31.195.255",
            "192.31.197.0",
            "192.52.192.255",
            "192.52.194.0",
            "192.175.47.255",
            "192.175.49.0",
            "198.20.0.0",
            "223.255.255.255",
            "2001:200::",
            "2620:4f:7fff:ffff::1",
            "2620:4f:8001::1",
            "3fff:1000::1",
            "3ffe::1",
        ] {
            assert!(is_signaled_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "100.64.0.1",
            "100.127.255.255",
            "127.0.0.1",
            "169.254.1.1",
            "0.0.0.0",
            "255.255.255.255",
            "224.0.0.1",
            "192.0.2.1",
            "198.18.0.1",
            "::",
            "::1",
            "::ffff:8.8.8.8",
            "64:ff9b::808:808",
            "fc00::1",
            "fd12::1",
            "fe80::1",
            "ff02::1",
            "2001:db8::1",
            "2001::1",
            "2002:808:808::1",
            "3fff::1",
            // The rest of both registries.
            "192.0.0.9",
            "192.0.0.10",
            "192.0.0.170",
            "192.31.196.1",
            "192.52.193.1",
            "192.88.99.2",
            "192.175.48.1",
            "198.19.255.255",
            "198.51.100.1",
            "203.0.113.1",
            "240.0.0.1",
            "64:ff9b:1::1",
            "100::1",
            "100:0:0:1::1",
            "2001:1::1",
            "2001:1::2",
            "2001:1::3",
            "2001:2::1",
            "2001:3::1",
            "2001:4:112::1",
            "2001:10::1",
            "2001:20::1",
            "2001:30::1",
            "2001:1ff:ffff::1",
            "2620:4f:8000::1",
            "3fff:fff::1",
            "5f00::1",
        ] {
            assert!(!is_signaled_ip(ip.parse().unwrap()), "{ip}");
        }
        let i = Ice {
            candidates: vec![
                "1 1 1 192.168.1.2 1 host".into(),
                "2 1 1 8.8.8.8 2 host".into(),
            ],
            ..ice()
        };
        assert!(i.validate().is_ok());
        assert_eq!(i.usable_candidates(false).len(), 1);
        assert_eq!(i.usable_candidates(true).len(), 2);
    }

    #[test]
    fn fragments() {
        let now = Instant::now();
        for len in [
            0,
            1,
            MAX_CHUNK - 1,
            MAX_CHUNK,
            MAX_CHUNK + 1,
            2 * MAX_CHUNK,
            MAX_FRAME,
        ] {
            let frame: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let msgs = split(&frame);
            assert_eq!(msgs.len(), len.div_ceil(MAX_CHUNK).max(1), "{len}");
            assert!(msgs.iter().all(|m| m.len() <= MAX_MESSAGE));
            assert_eq!(msgs[0][0] & FLAG_FIRST, FLAG_FIRST);
            assert_eq!(msgs.last().unwrap()[0] & FLAG_MORE, 0);
            let mut r = Reassembler::default();
            let mut out = None;
            for (i, m) in msgs.iter().enumerate() {
                let got = r.push(m, now).unwrap();
                assert_eq!(got.is_some(), i == msgs.len() - 1);
                out = got.or(out);
            }
            assert_eq!(out.unwrap(), frame);
            assert_eq!(r.pending(), 0);
        }
    }

    #[test]
    fn fragment_violations() {
        let now = Instant::now();
        let mut r = Reassembler::default();
        assert!(r.push(&[], now).is_err());
        assert!(Reassembler::default().push(&[0x00, 1], now).is_err());
        assert!(Reassembler::default().push(&[FLAG_MORE, 1], now).is_err());
        assert!(
            Reassembler::default()
                .push(&[0x04 | FLAG_FIRST], now)
                .is_err()
        );
        assert!(
            Reassembler::default()
                .push(&[0x80 | FLAG_FIRST], now)
                .is_err()
        );
        // Another frame interleaved into one under way.
        let mut r = Reassembler::default();
        assert!(r.push(&[FLAG_FIRST | FLAG_MORE, 1], now).unwrap().is_none());
        assert!(r.push(&[FLAG_FIRST, 2], now).is_err());
        // Too large.
        let mut r = Reassembler::default();
        let chunk = vec![0u8; MAX_MESSAGE];
        let mut m = chunk.clone();
        m[0] = FLAG_FIRST | FLAG_MORE;
        let mut res = r.push(&m, now);
        m[0] = FLAG_MORE;
        for _ in 0..8 {
            res = res.and_then(|_| r.push(&m, now));
        }
        assert!(res.is_err());
        // A message above 65536 bytes.
        let mut big = vec![0u8; MAX_MESSAGE + 1];
        big[0] = FLAG_FIRST;
        assert!(Reassembler::default().push(&big, now).is_err());
        // An unfinished frame.
        let mut r = Reassembler::default();
        assert!(r.push(&[FLAG_FIRST | FLAG_MORE, 1], now).is_ok());
        assert_eq!(r.deadline(), Some(now + PARTIAL_FRAME_LIMIT));
        assert!(
            r.check(now + PARTIAL_FRAME_LIMIT - Duration::from_millis(1))
                .is_ok()
        );
        assert!(r.check(now + PARTIAL_FRAME_LIMIT).is_err());
        assert!(r.push(&[0, 2], now + PARTIAL_FRAME_LIMIT).is_err());
    }
}
