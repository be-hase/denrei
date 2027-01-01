//! Relay objects: grants, relay requests and the host's proof on its connection, and the
//! byte strings that are signed for them (docs/spec/04-transport.md#relay).

use hkdf::Hkdf;
use p256::ecdsa::{SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::ProtoError;
use crate::ids::{Id, Signer, b64, parse_pub, pub_bytes, unb64};
use crate::signed::{Signed, lp};

pub const CTX_GRANT: &[u8] = b"denrei-relay-grant/1";
pub const CTX_RELAY_REQUEST: &[u8] = b"denrei-relay-request/1";
pub const CTX_HOST_AUTH: &[u8] = b"denrei-relay-host/1";
pub const CTX_PAIR_RELAY: &[u8] = b"denrei-pair-relay/1";

/// The lifetime of a paired device's grant (90 days). Every `welcome` carries a new one.
pub const GRANT_LIFETIME: u64 = 90 * 86_400;
/// The largest `message` of a relay request, as base64url text.
pub const MAX_MESSAGE: usize = 6 * 1024;
/// How far a request's `t` may be from the gateway's clock.
pub const REQUEST_WINDOW: u64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Purpose {
    /// A paired device.
    Peer,
    /// A device pairing with a ticket: the sender is the ticket's relay key.
    Pair,
}

impl Purpose {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Peer => "peer",
            Self::Pair => "pair",
        }
    }
}

/// What a grant says: the host lets `sender` reach it through the relay until `expires`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantBody {
    pub v: u32,
    /// The host signing key, base64url of the SEC1 point.
    pub host: String,
    /// The sender's signing key, base64url of the SEC1 point.
    pub sender: String,
    pub purpose: Purpose,
    /// Unix time, seconds.
    pub expires: u64,
}

/// Issues a grant, signed with the host signing key.
pub fn issue_grant(
    host: &SigningKey,
    sender: &VerifyingKey,
    purpose: Purpose,
    expires: u64,
) -> Result<Signed, ProtoError> {
    let body = GrantBody {
        v: 1,
        host: b64(&pub_bytes(host.verifying_key())),
        sender: b64(&pub_bytes(sender)),
        purpose,
        expires,
    };
    Signed::seal(host, CTX_GRANT, &body)
}

/// Opens a grant: its signature must be by its own `host` key.
pub fn open_grant(grant: &Signed) -> Result<GrantBody, ProtoError> {
    let body: GrantBody = grant.decode()?;
    if body.v != 1 {
        return Err(ProtoError::Malformed("grant"));
    }
    let key = parse_pub(&unb64(&body.host)?)?;
    grant.open(&key, CTX_GRANT)
}

/// A relay request's body, signed by the grant's sender.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestBody {
    pub v: u32,
    /// 16 random bytes, base64url.
    pub id: String,
    /// Unix time, seconds.
    pub t: u64,
    /// The `sig` of the grant the request uses.
    pub grant: String,
    /// The relayed message, base64url ([`relay_message`]).
    pub message: String,
}

/// The body of `POST /v1/relay`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayBody {
    pub grant: Signed,
    pub request: Signed,
}

impl RelayBody {
    pub fn new(
        sender: &dyn Signer,
        grant: Signed,
        id: [u8; 16],
        t: u64,
        message: String,
    ) -> Result<Self, ProtoError> {
        let request = RequestBody {
            v: 1,
            id: b64(&id),
            t,
            grant: grant.sig.clone(),
            message,
        };
        Ok(Self {
            request: Signed::seal(sender, CTX_RELAY_REQUEST, &request)?,
            grant,
        })
    }
}

/// A relay request's `message`: the sending device's id, then a sealed message from it.
pub fn relay_message(device: &Id, sealed: &[u8]) -> String {
    b64(&[device.as_slice(), sealed].concat())
}

/// The device id and the sealed message of a relay request's `message`.
pub fn read_relay_message(text: &str) -> Result<(Id, Vec<u8>), ProtoError> {
    if text.len() > MAX_MESSAGE {
        return Err(ProtoError::TooLarge);
    }
    let raw = unb64(text)?;
    if raw.len() <= 16 {
        return Err(ProtoError::Malformed("relay message"));
    }
    let (id, sealed) = raw.split_at(16);
    Ok((id.try_into().expect("16 bytes"), sealed.to_vec()))
}

/// What the host signs on a relay connection: the context, the gateway origin (its host,
/// and port when not the default), and the connection's challenge.
pub fn host_auth_message(origin: &str, nonce: &[u8]) -> Result<Vec<u8>, ProtoError> {
    let mut m = CTX_HOST_AUTH.to_vec();
    lp(&mut m, origin)?;
    m.extend_from_slice(nonce);
    Ok(m)
}

/// The pairing relay key, derived from the ticket secret `T`: the sender of a pairing
/// link's grant (docs/spec/06-security.md#pairing).
pub fn pair_relay_key(ticket: &[u8; 32]) -> SigningKey {
    let hk = Hkdf::<Sha256>::new(Some(CTX_PAIR_RELAY), ticket);
    for counter in 0u8..=255 {
        let mut scalar = [0u8; 32];
        hk.expand(&[counter], &mut scalar).expect("32 bytes");
        if let Ok(k) = SigningKey::from_slice(&scalar) {
            return k;
        }
    }
    unreachable!("256 tries without a valid scalar")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::OsRng;
    use p256::elliptic_curve::Generate;

    #[test]
    fn a_grant_opens_with_its_host_key_only() {
        let host = SigningKey::generate_from_rng(&mut OsRng);
        let device = SigningKey::generate_from_rng(&mut OsRng);
        let g = issue_grant(&host, device.verifying_key(), Purpose::Peer, 100).unwrap();
        let body = open_grant(&g).unwrap();
        assert_eq!(body.purpose, Purpose::Peer);
        assert_eq!(body.expires, 100);
        assert_eq!(body.sender, b64(&pub_bytes(device.verifying_key())));
        // Signed by another key that names the host.
        let forged = Signed::seal(&device, CTX_GRANT, &body).unwrap();
        assert!(open_grant(&forged).is_err());
    }

    #[test]
    fn a_relay_message_carries_the_device_id() {
        let id = [7u8; 16];
        let text = relay_message(&id, b"sealed");
        assert_eq!(read_relay_message(&text).unwrap(), (id, b"sealed".to_vec()));
        assert!(read_relay_message(&b64(&[1u8; 16])).is_err());
        assert!(read_relay_message(&"A".repeat(MAX_MESSAGE + 1)).is_err());
    }

    #[test]
    fn the_host_proof_covers_the_origin() {
        let a = host_auth_message("gw.example", &[1; 32]).unwrap();
        let b = host_auth_message("gw.example:8443", &[1; 32]).unwrap();
        assert_ne!(a, b);
        assert!(a.starts_with(CTX_HOST_AUTH));
    }
}
