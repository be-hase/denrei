//! Identities: P-256 keys, the ids derived from them, and their text encodings
//! (docs/spec/06-security.md#keys).

use data_encoding::{BASE32_NOPAD, BASE64URL_NOPAD};
use p256::ecdsa::{
    Signature, SigningKey, VerifyingKey, signature::Signer as _, signature::Verifier,
};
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

/// A public key as it travels: 65-byte uncompressed SEC1 (`04 || x || y`), a point on the
/// curve. Compressed and other encodings are refused.
pub fn parse_pub(bytes: &[u8]) -> Result<VerifyingKey, ProtoError> {
    if bytes.len() != 65 || bytes[0] != 0x04 {
        return Err(ProtoError::Encoding("public key"));
    }
    VerifyingKey::from_sec1_bytes(bytes).map_err(|_| ProtoError::Encoding("public key"))
}

/// A side's signing and box keys, checked as pairing takes them: each a valid wire key, and not the
/// same key, which would serve both signing and encryption.
pub fn check_key_pair(sign_key: &[u8], box_key: &[u8]) -> Result<(), ProtoError> {
    parse_pub(sign_key)?;
    parse_pub(box_key)?;
    if sign_key == box_key {
        return Err(ProtoError::Encoding(
            "the signing and box keys are the same",
        ));
    }
    Ok(())
}

/// The low-S form of a valid signature (`r || s` with s ≤ n/2), as transcripts hash it:
/// both forms of `s` verify, and give the same transcript.
pub fn low_s(sig: &[u8]) -> Result<[u8; 64], ProtoError> {
    let sig = Signature::from_slice(sig).map_err(|_| ProtoError::BadSignature)?;
    let sig = sig.normalize_s().unwrap_or(sig);
    Ok(sig.to_bytes().into())
}

/// A P-256 signing key that may live outside this process, as a phone's hardware key store
/// keeps it: it signs, and never shows its private part.
pub trait Signer: Send + Sync {
    fn public(&self) -> VerifyingKey;
    /// ECDSA with SHA-256 over `msg`; raw `r || s` (64 bytes). Fails when the store does.
    fn sign_message(&self, msg: &[u8]) -> Result<[u8; 64], ProtoError>;
}

impl Signer for SigningKey {
    fn public(&self) -> VerifyingKey {
        *self.verifying_key()
    }

    fn sign_message(&self, msg: &[u8]) -> Result<[u8; 64], ProtoError> {
        Ok(sign(self, msg))
    }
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

#[cfg(kani)]
mod proofs;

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

    #[test]
    fn keys_travel_uncompressed_and_a_side_has_two() {
        let key = SigningKey::from_slice(&[7u8; 32]).unwrap();
        let other = SigningKey::from_slice(&[8u8; 32]).unwrap();
        let pk = pub_bytes(key.verifying_key());
        let compressed = key.verifying_key().to_encoded_point(true);
        assert!(parse_pub(compressed.as_bytes()).is_err());
        let mut hybrid = pk;
        hybrid[0] = 0x06 | (pk[64] & 1);
        assert!(parse_pub(&hybrid).is_err());
        let mut off_curve = pk;
        off_curve[64] ^= 1;
        assert!(parse_pub(&off_curve).is_err());
        assert!(parse_pub(&pk[..64]).is_err());
        assert!(parse_pub(&[0]).is_err());
        let opk = pub_bytes(other.verifying_key());
        check_key_pair(&pk, &opk).unwrap();
        assert!(check_key_pair(&pk, &pk).is_err());
        assert!(check_key_pair(&pk, compressed.as_bytes()).is_err());
    }

    #[test]
    fn both_forms_of_s_verify_and_normalize_alike() {
        let key = SigningKey::from_slice(&[7u8; 32]).unwrap();
        let sig = Signature::from_slice(&sign(&key, b"m")).unwrap();
        let low = sig.normalize_s().unwrap_or(sig);
        let (r, s) = low.split_scalars();
        let high = Signature::from_scalars(r, -*s).unwrap();
        let (low, high): ([u8; 64], [u8; 64]) = (low.to_bytes().into(), high.to_bytes().into());
        assert_ne!(low, high);
        verify(key.verifying_key(), b"m", &low).unwrap();
        verify(key.verifying_key(), b"m", &high).unwrap();
        assert_eq!(low_s(&high).unwrap(), low);
        assert_eq!(low_s(&low).unwrap(), low);
    }
}
