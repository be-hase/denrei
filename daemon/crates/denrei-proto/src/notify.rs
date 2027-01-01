//! Notifications: the address a device gives a host, the host's request to the gateway, what a
//! notification says, and the frames that hand a request to a hub
//! (docs/spec/04-transport.md#notifications).

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use hpke::aead::AesGcm256;
use hpke::kdf::HkdfSha256;
use hpke::kem::DhP256HkdfSha256;
use hpke::{Deserializable, OpModeR, OpModeS, Serializable};
use p256::ecdsa::VerifyingKey;
use rand_core::CryptoRng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ProtoError;
use crate::ids::{Id, Signer, b64, parse_pub, pub_bytes, unb64};
use crate::sealed::{self, Kind, hpke_open, hpke_seal, split_sealed};
use crate::signed::{Signed, lp};

pub const CTX_ADDRESS: &[u8] = b"denrei-notify-address/1";
pub const CTX_REQUEST: &[u8] = b"denrei-notify-request/1";
const CTX_TOKEN: &[u8] = b"denrei-notify-token/1";
const CTX_HUB: &[u8] = b"denrei-notify-hub/1";
const EXPORT_REPLY: &[u8] = b"denrei-notify-hub-reply/1";

/// How long an address is good for (30 days). The device gives a new one at every connection.
pub const ADDRESS_LIFETIME: u64 = 30 * 86_400;
/// The furthest ahead an address may expire: its lifetime, and a day for clocks.
const MAX_AHEAD: u64 = ADDRESS_LIFETIME + 86_400;
/// How old a request may be, and how far ahead of the reader's clock.
pub const REQUEST_AGE: u64 = 300;
pub const REQUEST_AHEAD: u64 = 60;
/// The largest `message` of a request, as base64url text: APNs and FCM take 4,096 bytes in all.
pub const MAX_MESSAGE: usize = 3 * 1024;
/// The largest title, in UTF-8 bytes. The host cuts a longer one.
pub const MAX_TITLE: usize = 512;
/// The largest token, in bytes.
pub const MAX_TOKEN: usize = 512;
/// The most hubs an address names.
pub const MAX_HUBS: usize = 4;
/// The largest body of a request to the gateway, and the largest frame to a hub.
pub const MAX_BODY: usize = 12 * 1024;

/// The first byte of a frame that hands a request to a hub, and of the hub's answer. They
/// share the numbers of the handshake's messages.
pub const MSG_NOTIFY: u8 = 0x09;
pub const MSG_NOTIFIED: u8 = 0x0a;

/// Who delivers to the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    /// Apple's, for iPhone and iPad.
    Apns,
    /// Firebase Cloud Messaging, for Android.
    Fcm,
}

/// The APNs environment a token belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Environment {
    Development,
    Production,
}

/// A hub that may pass a request on, with the device's enrollment there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubRef {
    /// The hub's host signing key.
    pub host: String,
    pub enrollment: i64,
}

/// Where one host may send one device's notifications. Signed by the device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressBody {
    pub v: u32,
    /// The device signing key, base64url of the SEC1 point.
    pub device: String,
    /// The signing key of the only host that may use it.
    pub host: String,
    /// The device's enrollment with that host.
    pub enrollment: i64,
    pub service: Service,
    /// The app's bundle identifier, or its package name on Android.
    pub app: String,
    /// With APNs, and only there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<Environment>,
    /// The token (with FCM the app's Firebase installation id, in UTF-8), sealed to the gateway ([`seal_token`]), base64url.
    pub token: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hubs: Vec<HubRef>,
    /// Unix time, seconds.
    pub expires: u64,
}

/// Seals a device's token to the gateway's key. The device's key is part of what it is sealed
/// under, so it opens only in an address that this device signed.
pub fn seal_token(
    gateway: &[u8],
    device: &VerifyingKey,
    token: &[u8],
    rng: &mut impl CryptoRng,
) -> Result<String, ProtoError> {
    if token.is_empty() || token.len() > MAX_TOKEN {
        return Err(ProtoError::TooLarge);
    }
    let info = token_info(&b64(&pub_bytes(device)))?;
    Ok(b64(&hpke_seal(gateway, &info, token, rng)?))
}

/// Opens the token of an address, with the gateway's key.
pub fn open_token(gateway_secret: &[u8], address: &AddressBody) -> Result<Vec<u8>, ProtoError> {
    let info = token_info(&address.device)?;
    hpke_open(gateway_secret, &info, &unb64(&address.token)?)
}

/// What a token is sealed under: the label, then the device's key as text.
pub fn token_info(device: &str) -> Result<Vec<u8>, ProtoError> {
    let mut info = CTX_TOKEN.to_vec();
    lp(&mut info, device)?;
    Ok(info)
}

/// Opens an address: the signature must be by its own `device` key.
pub fn open_address(address: &Signed) -> Result<AddressBody, ProtoError> {
    let body: AddressBody = address.decode()?;
    let device = parse_pub(&unb64(&body.device)?)?;
    let body: AddressBody = address.open(&device, CTX_ADDRESS)?;
    let placed = body.env.is_some() == (body.service == Service::Apns);
    if body.v != 1 || body.hubs.len() > MAX_HUBS || body.app.is_empty() || !placed {
        return Err(ProtoError::Malformed("notification address"));
    }
    parse_pub(&unb64(&body.host)?)?;
    unb64(&body.token)?;
    Ok(body)
}

impl AddressBody {
    /// Whether it can still be used at `now` (Unix seconds).
    pub fn is_current(&self, now: u64) -> bool {
        self.expires > now && self.expires <= now.saturating_add(MAX_AHEAD)
    }
}

/// A host's request to send one notification. Signed by the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestBody {
    pub v: u32,
    /// 16 random bytes, base64url. A further try is a request of its own.
    pub id: String,
    /// Unix time, seconds.
    pub t: u64,
    /// SHA-256 of the address's `body`, base64url.
    pub address: String,
    /// Names what this notification replaces on the device.
    pub replaces: String,
    /// What it says, sealed to the device ([`seal_content`]), base64url.
    pub message: String,
}

/// The body of `POST /v1/notify`, and what a hub passes on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotifyBody {
    pub address: Signed,
    pub request: Signed,
}

impl NotifyBody {
    pub fn new(
        host: &dyn Signer,
        address: Signed,
        id: [u8; 16],
        t: u64,
        replaces: &[u8; 16],
        message: String,
    ) -> Result<Self, ProtoError> {
        if message.len() > MAX_MESSAGE {
            return Err(ProtoError::TooLarge);
        }
        let request = RequestBody {
            v: 1,
            id: b64(&id),
            t,
            address: address_hash(&address),
            replaces: b64(replaces),
            message,
        };
        Ok(Self {
            request: Signed::seal(host, CTX_REQUEST, &request)?,
            address,
        })
    }

    /// Checks both signatures, that the request is by the host the address names and for this
    /// address, and both times against `now` (Unix seconds).
    pub fn check(&self, now: u64) -> Result<(AddressBody, RequestBody), ProtoError> {
        let address = open_address(&self.address)?;
        let host = parse_pub(&unb64(&address.host)?)?;
        let request: RequestBody = self.request.open(&host, CTX_REQUEST)?;
        let sized = |text: &str| unb64(text).is_ok_and(|b| b.len() == 16);
        if request.v != 1
            || !sized(&request.id)
            || !sized(&request.replaces)
            || request.message.len() > MAX_MESSAGE
        {
            return Err(ProtoError::Malformed("notification request"));
        }
        let fresh = request.t <= now.saturating_add(REQUEST_AHEAD)
            && now <= request.t.saturating_add(REQUEST_AGE);
        if request.address != address_hash(&self.address) || !address.is_current(now) || !fresh {
            return Err(ProtoError::Malformed("notification request"));
        }
        Ok((address, request))
    }
}

fn address_hash(address: &Signed) -> String {
    b64(&Sha256::digest(address.body.as_bytes()))
}

/// Why the user is needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Reason {
    Approval,
    Question,
    Failed,
    Undelivered,
    Done,
}

/// What a notification says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Content {
    /// The event: 16 random bytes, base64url, the same in every try, so that the device knows
    /// one it has already shown.
    pub event: String,
    /// When it happened. Unix time, seconds.
    pub t: u64,
    /// The device's enrollment with the host.
    pub enrollment: i64,
    /// The session.
    pub s: String,
    pub reason: Reason,
    /// The session's title, at most [`MAX_TITLE`] bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// Cuts a title to what fits in a notification, at a character. A control character, which
/// takes six bytes in JSON, becomes a space.
pub fn cut_title(title: &str) -> String {
    let title = title.replace(char::is_control, " ");
    if title.len() <= MAX_TITLE {
        return title;
    }
    let mut end = MAX_TITLE - '…'.len_utf8();
    while !title.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", title[..end].trim_end())
}

/// Seals what a notification says to the device's notification key, signed by the host.
pub fn seal_content(
    host_id: &Id,
    device_id: &Id,
    host: &dyn Signer,
    notify_key: &[u8],
    content: &Content,
    rng: &mut impl CryptoRng,
) -> Result<String, ProtoError> {
    let payload = serde_json::to_vec(content).map_err(|_| ProtoError::Malformed("content"))?;
    let kind = Kind::Notify;
    let sealed = sealed::seal(kind, host_id, device_id, host, notify_key, &payload, rng)?;
    let text = b64(&sealed);
    if text.len() > MAX_MESSAGE {
        return Err(ProtoError::TooLarge);
    }
    Ok(text)
}

/// Opens what a notification says, on the device.
pub fn open_content(
    host_id: &Id,
    device_id: &Id,
    host: &VerifyingKey,
    notify_secret: &[u8],
    message: &str,
) -> Result<Content, ProtoError> {
    let payload = open_payload(host_id, device_id, host, notify_secret, message)?;
    serde_json::from_slice(&payload).map_err(|_| ProtoError::Malformed("content"))
}

/// The JSON of what a notification says, which may be of a kind this version doesn't know.
pub fn open_payload(
    host_id: &Id,
    device_id: &Id,
    host: &VerifyingKey,
    notify_secret: &[u8],
    message: &str,
) -> Result<Vec<u8>, ProtoError> {
    let sealed = unb64(message)?;
    let kind = Kind::Notify;
    sealed::open(kind, host_id, device_id, host, notify_secret, &sealed)
}

/// How the hub's attempt to pass a request on went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    /// The service took it.
    Sent,
    /// The device's token is no longer good: the host drops the address.
    Gone,
    /// It may work later.
    Later,
    /// It won't work as it is.
    Refused,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubReply {
    pub outcome: Outcome,
    /// With `later`: how many seconds the gateway asks to wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<u64>,
}

type Kem = DhP256HkdfSha256;

/// The length of an AES-GCM nonce.
const NONCE: usize = 12;

/// The key of a hub's answer, which only the two ends of one exchange derive.
pub struct ReplyKey([u8; 32]);

/// What a request to a hub is sealed under: the label, then the hub's id.
fn hub_info(hub: &Id) -> Vec<u8> {
    [CTX_HUB, hub].concat()
}

/// The frame that hands `body` to a hub, sealed to the hub's box key.
pub fn seal_to_hub(
    hub: &Id,
    hub_box: &[u8],
    body: &NotifyBody,
    rng: &mut impl CryptoRng,
) -> Result<(Vec<u8>, ReplyKey), ProtoError> {
    parse_pub(hub_box)?;
    let key = <Kem as hpke::Kem>::PublicKey::from_bytes(hub_box)
        .map_err(|_| ProtoError::Encoding("public key"))?;
    let (enc, mut ctx) = hpke::setup_sender_with_rng::<AesGcm256, HkdfSha256, Kem>(
        &OpModeS::Base,
        &key,
        &hub_info(hub),
        rng,
    )
    .map_err(|_| ProtoError::Crypto)?;
    let text = serde_json::to_vec(body).map_err(|_| ProtoError::Malformed("notification"))?;
    let sealed = ctx.seal(&text, b"").map_err(|_| ProtoError::Crypto)?;
    let mut reply = [0; 32];
    ctx.export(EXPORT_REPLY, &mut reply)
        .map_err(|_| ProtoError::Crypto)?;
    let frame = [&[MSG_NOTIFY], enc.to_bytes().as_slice(), &sealed].concat();
    if frame.len() > MAX_BODY {
        return Err(ProtoError::TooLarge);
    }
    Ok((frame, ReplyKey(reply)))
}

/// Opens such a frame at the hub.
pub fn open_at_hub(
    hub: &Id,
    hub_box_secret: &[u8],
    frame: &[u8],
) -> Result<(NotifyBody, ReplyKey), ProtoError> {
    if frame.len() > MAX_BODY {
        return Err(ProtoError::TooLarge);
    }
    let malformed = || ProtoError::Malformed("notification frame");
    let rest = frame.strip_prefix(&[MSG_NOTIFY]).ok_or_else(malformed)?;
    let (enc, sealed) = split_sealed(rest)?;
    if enc[0] != 0x04 {
        return Err(malformed());
    }
    let secret = <Kem as hpke::Kem>::PrivateKey::from_bytes(hub_box_secret)
        .map_err(|_| ProtoError::Encoding("private key"))?;
    let enc = <Kem as hpke::Kem>::EncappedKey::from_bytes(enc).map_err(|_| malformed())?;
    let mut ctx = hpke::setup_receiver::<AesGcm256, HkdfSha256, Kem>(
        &OpModeR::Base,
        &secret,
        &enc,
        &hub_info(hub),
    )
    .map_err(|_| ProtoError::Crypto)?;
    let text = ctx.open(sealed, b"").map_err(|_| ProtoError::Crypto)?;
    let mut reply = [0; 32];
    ctx.export(EXPORT_REPLY, &mut reply)
        .map_err(|_| ProtoError::Crypto)?;
    let body = serde_json::from_slice(&text).map_err(|_| malformed())?;
    Ok((body, ReplyKey(reply)))
}

impl ReplyKey {
    fn cipher(&self) -> Aes256Gcm {
        Aes256Gcm::new_from_slice(&self.0).expect("32 bytes")
    }

    /// The hub's answer. A frame sent to the hub again leads to the same key, so each answer
    /// has a nonce of its own.
    pub fn seal(self, reply: &HubReply, rng: &mut impl CryptoRng) -> Result<Vec<u8>, ProtoError> {
        let mut nonce = [0; NONCE];
        rng.fill_bytes(&mut nonce);
        let text = serde_json::to_vec(reply).map_err(|_| ProtoError::Malformed("hub reply"))?;
        let sealed = self
            .cipher()
            .encrypt(&Nonce::from(nonce), text.as_slice())
            .map_err(|_| ProtoError::Crypto)?;
        Ok([&[MSG_NOTIFIED], nonce.as_slice(), &sealed].concat())
    }

    /// Opens the hub's answer: nobody but the hub the request was sealed to can have made it.
    pub fn open(self, frame: &[u8]) -> Result<HubReply, ProtoError> {
        let malformed = || ProtoError::Malformed("hub reply");
        let rest = frame.strip_prefix(&[MSG_NOTIFIED]).ok_or_else(malformed)?;
        let (nonce, sealed) = rest.split_first_chunk::<NONCE>().ok_or_else(malformed)?;
        let text = self
            .cipher()
            .decrypt(&Nonce::from(*nonce), sealed)
            .map_err(|_| ProtoError::Crypto)?;
        serde_json::from_slice(&text).map_err(|_| malformed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::id_of;
    use crate::rng::OsRng;
    use crate::sealed::box_public;
    use p256::SecretKey;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::Generate;

    const NOW: u64 = 1_765_700_000;

    struct World {
        host: SigningKey,
        device: SigningKey,
        gateway: SecretKey,
        notify: SecretKey,
        hub_box: SecretKey,
    }

    fn world() -> World {
        World {
            host: SigningKey::generate_from_rng(&mut OsRng),
            device: SigningKey::generate_from_rng(&mut OsRng),
            gateway: SecretKey::generate_from_rng(&mut OsRng),
            notify: SecretKey::generate_from_rng(&mut OsRng),
            hub_box: SecretKey::generate_from_rng(&mut OsRng),
        }
    }

    impl World {
        fn address(&self) -> AddressBody {
            let device = self.device.verifying_key();
            AddressBody {
                v: 1,
                device: b64(&pub_bytes(device)),
                host: b64(&pub_bytes(self.host.verifying_key())),
                enrollment: 7,
                service: Service::Apns,
                app: "app.example".into(),
                env: Some(Environment::Production),
                token: seal_token(&box_public(&self.gateway), device, &[9; 32], &mut OsRng)
                    .unwrap(),
                hubs: vec![],
                expires: NOW + ADDRESS_LIFETIME,
            }
        }

        fn signed(&self, address: &AddressBody) -> Signed {
            Signed::seal(&self.device, CTX_ADDRESS, address).unwrap()
        }

        fn body(&self, address: &AddressBody, host: &SigningKey, t: u64) -> NotifyBody {
            let signed = self.signed(address);
            NotifyBody::new(host, signed, [1; 16], t, &[2; 16], "AAAA".into()).unwrap()
        }
    }

    #[test]
    fn a_request_is_for_its_address_by_its_host_and_fresh() {
        let w = world();
        let address = w.address();
        let body = w.body(&address, &w.host, NOW);
        let (a, r) = body.check(NOW).unwrap();
        assert_eq!((a, r.t), (address.clone(), NOW));
        assert!(body.check(NOW + REQUEST_AGE).is_ok());
        assert!(body.check(NOW + REQUEST_AGE + 1).is_err());
        assert!(body.check(NOW - REQUEST_AHEAD).is_ok());
        assert!(body.check(NOW - REQUEST_AHEAD - 1).is_err());
        // By another host than the address names.
        let other = SigningKey::generate_from_rng(&mut OsRng);
        assert!(w.body(&address, &other, NOW).check(NOW).is_err());
        // With another address of the same device and host.
        let mut later = address.clone();
        later.expires -= 1;
        let swapped = NotifyBody {
            address: w.signed(&later),
            request: body.request.clone(),
        };
        assert!(swapped.check(NOW).is_err());
        // FCM has no environments, and APNs needs one.
        let mut fcm = address.clone();
        (fcm.service, fcm.env) = (Service::Fcm, None);
        assert!(w.body(&fcm, &w.host, NOW).check(NOW).is_ok());
        let odd = AddressBody {
            env: address.env,
            ..fcm
        };
        assert!(w.body(&odd, &w.host, NOW).check(NOW).is_err());
        let odd = AddressBody {
            env: None,
            ..address.clone()
        };
        assert!(w.body(&odd, &w.host, NOW).check(NOW).is_err());
        // An address that is over, or good for longer than one is made for.
        for expires in [NOW, NOW + MAX_AHEAD + 1] {
            let odd = AddressBody {
                expires,
                ..address.clone()
            };
            assert!(w.body(&odd, &w.host, NOW).check(NOW).is_err());
        }
    }

    #[test]
    fn an_address_is_signed_by_the_device_it_names() {
        let w = world();
        let forged = Signed::seal(&w.host, CTX_ADDRESS, &w.address()).unwrap();
        assert!(open_address(&forged).is_err());
        let mut many = w.address();
        let hub = HubRef {
            host: many.host.clone(),
            enrollment: 1,
        };
        many.hubs = vec![hub; MAX_HUBS + 1];
        assert!(open_address(&w.signed(&many)).is_err());
    }

    #[test]
    fn a_token_opens_only_in_an_address_of_its_device() {
        let w = world();
        let address = w.address();
        let secret = w.gateway.to_bytes();
        assert_eq!(open_token(&secret, &address).unwrap(), [9; 32]);
        // Taken over into an address of someone else's.
        let thief = SigningKey::generate_from_rng(&mut OsRng);
        let stolen = AddressBody {
            device: b64(&pub_bytes(thief.verifying_key())),
            ..address
        };
        assert!(open_token(&secret, &stolen).is_err());
    }

    fn content(title: Option<String>) -> Content {
        Content {
            event: b64(&[1; 16]),
            t: NOW,
            enrollment: 1_765_600_000_000,
            s: "claude:6f1e2a3b-0000-4000-8000-000000000000".into(),
            reason: Reason::Undelivered,
            title,
        }
    }

    #[test]
    fn the_longest_content_fits_and_opens_only_as_its_hosts() {
        let w = world();
        let (h, d) = (
            id_of(w.host.verifying_key()),
            id_of(w.device.verifying_key()),
        );
        // A quote takes two bytes in JSON.
        for title in ["\"".repeat(2_000), "あ".repeat(400), "\u{1}".repeat(600)] {
            let said = content(Some(cut_title(&title)));
            let key = box_public(&w.notify);
            let sealed = seal_content(&h, &d, &w.host, &key, &said, &mut OsRng).unwrap();
            let secret = w.notify.to_bytes();
            let open = |key| open_content(&h, &d, key, &secret, &sealed);
            assert_eq!(open(w.host.verifying_key()).unwrap(), said);
            assert!(open(w.device.verifying_key()).is_err());
        }
    }

    #[test]
    fn a_title_is_cut_at_a_character() {
        assert_eq!(cut_title("Fix the tests"), "Fix the tests");
        let cut = cut_title(&"あ".repeat(400));
        assert!(cut.len() <= MAX_TITLE && cut.ends_with("あ…"));
        let exact = "a".repeat(MAX_TITLE);
        assert_eq!(cut_title(&exact), exact);
    }

    #[test]
    fn a_hub_reads_the_request_and_only_it_can_answer() {
        let w = world();
        let hub = [3; 16];
        let body = w.body(&w.address(), &w.host, NOW);
        let key = box_public(&w.hub_box);
        let secret = w.hub_box.to_bytes();
        let (frame, mine) = seal_to_hub(&hub, &key, &body, &mut OsRng).unwrap();
        assert!(open_at_hub(&[4; 16], &secret, &frame).is_err());
        let (read, theirs) = open_at_hub(&hub, &secret, &frame).unwrap();
        assert_eq!(read, body);
        let gone = HubReply {
            outcome: Outcome::Gone,
            retry_after: None,
        };
        let answer = theirs.seal(&gone, &mut OsRng).unwrap();
        // The same frame again: the same key, and another nonce.
        let (_, again) = open_at_hub(&hub, &secret, &frame).unwrap();
        assert_ne!(again.seal(&gone, &mut OsRng).unwrap()[..13], answer[..13]);
        // The answer to another request doesn't open.
        let (_, other) = seal_to_hub(&hub, &key, &body, &mut OsRng).unwrap();
        assert!(other.open(&answer).is_err());
        assert_eq!(mine.open(&answer).unwrap(), gone);
    }

    #[test]
    fn a_broken_frame_is_refused() {
        let secret = SecretKey::generate_from_rng(&mut OsRng).to_bytes();
        for len in [0, 1, 66, 81, 82, 200, MAX_BODY + 1] {
            let mut frame = vec![4; len];
            if let Some(first) = frame.first_mut() {
                *first = MSG_NOTIFY;
            }
            assert!(open_at_hub(&[3; 16], &secret, &frame).is_err(), "{len}");
        }
    }
}
