//! Kani proofs of the TCP framing (docs/model/kani.md).

use super::*;

/// Every header: taken up to the limit, as the length it encodes.
#[kani::proof]
fn frame_len_checks_every_header() {
    let header: [u8; 4] = kani::any();
    let n = u32::from_be_bytes(header);
    match frame_len(header) {
        Ok(len) => {
            assert!(len == n as usize && len <= 512 * 1024);
            kani::cover!(len == 512 * 1024);
        }
        Err(e) => {
            assert!(matches!(e, ProtoError::TooLarge) && n > 512 * 1024);
            kani::cover!(n == u32::MAX);
            kani::cover!(n == 512 * 1024 + 1);
        }
    }
}

/// The bytes received in the proofs below: room for a frame of 3 bytes and the start of
/// another.
const N: usize = 9;

/// Any bytes received so far: a header over the limit is refused at once, a frame that
/// isn't whole is waited for, and neither touches the buffer; a whole frame is taken, and
/// what follows it stays.
#[kani::proof]
fn take_frame_takes_one_whole_frame() {
    let bytes: [u8; N] = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= N);
    let mut buf = bytes.to_vec();
    buf.truncate(len);
    let r = take_frame(&mut buf);
    let i: usize = kani::any();
    let announced = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    match &r {
        Ok(Some(frame)) => {
            assert!(len >= 4 && frame.len() == announced && 4 + announced <= len);
            assert!(i >= frame.len() || frame[i] == bytes[4 + i]);
            assert!(buf.len() == len - 4 - announced);
            assert!(i >= buf.len() || buf[i] == bytes[4 + announced + i]);
            kani::cover!(frame.is_empty() && buf.is_empty());
            kani::cover!(frame.len() == 3 && buf.len() == 2);
        }
        Ok(None) => {
            assert!(len < 4 || (announced <= MAX_FRAME && 4 + announced > len));
            assert!(buf.len() == len && (i >= len || buf[i] == bytes[i]));
            kani::cover!(len == 0);
            kani::cover!(len == N && announced == MAX_FRAME);
        }
        Err(e) => {
            assert!(len >= 4 && announced > MAX_FRAME && matches!(e, ProtoError::TooLarge));
            assert!(buf.len() == len && (i >= len || buf[i] == bytes[i]));
            kani::cover!(len == 4);
        }
    }
    std::mem::forget((buf, r));
}

/// A frame that was encoded is taken back as it was. For payloads up to 3 bytes.
#[kani::proof]
fn frames_round_trip() {
    let bytes: [u8; 3] = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= 3);
    let mut buf = encode_frame(&bytes[..len]).unwrap();
    assert!(buf.len() == 4 + len);
    let frame = take_frame(&mut buf).unwrap().unwrap();
    assert!(buf.is_empty() && frame.len() == len);
    let i: usize = kani::any();
    assert!(i >= len || frame[i] == bytes[i]);
    kani::cover!(len == 3);
    std::mem::forget((buf, frame));
}
