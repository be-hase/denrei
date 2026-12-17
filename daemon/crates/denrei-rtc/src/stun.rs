//! The little of STUN (RFC 8489) that `denrei-rtc` reads itself: the gatherer's Binding requests
//! and their answers, the message type and transaction id of str0m's ICE traffic for the
//! datagram-layer checks, and the `MESSAGE-INTEGRITY` and `FINGERPRINT` of ICE checks.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

const MAGIC: u32 = 0x2112_A442;

pub const BINDING_REQUEST: u16 = 0x0001;
pub const BINDING_SUCCESS: u16 = 0x0101;
pub const BINDING_ERROR: u16 = 0x0111;

const XOR_MAPPED_ADDRESS: u16 = 0x0020;
const MESSAGE_INTEGRITY: u16 = 0x0008;
const FINGERPRINT: u16 = 0x8028;
const FINGERPRINT_XOR: u32 = 0x5354_554e;

pub type TxId = [u8; 12];

/// A fresh transaction id from the OS random source.
pub fn random_txid() -> TxId {
    let mut t = [0u8; 12];
    getrandom::fill(&mut t).expect("the OS random source is available");
    t
}

/// A STUN message (RFC 7983: the first byte is 0 to 3), with the magic cookie in place. One
/// that starts like a DTLS record is DTLS to str0m, whatever follows.
pub fn is_stun(b: &[u8]) -> bool {
    b.len() >= 20 && b[0] < 4 && b[4..8] == MAGIC.to_be_bytes()
}

/// A DTLS record (RFC 7983: the first byte is 20 to 63).
pub fn is_dtls(b: &[u8]) -> bool {
    matches!(b.first(), Some(20..=63))
}

/// The message type and transaction id of a STUN message.
pub fn header(b: &[u8]) -> Option<(u16, TxId)> {
    if !is_stun(b) {
        return None;
    }
    let t = u16::from_be_bytes([b[0], b[1]]);
    Some((t, b[8..20].try_into().ok()?))
}

/// CRC-32 (ISO 3309, as `FINGERPRINT` uses it).
fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg());
        }
    }
    !c
}

fn hmac_sha1(key: &[u8], parts: &[&[u8]]) -> [u8; 20] {
    str0m::crypto::from_feature_flags()
        .sha1_hmac_provider
        .sha1_hmac(key, parts)
}

/// Whether a STUN message ends with a `MESSAGE-INTEGRITY` keyed by `key` (short-term
/// credentials: the password itself) and then a `FINGERPRINT`, as every ICE check and response
/// does (RFC 8445, 7.1 and 7.3), and both are valid.
pub fn verify(b: &[u8], key: &[u8]) -> bool {
    if !is_stun(b) || 20 + u16::from_be_bytes([b[2], b[3]]) as usize != b.len() {
        return false;
    }
    let (mut i, mut integrity, mut fingerprint) = (20, None, None);
    while i + 4 <= b.len() {
        let at = u16::from_be_bytes([b[i], b[i + 1]]);
        let l = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        match at {
            MESSAGE_INTEGRITY if integrity.is_none() && l == 20 => integrity = Some(i),
            FINGERPRINT if l == 4 => fingerprint = Some(i),
            _ => {}
        }
        i += 4 + l.div_ceil(4) * 4;
    }
    let (Some(mi), Some(fp)) = (integrity, fingerprint) else {
        return false;
    };
    if i != b.len() || fp != mi + 24 || fp + 8 != b.len() {
        return false;
    }
    let crc = u32::from_be_bytes([b[fp + 4], b[fp + 5], b[fp + 6], b[fp + 7]]);
    if crc32(&b[..fp]) ^ FINGERPRINT_XOR != crc {
        return false;
    }
    // The integrity covers the message up to its own attribute, with the length field as if
    // the message ended right after it.
    let mut head = [0u8; 20];
    head.copy_from_slice(&b[..20]);
    head[2..4].copy_from_slice(&((mi + 24 - 20) as u16).to_be_bytes());
    let mac = hmac_sha1(key, &[&head, &b[20..mi]]);
    mac.iter()
        .zip(&b[mi + 4..mi + 24])
        .fold(0u8, |d, (x, y)| d | (x ^ y))
        == 0
}

/// A message of `kind` with `attrs`, then `MESSAGE-INTEGRITY` keyed by `key` and
/// `FINGERPRINT`, as an ICE agent sends checks. Tests only.
#[cfg(test)]
pub fn signed(kind: u16, txid: TxId, attrs: &[(u16, &[u8])], key: &[u8]) -> Vec<u8> {
    let mut m = Vec::new();
    m.extend_from_slice(&kind.to_be_bytes());
    m.extend_from_slice(&[0, 0]);
    m.extend_from_slice(&MAGIC.to_be_bytes());
    m.extend_from_slice(&txid);
    for (t, v) in attrs {
        m.extend_from_slice(&t.to_be_bytes());
        m.extend_from_slice(&(v.len() as u16).to_be_bytes());
        m.extend_from_slice(v);
        m.resize(m.len().div_ceil(4) * 4, 0);
    }
    let set_len = |m: &mut Vec<u8>, extra: usize| {
        let l = (m.len() + extra - 20) as u16;
        m[2..4].copy_from_slice(&l.to_be_bytes());
    };
    set_len(&mut m, 24);
    let mac = hmac_sha1(key, &[&m]);
    m.extend_from_slice(&MESSAGE_INTEGRITY.to_be_bytes());
    m.extend_from_slice(&20u16.to_be_bytes());
    m.extend_from_slice(&mac);
    set_len(&mut m, 8);
    let crc = crc32(&m) ^ FINGERPRINT_XOR;
    m.extend_from_slice(&FINGERPRINT.to_be_bytes());
    m.extend_from_slice(&4u16.to_be_bytes());
    m.extend_from_slice(&crc.to_be_bytes());
    m
}

/// A Binding request with no attributes, as the gatherer sends it.
pub fn binding_request(txid: TxId) -> [u8; 20] {
    let mut b = [0u8; 20];
    b[0..2].copy_from_slice(&BINDING_REQUEST.to_be_bytes());
    b[4..8].copy_from_slice(&MAGIC.to_be_bytes());
    b[8..20].copy_from_slice(&txid);
    b
}

/// The `XOR-MAPPED-ADDRESS` of a Binding success response for `txid`. Other attributes are
/// skipped, known or not: old servers send some of their own, and the address is as good.
pub fn mapped_address(b: &[u8], txid: &TxId) -> Option<SocketAddr> {
    let (t, id) = header(b)?;
    if t != BINDING_SUCCESS || &id != txid {
        return None;
    }
    let len = u16::from_be_bytes([b[2], b[3]]) as usize;
    let body = b.get(20..20 + len)?;
    let mut i = 0;
    while i + 4 <= body.len() {
        let at = u16::from_be_bytes([body[i], body[i + 1]]);
        let l = u16::from_be_bytes([body[i + 2], body[i + 3]]) as usize;
        let v = body.get(i + 4..i + 4 + l)?;
        if at == XOR_MAPPED_ADDRESS {
            return xor_address(v, txid);
        }
        i += 4 + l.div_ceil(4) * 4;
    }
    None
}

fn xor_address(v: &[u8], txid: &TxId) -> Option<SocketAddr> {
    if v.len() < 4 {
        return None;
    }
    let port = u16::from_be_bytes([v[2], v[3]]) ^ (MAGIC >> 16) as u16;
    let ip = match v[1] {
        1 if v.len() == 8 => {
            let mut o = [v[4], v[5], v[6], v[7]];
            for (k, x) in MAGIC.to_be_bytes().iter().enumerate() {
                o[k] ^= x;
            }
            IpAddr::V4(Ipv4Addr::from(o))
        }
        2 if v.len() == 20 => {
            let mut o: [u8; 16] = v[4..20].try_into().ok()?;
            let mut key = [0u8; 16];
            key[..4].copy_from_slice(&MAGIC.to_be_bytes());
            key[4..].copy_from_slice(txid);
            for (b, k) in o.iter_mut().zip(key) {
                *b ^= k;
            }
            IpAddr::V6(Ipv6Addr::from(o))
        }
        _ => return None,
    };
    Some(SocketAddr::new(ip, port))
}

/// A Binding success response carrying `mapped`, as a STUN server sends it. Tests only.
#[cfg(test)]
pub fn binding_success(txid: TxId, mapped: SocketAddr) -> Vec<u8> {
    let mut attr = vec![0u8, 0];
    attr[1] = if mapped.is_ipv4() { 1 } else { 2 };
    attr.extend_from_slice(&(mapped.port() ^ (MAGIC >> 16) as u16).to_be_bytes());
    match mapped.ip() {
        IpAddr::V4(v4) => {
            let mut o = v4.octets();
            for (k, x) in MAGIC.to_be_bytes().iter().enumerate() {
                o[k] ^= x;
            }
            attr.extend_from_slice(&o);
        }
        IpAddr::V6(v6) => {
            let mut o = v6.octets();
            let mut key = [0u8; 16];
            key[..4].copy_from_slice(&MAGIC.to_be_bytes());
            key[4..].copy_from_slice(&txid);
            for (b, k) in o.iter_mut().zip(key) {
                *b ^= k;
            }
            attr.extend_from_slice(&o);
        }
    }
    let mut m = Vec::new();
    m.extend_from_slice(&BINDING_SUCCESS.to_be_bytes());
    m.extend_from_slice(&((4 + attr.len()) as u16).to_be_bytes());
    m.extend_from_slice(&MAGIC.to_be_bytes());
    m.extend_from_slice(&txid);
    m.extend_from_slice(&XOR_MAPPED_ADDRESS.to_be_bytes());
    m.extend_from_slice(&(attr.len() as u16).to_be_bytes());
    m.extend_from_slice(&attr);
    m
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc5769_ipv4_response() {
        // RFC 5769, 2.2: XOR-MAPPED-ADDRESS 192.0.2.1:32853.
        let txid: TxId = [
            0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34, 0xd6, 0x86, 0xfa, 0x87, 0xdf, 0xae,
        ];
        let mut m = vec![0x01, 0x01, 0x00, 0x0c, 0x21, 0x12, 0xa4, 0x42];
        m.extend_from_slice(&txid);
        m.extend_from_slice(&[
            0x00, 0x20, 0x00, 0x08, 0x00, 0x01, 0xa1, 0x47, 0xe1, 0x12, 0xa6, 0x43,
        ]);
        assert_eq!(
            mapped_address(&m, &txid),
            Some("192.0.2.1:32853".parse().unwrap())
        );
        assert_eq!(mapped_address(&m, &[0; 12]), None);
        assert_eq!(header(&m), Some((BINDING_SUCCESS, txid)));
    }

    /// RFC 5769, 2.1: a sample request with `MESSAGE-INTEGRITY` and `FINGERPRINT`.
    fn rfc5769_request() -> Vec<u8> {
        let mut m = vec![
            0x00, 0x01, 0x00, 0x58, 0x21, 0x12, 0xa4, 0x42, 0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34,
            0xd6, 0x86, 0xfa, 0x87, 0xdf, 0xae,
        ];
        m.extend_from_slice(&[0x80, 0x22, 0x00, 0x10]);
        m.extend_from_slice(b"STUN test client");
        m.extend_from_slice(&[0x00, 0x24, 0x00, 0x04, 0x6e, 0x00, 0x01, 0xff]);
        m.extend_from_slice(&[
            0x80, 0x29, 0x00, 0x08, 0x93, 0x2f, 0xf9, 0xb1, 0x51, 0x26, 0x3b, 0x36,
        ]);
        m.extend_from_slice(&[0x00, 0x06, 0x00, 0x09]);
        m.extend_from_slice(b"evtj:h6vY   ");
        m.extend_from_slice(&[
            0x00, 0x08, 0x00, 0x14, 0x9a, 0xea, 0xa7, 0x0c, 0xbf, 0xd8, 0xcb, 0x56, 0x78, 0x1e,
            0xf2, 0xb5, 0xb2, 0xd3, 0xf2, 0x49, 0xc1, 0xb5, 0x71, 0xa2,
        ]);
        m.extend_from_slice(&[0x80, 0x28, 0x00, 0x04, 0xe5, 0x7a, 0x3b, 0xcf]);
        m
    }

    #[test]
    fn integrity_and_fingerprint() {
        let key = b"VOkJxbRl1RmTxUk/WvJxBt";
        let m = rfc5769_request();
        assert!(verify(&m, key));
        assert!(!verify(&m, b"VOkJxbRl1RmTxUk/WvJxBT"), "another password");
        for i in [3, 9, 30, m.len() - 30, m.len() - 1] {
            let mut bad = m.clone();
            bad[i] ^= 1;
            assert!(!verify(&bad, key), "byte {i} changed");
        }
        assert!(!verify(&m[..m.len() - 8], key), "no FINGERPRINT");
        assert!(!verify(&binding_request([1; 12]), key), "no attributes");
        // The builder makes what the verifier takes.
        let s = signed(BINDING_REQUEST, [7; 12], &[(0x0006, b"a:b")], b"pw");
        assert!(verify(&s, b"pw"));
        assert!(!verify(&s, b"pv"));
    }

    #[test]
    fn round_trip_both_families() {
        for a in ["8.8.8.8:3478", "[2606:4700::1]:61000"] {
            let t = random_txid();
            let m = binding_success(t, a.parse().unwrap());
            assert_eq!(mapped_address(&m, &t), Some(a.parse().unwrap()));
        }
        let r = binding_request([9; 12]);
        assert_eq!(header(&r), Some((BINDING_REQUEST, [9; 12])));
        assert!(!is_dtls(&r));
        assert!(is_dtls(&[22, 0xfe, 0xfd]));
        assert!(!is_stun(&[22; 30]));
    }
}
