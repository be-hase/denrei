//! Identities: P-256 keys, the ids derived from them, and their text encodings
//! (docs/spec/06-security.md#keys).

use data_encoding::{BASE32_NOPAD, BASE64URL_NOPAD};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey, signature::Signer, signature::Verifier};
use sha2::{Digest, Sha256};

use crate::ProtoError;

/// Host and device ids: the first 16 bytes of SHA-256 over the compressed signing key.
pub type Id = [u8; 16];

/// Uncompressed SEC1 public key (65 bytes).
pub type PubBytes = [u8; 65];

pub fn id_of(key: &VerifyingKey) -> Id {
    let digest = Sha256::digest(key.to_encoded_point(true).as_bytes());
    let mut id = [0u8; 16];
    id.copy_from_slice(&digest[..16]);
    id
}

/// Lowercase base32 without padding (26 characters).
pub fn encode_id(id: &Id) -> String {
    BASE32_NOPAD.encode(id).to_ascii_lowercase()
}

pub fn decode_id(s: &str) -> Result<Id, ProtoError> {
    let bytes = BASE32_NOPAD
        .decode(s.to_ascii_uppercase().as_bytes())
        .map_err(|_| ProtoError::Encoding("id"))?;
    bytes.try_into().map_err(|_| ProtoError::Encoding("id"))
}

pub fn b64(bytes: &[u8]) -> String {
    BASE64URL_NOPAD.encode(bytes)
}

pub fn unb64(s: &str) -> Result<Vec<u8>, ProtoError> {
    BASE64URL_NOPAD
        .decode(s.as_bytes())
        .map_err(|_| ProtoError::Encoding("base64"))
}

pub fn pub_bytes(key: &VerifyingKey) -> PubBytes {
    let point = key.to_encoded_point(false);
    let mut out = [0u8; 65];
    out.copy_from_slice(point.as_bytes());
    out
}

pub fn parse_pub(bytes: &[u8]) -> Result<VerifyingKey, ProtoError> {
    VerifyingKey::from_sec1_bytes(bytes).map_err(|_| ProtoError::Encoding("public key"))
}

/// ECDSA P-256 with SHA-256 over `msg`; raw `r || s` (64 bytes).
pub fn sign(key: &SigningKey, msg: &[u8]) -> [u8; 64] {
    let sig: Signature = key.sign(msg);
    sig.to_bytes().into()
}

pub fn verify(key: &VerifyingKey, msg: &[u8], sig: &[u8]) -> Result<(), ProtoError> {
    let sig = Signature::from_slice(sig).map_err(|_| ProtoError::BadSignature)?;
    key.verify(msg, &sig).map_err(|_| ProtoError::BadSignature)
}

pub fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().into()
}

/// The message signed to authenticate a connection to the relay.
pub fn relay_auth_message(host_id: &Id, client_id: &Id, challenge: &[u8]) -> Vec<u8> {
    [
        b"rca-relay-auth-v1".as_slice(),
        host_id,
        client_id,
        challenge,
    ]
    .concat()
}

/// The message the host signs over the device list it uploads (`list` is the exact JSON text).
pub fn device_list_message(host_id: &Id, list: &str) -> Vec<u8> {
    [b"rca-devices/1".as_slice(), host_id, list.as_bytes()].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_round_trip() {
        let key = SigningKey::from_slice(&[7u8; 32]).unwrap();
        let id = id_of(key.verifying_key());
        let s = encode_id(&id);
        assert_eq!(s.len(), 26);
        assert_eq!(s, s.to_ascii_lowercase());
        assert_eq!(decode_id(&s).unwrap(), id);
        let pk = pub_bytes(key.verifying_key());
        assert_eq!(&parse_pub(&pk).unwrap(), key.verifying_key());
        let sig = sign(&key, b"m");
        verify(key.verifying_key(), b"m", &sig).unwrap();
        assert!(verify(key.verifying_key(), b"n", &sig).is_err());
    }
}
