//! Signed objects as they travel, and the length-prefixed fields of what is signed
//! (docs/spec/04-transport.md#canonical-forms).

use p256::ecdsa::{SigningKey, VerifyingKey};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::ProtoError;
use crate::ids::{b64, sign, unb64, verify};

/// A signed object as it travels: `body` is base64url of a JSON text, `sig` signs the
/// ASCII bytes of `body` after a context string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signed {
    pub body: String,
    pub sig: String,
}

impl Signed {
    /// The bytes a signature covers: `context || body`.
    pub fn signed_bytes(&self, context: &[u8]) -> Vec<u8> {
        [context, self.body.as_bytes()].concat()
    }

    /// Decodes the body without checking any signature.
    pub fn decode<T: DeserializeOwned>(&self) -> Result<T, ProtoError> {
        let json = unb64(&self.body)?;
        serde_json::from_slice(&json).map_err(|_| ProtoError::Malformed("signed body"))
    }

    /// Checks the P-256 signature, then decodes the body.
    pub fn open<T: DeserializeOwned>(
        &self,
        key: &VerifyingKey,
        context: &[u8],
    ) -> Result<T, ProtoError> {
        let sig = unb64(&self.sig)?;
        verify(key, &self.signed_bytes(context), &sig)?;
        self.decode()
    }

    /// Signs `value` with a P-256 key.
    pub fn seal<T: Serialize>(
        key: &SigningKey,
        context: &[u8],
        value: &T,
    ) -> Result<Self, ProtoError> {
        let json = serde_json::to_vec(value).map_err(|_| ProtoError::Malformed("signed body"))?;
        let body = b64(&json);
        let sig = sign(key, &[context, body.as_bytes()].concat());
        Ok(Self {
            body,
            sig: b64(&sig),
        })
    }
}

/// `lp(x)`: the UTF-8 length as 2 bytes big-endian, then the bytes.
pub fn lp(out: &mut Vec<u8>, x: &str) -> Result<(), ProtoError> {
    let len = u16::try_from(x.len()).map_err(|_| ProtoError::TooLarge)?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(x.as_bytes());
    Ok(())
}

#[cfg(kani)]
mod proofs;
