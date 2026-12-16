//! Kani proofs of the STUN parsing (docs/model/kani.md). The HMAC and the CRC are stubbed:
//! arbitrary values of their sizes.

use super::*;

/// `N` arbitrary bytes, of which the datagram is a prefix of any length.
fn any_input<const N: usize>(bytes: &[u8; N]) -> &[u8] {
    let len: usize = kani::any();
    kani::assume(len <= N);
    &bytes[..len]
}

/// What `header` reads is in its place. (A datagram can look like DTLS as well, by its first
/// byte: whoever asks both takes it as STUN.)
#[kani::proof]
#[kani::unwind(13)]
fn header_of_any_datagram() {
    let bytes: [u8; 24] = kani::any();
    let b = any_input(&bytes);
    match header(b) {
        Some((t, id)) => {
            assert!(b.len() >= 20 && b[0] < 64 && b[4..8] == [0x21, 0x12, 0xa4, 0x42]);
            assert!(t < 0x4000 && t.to_be_bytes() == b[..2] && id == b[8..20]);
            kani::cover!(t == BINDING_SUCCESS && b.len() == 20);
            kani::cover!(is_dtls(b));
        }
        None => {
            kani::cover!(b.is_empty());
            kani::cover!(is_dtls(b));
        }
    }
}

/// An answer of any content up to 64 bytes (room for an IPv6 address after five empty
/// attributes): an address is read only from a success response to `txid`.
#[kani::proof]
#[kani::unwind(17)]
fn mapped_address_of_any_answer() {
    let bytes: [u8; 64] = kani::any();
    let b = any_input(&bytes);
    let txid: TxId = kani::any();
    if let Some(a) = mapped_address(b, &txid) {
        assert!(header(b) == Some((0x0101, txid)));
        assert!(b.len() >= 20 + 4 + if a.is_ipv4() { 8 } else { 20 });
        kani::cover!(a.is_ipv4() && b.len() == 32);
        kani::cover!(a.is_ipv6() && b.len() == 64);
    } else {
        kani::cover!(header(b) == Some((0x0101, txid)));
    }
}

/// Every address and port come back from the attribute that RFC 8489 (14.2) makes of them.
#[kani::proof]
#[kani::unwind(17)]
fn xor_address_gives_every_address_back() {
    let (port, txid): (u16, TxId) = (kani::any(), kani::any());
    let cookie = [0x21, 0x12, 0xa4, 0x42];
    let x = port ^ 0x2112;
    let mut v4 = [0, 1, (x >> 8) as u8, x as u8, 0, 0, 0, 0];
    let ip: [u8; 4] = kani::any();
    for i in 0..4 {
        v4[4 + i] = ip[i] ^ cookie[i];
    }
    assert!(xor_address(&v4, &txid) == Some(SocketAddr::new(IpAddr::from(ip), port)));
    let mut v6 = [0u8; 20];
    v6[1..4].copy_from_slice(&[2, (x >> 8) as u8, x as u8]);
    let ip: [u8; 16] = kani::any();
    for i in 0..16 {
        v6[4 + i] = ip[i] ^ if i < 4 { cookie[i] } else { txid[i - 4] };
    }
    assert!(xor_address(&v6, &txid) == Some(SocketAddr::new(IpAddr::from(ip), port)));
    kani::cover!(port == 0xffff);
}

fn stub_crc32(_: &[u8]) -> u32 {
    kani::any()
}
fn stub_hmac_sha1(_: &[u8], _: &[&[u8]]) -> [u8; 20] {
    kani::any()
}

/// A check of any content up to 72 bytes (five empty attributes before the integrity and the
/// fingerprint): accepted only if it is as long as it says and its last 32 bytes are these
/// two.
#[kani::proof]
#[kani::unwind(21)]
#[kani::stub(crc32, stub_crc32)]
#[kani::stub(hmac_sha1, stub_hmac_sha1)]
fn verify_of_any_check() {
    let bytes: [u8; 72] = kani::any();
    let b = any_input(&bytes);
    if verify(b, &[]) {
        let n = b.len();
        assert!(is_stun(b) && n >= 52 && n % 4 == 0);
        assert!(usize::from(b[2]) * 256 + usize::from(b[3]) == n - 20);
        assert!(b[n - 32..n - 28] == [0, 8, 0, 20]);
        assert!(b[n - 8..n - 4] == [0x80, 0x28, 0, 4]);
        kani::cover!(n == 52);
        kani::cover!(n == 72);
    } else {
        kani::cover!(is_stun(b) && b.len() == 72);
    }
}
