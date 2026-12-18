//! Push gateway objects: bindings, push addresses and push requests, and the byte strings
//! that are signed or MACed for them (docs/spec/04-transport.md#canonical-forms).

use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use p256::ecdsa::{SigningKey, VerifyingKey};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;

use crate::ProtoError;
use crate::ids::{b64, parse_pub, pub_bytes, sign, unb64, verify};

pub const CTX_BINDING: &[u8] = b"denrei-binding/1";
pub const CTX_ADDRESS: &[u8] = b"denrei-push-address/1";
pub const CTX_REQUEST: &[u8] = b"denrei-push-request/1";
pub const CTX_BIND: &[u8] = b"denrei-bind/1";
pub const CTX_BIND_CONFIRM: &[u8] = b"denrei-bind-confirm/1";
pub const CTX_BIND_RENEW: &[u8] = b"denrei-bind-renew/1";
pub const CTX_BIND_CHILD: &[u8] = b"denrei-bind-child/1";
pub const CTX_PAIR_PUSH: &[u8] = b"denrei-pair-push/1";

/// A binding's lifetime (400 days).
pub const BINDING_LIFETIME: u64 = 400 * 86_400;
/// The longest an address a device issues lasts (30 days): how long a host the device has
/// forgotten can still push to it.
pub const DEVICE_ADDRESS_LIFETIME: u64 = 30 * 86_400;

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

/// What the gateway signs when an app has proved it receives pushes at `token`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingBody {
    pub v: u32,
    /// The APNs token, lowercase hex.
    pub token: String,
    /// `ios`, `ios-liveactivity`, `ios-start` or `mac`.
    pub app: String,
    /// `sandbox` or `production`.
    pub env: String,
    pub topic: String,
    /// The owner's signing key, base64url of the SEC1 uncompressed point.
    pub owner: String,
    pub issued: u64,
    pub expires: u64,
}

impl BindingBody {
    pub fn owner_key(&self) -> Result<VerifyingKey, ProtoError> {
        parse_pub(&unb64(&self.owner)?)
    }
}

/// `peer`, or `pair` for the address in a pairing QR code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Purpose {
    Peer,
    Pair,
}

/// A recipient's permission for one sender to push to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressBody {
    pub v: u32,
    pub binding: Signed,
    /// The one key that may sign requests with this address.
    pub sender: String,
    pub purpose: Purpose,
    pub r#gen: u64,
    pub expires: u64,
}

/// A push address after its owner's signature was checked.
#[derive(Debug, Clone)]
pub struct Address {
    pub body: AddressBody,
    pub binding: BindingBody,
    pub signed: Signed,
}

impl Address {
    /// Signs an address for `sender`. It expires no later than the binding.
    pub fn issue(
        owner: &SigningKey,
        binding: Signed,
        sender: &VerifyingKey,
        purpose: Purpose,
        generation: u64,
        expires: u64,
    ) -> Result<Signed, ProtoError> {
        let b: BindingBody = binding.decode()?;
        if b.owner != b64(&pub_bytes(owner.verifying_key())) {
            return Err(ProtoError::Malformed("binding of another owner"));
        }
        let body = AddressBody {
            v: 1,
            binding,
            sender: b64(&pub_bytes(sender)),
            purpose,
            r#gen: generation,
            expires: expires.min(b.expires),
        };
        Signed::seal(owner, CTX_ADDRESS, &body)
    }

    /// Checks the address's signature against its binding's owner. The binding's own
    /// signature is the gateway's to check.
    pub fn open(signed: &Signed) -> Result<Self, ProtoError> {
        let body: AddressBody = signed.decode()?;
        let binding: BindingBody = body.binding.decode()?;
        let owner = binding.owner_key()?;
        let checked: AddressBody = signed.open(&owner, CTX_ADDRESS)?;
        Ok(Self {
            body: checked,
            binding,
            signed: signed.clone(),
        })
    }

    pub fn sender_key(&self) -> Result<VerifyingKey, ProtoError> {
        parse_pub(&unb64(&self.body.sender)?)
    }

    /// Whether it may be used at `now` (Unix seconds).
    pub fn valid_at(&self, now: u64) -> bool {
        now < self.body.expires && now < self.binding.expires
    }
}

/// The body of `POST /v1/push`'s `request`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestBody {
    pub address_sig: String,
    /// 16 random bytes, base64url.
    pub id: String,
    /// `sealed`, `alert`, `background` or `liveactivity`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub urgent: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub expires: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collapse: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alert: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
}

/// The JSON body of `POST /v1/push`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushBody {
    pub address: Signed,
    pub request: Signed,
}

impl PushBody {
    /// Signs `request` for `address` with the sender's key, filling in `address_sig`.
    pub fn new(
        sender: &SigningKey,
        address: &Signed,
        mut request: RequestBody,
    ) -> Result<Self, ProtoError> {
        request.address_sig = address.sig.clone();
        Ok(Self {
            address: address.clone(),
            request: Signed::seal(sender, CTX_REQUEST, &request)?,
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

/// The input of the bind challenge's HMAC.
pub fn challenge_input(
    env: &str,
    topic: &str,
    token: &str,
    app: &str,
    owner: &str,
    t: u64,
) -> Result<Vec<u8>, ProtoError> {
    let mut m = CTX_BIND.to_vec();
    for x in [env, topic, token, app, owner] {
        lp(&mut m, x)?;
    }
    m.extend_from_slice(&t.to_be_bytes());
    Ok(m)
}

/// `K_bind`, from the 32-byte Ed25519 seed of the gateway key.
pub fn bind_key(gateway_seed: &[u8; 32]) -> [u8; 32] {
    let hk = Hkdf::<Sha256>::new(Some(b"denrei-bind-key/1"), gateway_seed);
    let mut k = [0u8; 32];
    hk.expand(b"", &mut k).expect("32 bytes");
    k
}

/// The bind challenge `c`.
pub fn challenge(k_bind: &[u8; 32], input: &[u8]) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(k_bind).expect("any key length");
    mac.update(input);
    mac.finalize().into_bytes().into()
}

/// What the owner signs to confirm a challenge.
pub fn confirm_message(c: &[u8; 32]) -> Vec<u8> {
    [CTX_BIND_CONFIRM, c].concat()
}

/// What the owner signs to renew a binding (`binding_sig` is the binding's `sig` text).
pub fn renew_message(binding_sig: &str, t: u64) -> Result<Vec<u8>, ProtoError> {
    let mut m = CTX_BIND_RENEW.to_vec();
    lp(&mut m, binding_sig)?;
    m.extend_from_slice(&t.to_be_bytes());
    Ok(m)
}

/// What the owner signs to get a child binding for a Live Activity token
/// (`parent_sig` is the parent binding's `sig` text).
pub fn child_message(
    parent_sig: &str,
    app: &str,
    token: &str,
    t: u64,
) -> Result<Vec<u8>, ProtoError> {
    let mut m = CTX_BIND_CHILD.to_vec();
    lp(&mut m, parent_sig)?;
    lp(&mut m, app)?;
    lp(&mut m, token)?;
    m.extend_from_slice(&t.to_be_bytes());
    Ok(m)
}

/// The pairing push key, derived from the ticket secret `T`
/// (docs/spec/06-security.md#pairing).
pub fn pair_push_key(ticket: &[u8; 32]) -> SigningKey {
    let hk = Hkdf::<Sha256>::new(Some(CTX_PAIR_PUSH), ticket);
    for counter in 0u8..=255 {
        let mut scalar = [0u8; 32];
        hk.expand(&[counter], &mut scalar).expect("32 bytes");
        if let Ok(k) = SigningKey::from_slice(&scalar) {
            return k;
        }
    }
    unreachable!("256 tries without a valid scalar")
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use super::*;
    use rand_core::OsRng;

    fn binding_for(owner: &SigningKey, expires: u64) -> Signed {
        let body = BindingBody {
            v: 1,
            token: "ab".repeat(32),
            app: "mac".into(),
            env: "sandbox".into(),
            topic: "example.denrei.mac".into(),
            owner: b64(&pub_bytes(owner.verifying_key())),
            issued: 1,
            expires,
        };
        // The gateway's signature isn't checked here.
        Signed {
            body: b64(&serde_json::to_vec(&body).unwrap()),
            sig: b64(&[0u8; 64]),
        }
    }

    #[test]
    fn an_address_opens_with_its_owner_key_only() {
        let owner = SigningKey::random(&mut OsRng);
        let sender = SigningKey::random(&mut OsRng);
        let signed = Address::issue(
            &owner,
            binding_for(&owner, 1000),
            sender.verifying_key(),
            Purpose::Peer,
            3,
            5000,
        )
        .unwrap();
        let a = Address::open(&signed).unwrap();
        assert_eq!(a.body.r#gen, 3);
        assert_eq!(a.body.expires, 1000, "no later than the binding");
        assert!(a.valid_at(999) && !a.valid_at(1000));
        assert_eq!(a.sender_key().unwrap(), *sender.verifying_key());

        let mut forged = signed.clone();
        forged.sig = b64(&sign(&sender, &signed.signed_bytes(CTX_ADDRESS)));
        assert!(Address::open(&forged).is_err());
    }

    #[test]
    fn an_address_needs_the_owners_binding() {
        let owner = SigningKey::random(&mut OsRng);
        let other = SigningKey::random(&mut OsRng);
        assert!(
            Address::issue(
                &owner,
                binding_for(&other, 1000),
                owner.verifying_key(),
                Purpose::Peer,
                1,
                10,
            )
            .is_err()
        );
    }

    #[test]
    fn a_request_names_its_address() {
        let owner = SigningKey::random(&mut OsRng);
        let sender = SigningKey::random(&mut OsRng);
        let address = Address::issue(
            &owner,
            binding_for(&owner, 1000),
            sender.verifying_key(),
            Purpose::Peer,
            1,
            1000,
        )
        .unwrap();
        let push = PushBody::new(
            &sender,
            &address,
            RequestBody {
                address_sig: String::new(),
                id: b64(&[7; 16]),
                kind: "sealed".into(),
                urgent: Some(true),
                from: Some("x".into()),
                expires: 100,
                collapse: None,
                alert: None,
                payload: Some(Value::String("AAAA".into())),
            },
        )
        .unwrap();
        let r: RequestBody = push
            .request
            .open(sender.verifying_key(), CTX_REQUEST)
            .unwrap();
        assert_eq!(r.address_sig, address.sig);
        let json = String::from_utf8(unb64(&push.request.body).unwrap()).unwrap();
        assert!(!json.contains("null"), "absent fields are left out: {json}");
    }

    #[test]
    fn the_pairing_push_key_is_fixed_by_the_ticket() {
        let a = pair_push_key(&[1; 32]);
        let b = pair_push_key(&[1; 32]);
        let c = pair_push_key(&[2; 32]);
        assert_eq!(a.verifying_key(), b.verifying_key());
        assert_ne!(a.verifying_key(), c.verifying_key());
    }
}
