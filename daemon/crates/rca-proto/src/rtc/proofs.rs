//! Kani proofs of the address classes and of the reassembly of frames (docs/model/kani.md).

use super::*;

// ---------------------------------------------------------------- address classes

/// Every IPv4 address: the ranges refused, written out by hand.
#[kani::proof]
#[kani::unwind(20)]
fn every_ipv4_address() {
    let ip = Ipv4Addr::from(kani::any::<[u8; 4]>());
    let refused = match ip.octets() {
        [0 | 10 | 127, ..] | [224..=255, ..] => true,
        [100, b, ..] => (64..128).contains(&b),
        [169, 254, ..] => true,
        [172, b, ..] => (16..32).contains(&b),
        [192, 0, 0 | 2, _] | [192, 31, 196, _] | [192, 52, 193, _] => true,
        [192, 88, 99, _] | [192, 168, ..] | [192, 175, 48, _] => true,
        [198, 18 | 19, ..] | [198, 51, 100, _] | [203, 0, 113, _] => true,
        _ => false,
    };
    assert!(is_signaled_ip(IpAddr::V4(ip)) == !refused);
    if ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || ip.is_documentation()
    {
        assert!(refused);
    }
    kani::cover!(!refused);
    kani::cover!(refused);
}

/// Every IPv6 address, likewise.
#[kani::proof]
#[kani::unwind(6)]
fn every_ipv6_address() {
    let ip = Ipv6Addr::from(kani::any::<[u8; 16]>());
    let refused = match ip.segments() {
        [0x2001, 0..=0x01ff | 0x0db8, ..] | [0x2002, ..] => true,
        [0x2620, 0x004f, 0x8000, ..] => true,
        [0x3fff, 0..=0x0fff, ..] => true,
        [a, ..] => !(0x2000..=0x3fff).contains(&a),
    };
    assert!(is_signaled_ip(IpAddr::V6(ip)) == !refused);
    if ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip.is_unicast_link_local()
        || ip.is_unique_local()
        || ip.to_ipv4().is_some()
    {
        assert!(refused);
    }
    kani::cover!(!refused);
    kani::cover!(refused);
}

// ---------------------------------------------------------------- candidates

/// A port: taken exactly when it is the one decimal text of a number from 1 to 65535. For
/// ASCII texts up to 6 characters; a longer one has a leading zero or is above.
#[kani::proof]
#[kani::unwind(7)]
fn ports_are_canonical_decimals() {
    let bytes: [u8; 6] = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= 6 && bytes.is_ascii());
    // SAFETY: ASCII is UTF-8.
    let s = unsafe { std::str::from_utf8_unchecked(&bytes[..len]) };
    let mut value = 0u32;
    let mut digits = len > 0;
    for &b in &bytes[..len] {
        digits &= b.is_ascii_digit();
        value = value * 10 + u32::from(b & 0x0f);
    }
    let port = digits && bytes[0] != b'0' && value <= 65535;
    match decimal(s, 1..=65535) {
        Some(n) => {
            assert!(port && n == u64::from(value));
            kani::cover!(n == 65535);
            kani::cover!(n == 1);
        }
        None => {
            assert!(!port);
            kani::cover!(digits && value == 65536);
            kani::cover!(bytes[0] == b'+' && len == 2);
        }
    }
}

// ---------------------------------------------------------------- reassembly

/// Any time within 136 years of one origin, to the nanosecond.
///
/// SAFETY: an `Instant` is whole numbers within their ranges, and zero is in them.
fn any_instant() -> Instant {
    let zero: Instant = unsafe { std::mem::zeroed() };
    let nanos: u32 = kani::any();
    kani::assume(nanos < 1_000_000_000);
    zero + Duration::new(kani::any::<u32>().into(), nanos)
}

/// What holds between messages: no more than a frame is held, and nothing when none is
/// under way.
fn holds(r: &Reassembler) -> bool {
    r.buf.len() <= MAX_FRAME && (r.started.is_some() || r.buf.is_empty())
}

/// Any message up to a byte over the limit, at any time, whatever is held of the frame under
/// way: taken exactly if its flags fit, it is in time, and the frame stays within its limit.
/// Its payload, which isn't looked at, is zeros.
#[kani::proof]
fn admit_keeps_the_limits() {
    let mut held = vec![0u8; MAX_FRAME];
    let pending: usize = kani::any();
    kani::assume(pending <= MAX_FRAME);
    held.truncate(pending);
    let mut r = Reassembler {
        buf: held,
        started: kani::any::<bool>().then(any_instant),
    };
    kani::assume(holds(&r));
    let before = r.started;
    let mut bytes = vec![0u8; MAX_MESSAGE + 1];
    bytes[0] = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= MAX_MESSAGE + 1);
    let msg = &bytes[..len];
    let now = any_instant();
    let fits = (1..=65536).contains(&len)
        && msg[0] <= 3
        && (msg[0] & 2 == 2) == before.is_none()
        && before.is_none_or(|t| now < t + Duration::from_secs(10))
        && pending + len - 1 <= 512 * 1024;
    let admitted = r.admit(msg, now);
    assert!(admitted.is_ok() == fits);
    match admitted {
        Ok((more, payload)) => {
            assert!((1..=65536).contains(&len) && msg[0] <= 3);
            assert!(more == (msg[0] & 1 == 1) && (msg[0] & 2 == 2) == before.is_none());
            assert!(payload.len() == len - 1 && payload.as_ptr() == msg[1..].as_ptr());
            // What `push` then holds is within the limit.
            assert!(pending + payload.len() <= 512 * 1024);
            assert!(r.started == before.or(Some(now)));
            assert!(before.is_none_or(|t| now < t + Duration::from_secs(10)));
            kani::cover!(pending + payload.len() == MAX_FRAME);
            kani::cover!(len == 65536 && before.is_none());
            kani::cover!(payload.is_empty() && !more);
        }
        Err(ProtoError::TooLarge) => {
            assert!(pending + len - 1 > MAX_FRAME);
            kani::cover!();
        }
        Err(_) => {
            kani::cover!(len == 0);
            kani::cover!(len == MAX_MESSAGE + 1);
            kani::cover!(len > 0 && msg[0] == 4);
            kani::cover!(before.is_some() && len == 1 && msg[0] == 0);
        }
    }
    assert!(holds(&r) && r.buf.len() == pending);
    std::mem::forget((r, bytes));
}

/// A frame cut anywhere in two comes back whole, and leaves nothing behind, if its second
/// message comes less than 10 s after the first. For frames up to
/// 4 bytes.
#[kani::proof]
fn two_messages_give_the_frame() {
    let frame: [u8; 4] = kani::any();
    let (len, cut): (usize, usize) = (kani::any(), kani::any());
    kani::assume(cut <= len && len <= 4);
    let mut r = Reassembler {
        buf: Vec::with_capacity(8),
        started: None,
    };
    let now = any_instant();
    let (mut a, mut b) = ([0u8; 5], [0u8; 5]);
    a[0] = FLAG_FIRST | FLAG_MORE;
    a[1..].copy_from_slice(&frame);
    b[1..].copy_from_slice(&frame);
    b[cut] = 0;
    assert!(matches!(r.push(&a[..1 + cut], now), Ok(None)));
    assert!(r.pending() == cut);
    let later = any_instant();
    kani::assume(now <= later && later < now + PARTIAL_FRAME_LIMIT);
    let out = r.push(&b[cut..1 + len], later).unwrap().unwrap();
    assert!(out.len() == len);
    let i: usize = kani::any();
    assert!(i >= len || out[i] == frame[i]);
    assert!(r.started.is_none() && r.buf.is_empty());
    kani::cover!(cut == 2 && len == 4);
    kani::cover!(len == 0);
    std::mem::forget((r, out));
}
