//! The little of STUN (RFC 8489) that `rca-rtc` reads itself: the gatherer's Binding requests
//! and their answers, and the message type and transaction id of str0m's ICE traffic for the
//! datagram-layer checks.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

const MAGIC: u32 = 0x2112_A442;

pub const BINDING_REQUEST: u16 = 0x0001;
pub const BINDING_SUCCESS: u16 = 0x0101;
pub const BINDING_ERROR: u16 = 0x0111;

const XOR_MAPPED_ADDRESS: u16 = 0x0020;

pub type TxId = [u8; 12];

/// A fresh transaction id from the OS random source.
pub fn random_txid() -> TxId {
    let mut t = [0u8; 12];
    getrandom::fill(&mut t).expect("the OS random source is available");
    t
}

/// A STUN message: the two top bits clear and the magic cookie in place.
pub fn is_stun(b: &[u8]) -> bool {
    b.len() >= 20 && b[0] & 0xC0 == 0 && b[4..8] == MAGIC.to_be_bytes()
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

/// A Binding request with no attributes, as the gatherer sends it.
pub fn binding_request(txid: TxId) -> [u8; 20] {
    let mut b = [0u8; 20];
    b[0..2].copy_from_slice(&BINDING_REQUEST.to_be_bytes());
    b[4..8].copy_from_slice(&MAGIC.to_be_bytes());
    b[8..20].copy_from_slice(&txid);
    b
}

/// The `XOR-MAPPED-ADDRESS` of a Binding success response for `txid`.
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
