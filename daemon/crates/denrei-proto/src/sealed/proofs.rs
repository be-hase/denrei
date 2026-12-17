//! Kani proofs of how a sealed message is taken apart (docs/model/kani.md): in front of the
//! decryption, and between it and the signature check.

use super::*;

/// `N` arbitrary bytes, of which the input is a prefix of any length.
fn any_input<const N: usize>(bytes: &[u8; N]) -> &[u8] {
    let len: usize = kani::any();
    kani::assume(len <= N);
    &bytes[..len]
}

/// The key is the first 65 bytes and the ciphertext the rest, of 16 bytes at least.
#[kani::proof]
fn sealed_parts() {
    let bytes: [u8; 256] = kani::any();
    let sealed = any_input(&bytes);
    match split_sealed(sealed) {
        Ok((enc, ct)) => {
            assert!(enc.len() == 65 && ct.len() >= 16 && enc.len() + ct.len() == sealed.len());
            assert!(enc.as_ptr() == sealed.as_ptr() && ct.as_ptr() == sealed[65..].as_ptr());
            kani::cover!(ct.len() == 16);
            kani::cover!(sealed.len() == 256);
        }
        Err(_) => {
            assert!(sealed.len() < 81);
            kani::cover!(sealed.is_empty());
            kani::cover!(sealed.len() == 80);
        }
    }
}

/// Whatever length is announced: taken only when it is exactly what lies between the length
/// field and the signature, which are then the whole message.
#[kani::proof]
fn plaintext_parts() {
    let bytes: [u8; 256] = kani::any();
    let pt = any_input(&bytes);
    let announced = (pt.len() >= 4).then(|| u32::from_be_bytes([pt[0], pt[1], pt[2], pt[3]]));
    match split_plaintext(pt) {
        Ok((payload, sig)) => {
            assert!(announced == Some(payload.len() as u32));
            assert!(sig.len() == 64 && 4 + payload.len() + 64 == pt.len());
            assert!(payload.as_ptr() == pt[4..].as_ptr());
            assert!(sig.as_ptr() == pt[4 + payload.len()..].as_ptr());
            kani::cover!(payload.is_empty());
            kani::cover!(pt.len() == 256);
        }
        Err(_) => {
            assert!(pt.len() < 68 || announced != Some((pt.len() - 68) as u32));
            kani::cover!(pt.len() >= 68 && announced == Some(u32::MAX));
            kani::cover!(pt.len() == 67);
        }
    }
}
