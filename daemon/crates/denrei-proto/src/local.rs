//! The local path: Bonjour discovery tags and TCP framing (docs/spec/04-transport.md#local-path).

use data_encoding::BASE32_NOPAD;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::ProtoError;

/// The Bonjour service type the daemon registers.
pub const SERVICE_TYPE: &str = "_denrei._tcp";

/// The largest frame payload on any path.
pub const MAX_FRAME: usize = 512 * 1024;

fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("any key length");
    for p in parts {
        mac.update(p);
    }
    mac.finalize().into_bytes().into()
}

fn tag_text(mac: &[u8; 32]) -> String {
    BASE32_NOPAD.encode(&mac[..10]).to_ascii_lowercase()
}

/// The tag paired devices look for on `day` (days since 1970-01-01, UTC).
pub fn discovery_tag(discovery_key: &[u8; 32], day: u64) -> String {
    tag_text(&hmac(
        discovery_key,
        &[b"denrei-local/1", day.to_string().as_bytes()],
    ))
}

/// The tag announced while the pairing ticket `ticket` is open.
pub fn pairing_tag(ticket: &[u8; 32]) -> String {
    tag_text(&hmac(ticket, &[b"denrei-local-pair/1"]))
}

/// Days since 1970-01-01 in UTC for a Unix time in seconds.
pub fn day_of(unix_secs: u64) -> u64 {
    unix_secs / 86_400
}

/// `u32 length (big-endian) || payload`.
pub fn encode_frame(payload: &[u8]) -> Result<Vec<u8>, ProtoError> {
    if payload.len() > MAX_FRAME {
        return Err(ProtoError::TooLarge);
    }
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

/// The payload length announced by a frame header, checked against the limit.
pub fn frame_len(header: [u8; 4]) -> Result<usize, ProtoError> {
    let len = u32::from_be_bytes(header) as usize;
    if len > MAX_FRAME {
        return Err(ProtoError::TooLarge);
    }
    Ok(len)
}

/// Takes the first frame out of the bytes received so far, or nothing while it isn't whole.
/// A header over the limit is refused before its payload is waited for.
pub fn take_frame(buf: &mut Vec<u8>) -> Result<Option<Vec<u8>>, ProtoError> {
    let Some(header) = buf.first_chunk::<4>() else {
        return Ok(None);
    };
    let end = 4 + frame_len(*header)?;
    if buf.len() < end {
        return Ok(None);
    }
    let frame = buf[4..end].to_vec();
    buf.drain(..end);
    Ok(Some(frame))
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_are_short_and_differ_by_day_and_key() {
        let k = [1u8; 32];
        let t = discovery_tag(&k, 20_000);
        assert_eq!(t.len(), 16);
        assert_eq!(t, t.to_ascii_lowercase());
        assert_ne!(t, discovery_tag(&k, 20_001));
        assert_ne!(t, discovery_tag(&[2u8; 32], 20_000));
        assert_ne!(pairing_tag(&k), t);
        assert_eq!(day_of(86_400 * 3 + 5), 3);
    }

    #[test]
    fn frames_round_trip_and_respect_the_limit() {
        let f = encode_frame(b"abc").unwrap();
        assert_eq!(f, [0, 0, 0, 3, b'a', b'b', b'c']);
        assert_eq!(frame_len(f[..4].try_into().unwrap()).unwrap(), 3);
        assert!(encode_frame(&vec![0; MAX_FRAME + 1]).is_err());
        assert!(frame_len(((MAX_FRAME + 1) as u32).to_be_bytes()).is_err());
    }
}
