//! Kani proofs of the STUN parsing (docs/model/kani.md). The HMAC and the CRC are stubbed:
//! arbitrary values of their sizes.

use super::*;

/// `N` arbitrary bytes, of which the datagram is a prefix of any length.
fn any_input<const N: usize>(bytes: &[u8; N]) -> &[u8] {
    let len: usize = kani::any();
    kani::assume(len <= N);
    &bytes[..len]
}

/// What `header` reads is in its place, and no datagram is both STUN and DTLS.
#[kani::proof]
#[kani::unwind(13)]
fn header_of_any_datagram() {
    let bytes: [u8; 24] = kani::any();
    let b = any_input(&bytes);
    match header(b) {
        Some((t, id)) => {
            assert!(
                b.len() >= 20 && b[0] < 4 && !is_dtls(b) && b[4..8] == [0x21, 0x12, 0xa4, 0x42]
            );
            assert!(t < 0x0400 && t.to_be_bytes() == b[..2] && id == b[8..20]);
            kani::cover!(t == BINDING_SUCCESS && b.len() == 20);
        }
        None => {
            assert!(b.len() < 20 || b[0] >= 4 || b[4..8] != [0x21, 0x12, 0xa4, 0x42]);
            kani::cover!(b.is_empty());
            kani::cover!(is_dtls(b) && b.len() == 24 && b[4..8] == [0x21, 0x12, 0xa4, 0x42]);
        }
    }
}

/// An answer of any content up to 52 bytes (room for an IPv6 address after two empty
/// attributes): an address is read only from a success response to `txid`, and is that of
/// its first `XOR-MAPPED-ADDRESS`, found by a walk written out here.
#[kani::proof]
#[kani::unwind(17)]
fn mapped_address_of_any_answer() {
    let bytes: [u8; 52] = kani::any();
    let b = any_input(&bytes);
    let txid: TxId = kani::any();
    let r = mapped_address(b, &txid);
    let word = |i: usize| usize::from(b[i]) * 256 + usize::from(b[i + 1]);
    let mut expected = None;
    let ours = b.len() >= 20
        && b[..2] == [1, 1]
        && b[4..8] == [0x21, 0x12, 0xa4, 0x42]
        && b[8..20] == txid;
    if ours && 20 + word(2) <= b.len() {
        let end = 20 + word(2);
        let mut at = 20;
        // An attribute has 4 bytes at least, so 8 fit.
        for _ in 0..8 {
            if at + 4 > end || at + 4 + word(at + 2) > end {
                break;
            }
            let next = at + 4 + word(at + 2);
            if word(at) == 0x20 {
                expected = xor_address(&b[at + 4..next], &txid);
                break;
            }
            at = (next + 3) & !3;
        }
    }
    assert!(r == expected);
    kani::cover!(r.is_some_and(|a| a.is_ipv4()) && b.len() == 32);
    kani::cover!(r.is_some_and(|a| a.is_ipv6()) && b.len() == 52);
    kani::cover!(r.is_none() && ours);
}

/// Any value of an address attribute up to 29 bytes (a datagram of 52 has room for 28): only those of the two families, at their
/// lengths, are addresses, and each of its own family.
#[kani::proof]
#[kani::unwind(17)]
fn xor_address_of_any_value() {
    let bytes: [u8; 29] = kani::any();
    let v = any_input(&bytes);
    let r = xor_address(v, &kani::any());
    let v4 = v.len() == 8 && v[1] == 1;
    let v6 = v.len() == 20 && v[1] == 2;
    assert!(r.map(|a| a.is_ipv4()) == (v4 || v6).then_some(v4));
    kani::cover!(v4);
    kani::cover!(v6);
    kani::cover!(v.len() == 8 && v[1] == 3);
}

/// Every address and port come back from the attribute that RFC 8489 (14.2) makes of them,
/// whatever its reserved byte.
#[kani::proof]
#[kani::unwind(17)]
fn xor_address_gives_every_address_back() {
    let (port, txid): (u16, TxId) = (kani::any(), kani::any());
    let cookie = [0x21, 0x12, 0xa4, 0x42];
    let x = port ^ 0x2112;
    let reserved: u8 = kani::any();
    let mut v4 = [reserved, 1, (x >> 8) as u8, x as u8, 0, 0, 0, 0];
    let ip: [u8; 4] = kani::any();
    for i in 0..4 {
        v4[4 + i] = ip[i] ^ cookie[i];
    }
    assert!(xor_address(&v4, &txid) == Some(SocketAddr::new(IpAddr::from(ip), port)));
    let mut v6 = [0u8; 20];
    v6[..4].copy_from_slice(&[reserved, 2, (x >> 8) as u8, x as u8]);
    let ip: [u8; 16] = kani::any();
    for i in 0..16 {
        v6[4 + i] = ip[i] ^ if i < 4 { cookie[i] } else { txid[i - 4] };
    }
    assert!(xor_address(&v6, &txid) == Some(SocketAddr::new(IpAddr::from(ip), port)));
    kani::cover!(port == 0xffff);
}

/// What the stubs give for the CRC and the HMAC, and where the key is, set by the proof
/// beforehand.
static mut MADE: (u32, [u8; 20], (*const u8, usize)) = (0, [0; 20], (std::ptr::null(), 0));
fn stub_crc32(_: &[u8]) -> u32 {
    unsafe { MADE.0 }
}
fn stub_hmac_sha1(key: &[u8], _: &[&[u8]]) -> [u8; 20] {
    assert!((key.as_ptr(), key.len()) == unsafe { MADE.2 });
    unsafe { MADE.1 }
}

/// A check of any content up to 60 bytes (two empty attributes before the integrity and the
/// fingerprint): accepted only if it is as long as it says, and its last 32 bytes are these
/// two, as attributes of their own, with the right values. One with nothing else is accepted.
/// The key is any of up to 256 bytes (the longest an ICE password can be), and goes to the HMAC
/// whole.
#[kani::proof]
#[kani::unwind(21)]
#[kani::stub(crc32, stub_crc32)]
#[kani::stub(hmac_sha1, stub_hmac_sha1)]
fn verify_of_any_check() {
    let bytes: [u8; 60] = kani::any();
    let b = any_input(&bytes);
    let (crc, mac): (u32, [u8; 20]) = (kani::any(), kani::any());
    let secret: [u8; 256] = kani::any();
    let key = any_input(&secret);
    unsafe { MADE = (crc, mac, (key.as_ptr(), key.len())) };
    let n = b.len();
    let ends = n >= 52
        && b[0] < 4
        && b[4..8] == [0x21, 0x12, 0xa4, 0x42]
        && n % 4 == 0
        && usize::from(b[2]) * 256 + usize::from(b[3]) == n - 20
        && b[n - 32..n - 28] == [0, 8, 0, 20]
        && b[n - 28..n - 8] == mac
        && b[n - 8..n - 4] == [0x80, 0x28, 0, 4]
        && b[n - 4..] == (crc ^ 0x5354_554e).to_be_bytes();
    if verify(b, key) {
        assert!(ends);
        // Walking the attributes, of which at most 2 come before, leads to the integrity.
        let mut at = 20;
        for _ in 0..2 {
            if at < n - 32 {
                at += 4 + (usize::from(b[at + 2]) * 256 + usize::from(b[at + 3])).div_ceil(4) * 4;
            }
        }
        assert!(at == n - 32);
        kani::cover!(n == 52);
        kani::cover!(n == 60);
    } else {
        assert!(!(ends && n == 52));
        kani::cover!(is_stun(b) && n == 60);
        // In an attribute that goes on over them, or after an earlier integrity.
        kani::cover!(ends);
    }
}
