//! Channel handshake `rca-hs/1` and the record layer (docs/spec/06-security.md#channel-handshake,
//! docs/spec/05-protocol.md#records).
//!
//! Sans-IO: the functions take and return whole messages. Each message starts with a type
//! byte, so handshake messages and records can share one frame stream.
//!
//! ```text
//! M1      01 | version(1) | mode(1) | device_id(16) | eD(65) | nD(32)
//! M2      02 | eH(65) | nH(32) | sigH(64)
//! M3      03 | sigD(64)  or, when pairing, macD(32)
//! RECORD  04 | seq(u64 BE) | ack(u64 BE) | AES-256-GCM ciphertext and tag
//! ABORT   0f | reason (UTF-8)
//!
//! TH2 = SHA-256("rca-hs/1" || mode || host_id || device_id || eD || nD || eH || nH)
//! TH3 = SHA-256(TH2 || sigH)
//! sigH = ECDSA(host, TH2), sigD = ECDSA(device, TH3), macD = HMAC-SHA-256(T, TH3)
//! PRK = HKDF-Extract(salt = TH3, ikm = ECDH(eD, eH)); keys expanded with "rca/1 …" labels
//! nonce = 00000000 || seq, aad = "rca/1" || channel_id || seq || ack
//! ```

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use p256::ecdsa::{SigningKey, VerifyingKey};
use p256::{PublicKey, SecretKey};
use rand_core::{CryptoRng, RngCore};
use sha2::Sha256;

use crate::ProtoError;
use crate::ids::{Id, id_of, sha256, sign, verify};

pub const VERSION: u8 = 1;
pub const MSG_M1: u8 = 0x01;
pub const MSG_M2: u8 = 0x02;
pub const MSG_M3: u8 = 0x03;
pub const MSG_RECORD: u8 = 0x04;
pub const MSG_ABORT: u8 = 0x0f;

/// Largest plaintext of one record.
pub const MAX_RECORD_PLAINTEXT: usize = 256 * 1024;

/// Records per direction before the channel must be replaced by a new handshake. Keeps the
/// nonce counter far from wrapping.
pub const MAX_RECORDS: u64 = 1 << 32;

/// Plaintext bytes per direction under one key: 2^36 bytes (64 GiB) is 2^32 AES blocks,
/// which keeps the confidentiality bound of AES-GCM around 2^-64 per key (compare TLS 1.3's
/// limit of 2^24.5 full records, about 2^38.5 bytes, for 2^-60).
pub const MAX_KEY_BYTES: u64 = 1 << 36;

const M1_LEN: usize = 1 + 1 + 1 + 16 + 65 + 32;
const M2_LEN: usize = 1 + 65 + 32 + 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// A paired device, authenticated by its signing key.
    Device = 0,
    /// A new device, authenticated by the pairing ticket.
    Pairing = 1,
}

impl Mode {
    fn from_u8(b: u8) -> Result<Self, ProtoError> {
        match b {
            0 => Ok(Self::Device),
            1 => Ok(Self::Pairing),
            _ => Err(ProtoError::Malformed("mode")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Device,
    Host,
}

/// Ephemeral key and nonce for one handshake. Random in use; fixed in test vectors.
pub struct Ephemeral {
    pub secret: SecretKey,
    pub nonce: [u8; 32],
}

impl Ephemeral {
    pub fn random(rng: &mut (impl RngCore + CryptoRng)) -> Self {
        let mut nonce = [0u8; 32];
        rng.fill_bytes(&mut nonce);
        Self {
            secret: SecretKey::random(rng),
            nonce,
        }
    }

    fn public(&self) -> [u8; 65] {
        crate::ids::pub_bytes(&VerifyingKey::from(self.secret.public_key()))
    }
}

/// How the device proves itself in M3.
pub enum DeviceAuth<'a> {
    Key(&'a SigningKey),
    Ticket(&'a [u8; 32]),
}

/// How the host checks M3.
pub enum HostCheck<'a> {
    Key(&'a VerifyingKey),
    Ticket(&'a [u8; 32]),
}

fn th2(
    mode: Mode,
    host_id: &Id,
    device_id: &Id,
    e_d: &[u8],
    n_d: &[u8],
    e_h: &[u8],
    n_h: &[u8],
) -> [u8; 32] {
    sha256(&[
        b"rca-hs/1",
        &[mode as u8],
        host_id,
        device_id,
        e_d,
        n_d,
        e_h,
        n_h,
    ])
}

fn ticket_mac(ticket: &[u8; 32], th3: &[u8; 32]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(ticket).expect("any key length");
    mac.update(th3);
    mac.finalize().into_bytes().into()
}

fn ecdh(secret: &SecretKey, peer: &[u8]) -> Result<[u8; 32], ProtoError> {
    let peer =
        PublicKey::from_sec1_bytes(peer).map_err(|_| ProtoError::Malformed("ephemeral key"))?;
    let shared = p256::ecdh::diffie_hellman(secret.to_nonzero_scalar(), peer.as_affine());
    Ok((*shared.raw_secret_bytes()).into())
}

/// Device side, after sending M1.
pub struct DeviceHandshake {
    mode: Mode,
    host_id: Id,
    host_key: VerifyingKey,
    device_id: Id,
    eph: Ephemeral,
}

impl DeviceHandshake {
    /// Starts a handshake with a host whose key is pinned. Returns M1.
    pub fn start(
        mode: Mode,
        host_key: VerifyingKey,
        device_id: Id,
        eph: Ephemeral,
    ) -> (Self, Vec<u8>) {
        let host_id = id_of(&host_key);
        let mut m1 = Vec::with_capacity(M1_LEN);
        m1.extend_from_slice(&[MSG_M1, VERSION, mode as u8]);
        m1.extend_from_slice(&device_id);
        m1.extend_from_slice(&eph.public());
        m1.extend_from_slice(&eph.nonce);
        (
            Self {
                mode,
                host_id,
                host_key,
                device_id,
                eph,
            },
            m1,
        )
    }

    /// Checks M2 and returns M3 and the channel.
    pub fn finish(self, m2: &[u8], auth: DeviceAuth<'_>) -> Result<(Vec<u8>, Channel), ProtoError> {
        if m2.first() == Some(&MSG_ABORT) {
            return Err(ProtoError::Aborted(
                String::from_utf8_lossy(&m2[1..]).into_owned(),
            ));
        }
        if m2.len() != M2_LEN || m2[0] != MSG_M2 {
            return Err(ProtoError::Malformed("m2"));
        }
        let (e_h, n_h, sig_h) = (&m2[1..66], &m2[66..98], &m2[98..162]);
        let e_d = self.eph.public();
        let th2 = th2(
            self.mode,
            &self.host_id,
            &self.device_id,
            &e_d,
            &self.eph.nonce,
            e_h,
            n_h,
        );
        verify(&self.host_key, &th2, sig_h)?;
        let th3 = sha256(&[&th2, sig_h]);
        let mut m3 = vec![MSG_M3];
        match (self.mode, auth) {
            (Mode::Device, DeviceAuth::Key(key)) => m3.extend_from_slice(&sign(key, &th3)),
            (Mode::Pairing, DeviceAuth::Ticket(t)) => m3.extend_from_slice(&ticket_mac(t, &th3)),
            _ => return Err(ProtoError::Malformed("auth does not match mode")),
        }
        let shared = ecdh(&self.eph.secret, e_h)?;
        Ok((m3, Channel::derive(Role::Device, &shared, th3)))
    }
}

/// Host side, after sending M2.
pub struct HostHandshake {
    pub mode: Mode,
    pub device_id: Id,
    th3: [u8; 32],
    shared: [u8; 32],
}

impl HostHandshake {
    /// Peeks at M1 without answering it: the mode and the claimed device id.
    pub fn peek(m1: &[u8]) -> Result<(Mode, Id), ProtoError> {
        if m1.len() != M1_LEN || m1[0] != MSG_M1 {
            return Err(ProtoError::Malformed("m1"));
        }
        if m1[1] != VERSION {
            return Err(ProtoError::Version(m1[1]));
        }
        let mode = Mode::from_u8(m1[2])?;
        Ok((mode, m1[3..19].try_into().expect("16 bytes")))
    }

    /// Answers M1 with M2.
    pub fn respond(
        host_key: &SigningKey,
        m1: &[u8],
        eph: Ephemeral,
    ) -> Result<(Self, Vec<u8>), ProtoError> {
        let (mode, device_id) = Self::peek(m1)?;
        let (e_d, n_d) = (&m1[19..84], &m1[84..116]);
        let host_id = id_of(host_key.verifying_key());
        let e_h = eph.public();
        let th2 = th2(mode, &host_id, &device_id, e_d, n_d, &e_h, &eph.nonce);
        let sig_h = sign(host_key, &th2);
        let th3 = sha256(&[&th2, &sig_h]);
        let shared = ecdh(&eph.secret, e_d)?;
        let mut m2 = Vec::with_capacity(M2_LEN);
        m2.push(MSG_M2);
        m2.extend_from_slice(&e_h);
        m2.extend_from_slice(&eph.nonce);
        m2.extend_from_slice(&sig_h);
        Ok((
            Self {
                mode,
                device_id,
                th3,
                shared,
            },
            m2,
        ))
    }

    /// Checks M3 and returns the channel.
    pub fn finish(self, m3: &[u8], check: HostCheck<'_>) -> Result<Channel, ProtoError> {
        if m3.first() != Some(&MSG_M3) {
            return Err(ProtoError::Malformed("m3"));
        }
        let proof = &m3[1..];
        match (self.mode, check) {
            (Mode::Device, HostCheck::Key(key)) => {
                if id_of(key) != self.device_id {
                    return Err(ProtoError::BadSignature);
                }
                verify(key, &self.th3, proof)?;
            }
            (Mode::Pairing, HostCheck::Ticket(t)) => {
                let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(t).expect("any key length");
                mac.update(&self.th3);
                mac.verify_slice(proof)
                    .map_err(|_| ProtoError::BadSignature)?;
            }
            _ => return Err(ProtoError::Malformed("check does not match mode")),
        }
        Ok(Channel::derive(Role::Host, &self.shared, self.th3))
    }
}

/// An established channel: keys and record sequence numbers.
pub struct Channel {
    pub role: Role,
    pub channel_id: [u8; 16],
    /// Transcript hash, for the pairing fingerprint and proof of possession.
    pub th3: [u8; 32],
    /// Secret for channel resumption (kept in memory only).
    pub resume: [u8; 32],
    send: Aes256Gcm,
    recv: Aes256Gcm,
    send_seq: u64,
    sent_bytes: u64,
    recv_next: u64,
    recv_bytes: u64,
    peer_ack: u64,
}

pub struct ChannelKeys {
    pub d2h: [u8; 32],
    pub h2d: [u8; 32],
    pub channel_id: [u8; 16],
    pub resume: [u8; 32],
}

pub fn derive_keys(shared: &[u8; 32], th3: &[u8; 32]) -> ChannelKeys {
    let hk = Hkdf::<Sha256>::new(Some(th3), shared);
    let mut keys = ChannelKeys {
        d2h: [0; 32],
        h2d: [0; 32],
        channel_id: [0; 16],
        resume: [0; 32],
    };
    hk.expand(b"rca/1 d2h", &mut keys.d2h)
        .expect("valid length");
    hk.expand(b"rca/1 h2d", &mut keys.h2d)
        .expect("valid length");
    hk.expand(b"rca/1 channel id", &mut keys.channel_id)
        .expect("valid length");
    hk.expand(b"rca/1 resume", &mut keys.resume)
        .expect("valid length");
    keys
}

impl Channel {
    fn derive(role: Role, shared: &[u8; 32], th3: [u8; 32]) -> Self {
        let k = derive_keys(shared, &th3);
        let (send, recv) = match role {
            Role::Device => (k.d2h, k.h2d),
            Role::Host => (k.h2d, k.d2h),
        };
        Self {
            role,
            channel_id: k.channel_id,
            th3,
            resume: k.resume,
            send: Aes256Gcm::new(&send.into()),
            recv: Aes256Gcm::new(&recv.into()),
            send_seq: 0,
            sent_bytes: 0,
            recv_next: 0,
            recv_bytes: 0,
            peer_ack: 0,
        }
    }

    fn nonce(seq: u64) -> [u8; 12] {
        let mut n = [0u8; 12];
        n[4..].copy_from_slice(&seq.to_be_bytes());
        n
    }

    fn aad(&self, seq: u64, ack: u64) -> Vec<u8> {
        [
            b"rca/1".as_slice(),
            &self.channel_id,
            &seq.to_be_bytes(),
            &ack.to_be_bytes(),
        ]
        .concat()
    }

    /// Encrypts one application message into a record.
    pub fn seal(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, ProtoError> {
        if plaintext.len() > MAX_RECORD_PLAINTEXT {
            return Err(ProtoError::TooLarge);
        }
        if self.send_seq >= MAX_RECORDS || self.sent_bytes + plaintext.len() as u64 > MAX_KEY_BYTES
        {
            return Err(ProtoError::Exhausted);
        }
        let (seq, ack) = (self.send_seq, self.recv_next);
        let aad = self.aad(seq, ack);
        let ct = self
            .send
            .encrypt(
                Nonce::from_slice(&Self::nonce(seq)),
                Payload {
                    msg: plaintext,
                    aad: &aad,
                },
            )
            .map_err(|_| ProtoError::Crypto)?;
        self.send_seq += 1;
        self.sent_bytes += plaintext.len() as u64;
        let mut out = Vec::with_capacity(17 + ct.len());
        out.push(MSG_RECORD);
        out.extend_from_slice(&seq.to_be_bytes());
        out.extend_from_slice(&ack.to_be_bytes());
        out.extend_from_slice(&ct);
        Ok(out)
    }

    /// Decrypts a record. Returns `None` for a duplicate (already received).
    ///
    /// Only records are accepted: a cleartext abort is a handshake message, and on an
    /// established channel anyone on the path could forge one. Close reasons travel inside
    /// records.
    pub fn open(&mut self, record: &[u8]) -> Result<Option<Vec<u8>>, ProtoError> {
        if record.len() < 17 + 16 || record[0] != MSG_RECORD {
            return Err(ProtoError::Malformed("record"));
        }
        if record.len() > 17 + MAX_RECORD_PLAINTEXT + 16 {
            return Err(ProtoError::TooLarge);
        }
        let seq = u64::from_be_bytes(record[1..9].try_into().expect("8 bytes"));
        let ack = u64::from_be_bytes(record[9..17].try_into().expect("8 bytes"));
        if seq < self.recv_next {
            return Ok(None);
        }
        if seq > self.recv_next {
            return Err(ProtoError::OutOfOrder);
        }
        if self.recv_next >= MAX_RECORDS {
            return Err(ProtoError::Exhausted);
        }
        let aad = self.aad(seq, ack);
        let pt = self
            .recv
            .decrypt(
                Nonce::from_slice(&Self::nonce(seq)),
                Payload {
                    msg: &record[17..],
                    aad: &aad,
                },
            )
            .map_err(|_| ProtoError::Crypto)?;
        // `ack` is the next seq the peer expects from us: it can't exceed what we sent.
        if ack > self.send_seq {
            return Err(ProtoError::Malformed("ack"));
        }
        if self.recv_bytes + pt.len() as u64 > MAX_KEY_BYTES {
            return Err(ProtoError::Exhausted);
        }
        self.recv_bytes += pt.len() as u64;
        self.recv_next += 1;
        self.peer_ack = self.peer_ack.max(ack);
        Ok(Some(pt))
    }

    /// Records the peer has acknowledged (the next seq it expects from us).
    pub fn peer_ack(&self) -> u64 {
        self.peer_ack
    }
}

pub fn abort(reason: &str) -> Vec<u8> {
    let mut out = vec![MSG_ABORT];
    out.extend_from_slice(reason.as_bytes());
    out
}

/// Proof that the pairing device holds its new signing key, bound to the pairing channel.
pub fn pairing_proof(device_key: &SigningKey, th3: &[u8; 32]) -> [u8; 64] {
    sign(device_key, &[b"rca-pair/1".as_slice(), th3].concat())
}

/// Checks the proof, and that the key is the one behind the device id the handshake used.
pub fn verify_pairing_proof(
    device_id: &Id,
    device_key: &VerifyingKey,
    th3: &[u8; 32],
    sig: &[u8],
) -> Result<(), ProtoError> {
    if id_of(device_key) != *device_id {
        return Err(ProtoError::BadSignature);
    }
    verify(device_key, &[b"rca-pair/1".as_slice(), th3].concat(), sig)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand_core::OsRng;

    fn pair() -> (SigningKey, SigningKey) {
        (
            SigningKey::random(&mut OsRng),
            SigningKey::random(&mut OsRng),
        )
    }

    #[test]
    fn device_handshake_and_records() {
        let (host, device) = pair();
        let device_id = id_of(device.verifying_key());
        let (d, m1) = DeviceHandshake::start(
            Mode::Device,
            *host.verifying_key(),
            device_id,
            Ephemeral::random(&mut OsRng),
        );
        assert_eq!(HostHandshake::peek(&m1).unwrap(), (Mode::Device, device_id));
        let (h, m2) = HostHandshake::respond(&host, &m1, Ephemeral::random(&mut OsRng)).unwrap();
        let (m3, mut dc) = d.finish(&m2, DeviceAuth::Key(&device)).unwrap();
        let mut hc = h
            .finish(&m3, HostCheck::Key(device.verifying_key()))
            .unwrap();
        assert_eq!(dc.channel_id, hc.channel_id);
        assert_eq!(dc.th3, hc.th3);

        let r0 = dc.seal(b"hello").unwrap();
        let r1 = dc.seal(b"world").unwrap();
        assert_eq!(hc.open(&r0).unwrap().unwrap(), b"hello");
        assert_eq!(hc.open(&r0).unwrap(), None, "duplicate dropped");
        assert_eq!(hc.open(&r1).unwrap().unwrap(), b"world");
        let back = hc.seal(b"ok").unwrap();
        assert_eq!(dc.open(&back).unwrap().unwrap(), b"ok");
        assert_eq!(dc.peer_ack(), 2);

        let mut bad = dc.seal(b"x").unwrap();
        *bad.last_mut().unwrap() ^= 1;
        assert!(hc.open(&bad).is_err());
        assert!(matches!(
            dc.open(&abort("forged")),
            Err(ProtoError::Malformed(_))
        ));
    }

    #[test]
    fn rejects_acks_beyond_what_was_sent() {
        let (host, device) = pair();
        let device_id = id_of(device.verifying_key());
        let (d, m1) = DeviceHandshake::start(
            Mode::Device,
            *host.verifying_key(),
            device_id,
            Ephemeral::random(&mut OsRng),
        );
        let (h, m2) = HostHandshake::respond(&host, &m1, Ephemeral::random(&mut OsRng)).unwrap();
        let (m3, mut dc) = d.finish(&m2, DeviceAuth::Key(&device)).unwrap();
        let mut hc = h
            .finish(&m3, HostCheck::Key(device.verifying_key()))
            .unwrap();
        // The host claims to have received a record the device never sent.
        hc.recv_next = 1;
        let r = hc.seal(b"x").unwrap();
        assert!(matches!(dc.open(&r), Err(ProtoError::Malformed("ack"))));
        let mut big = r.clone();
        big.resize(17 + MAX_RECORD_PLAINTEXT + 17, 0);
        assert!(matches!(dc.open(&big), Err(ProtoError::TooLarge)));
    }

    #[test]
    fn wrong_keys_fail() {
        let (host, device) = pair();
        let other = SigningKey::random(&mut OsRng);
        let device_id = id_of(device.verifying_key());
        // The device pinned a different host key.
        let (d, m1) = DeviceHandshake::start(
            Mode::Device,
            *other.verifying_key(),
            device_id,
            Ephemeral::random(&mut OsRng),
        );
        let (_, m2) = HostHandshake::respond(&host, &m1, Ephemeral::random(&mut OsRng)).unwrap();
        assert!(matches!(
            d.finish(&m2, DeviceAuth::Key(&device)),
            Err(ProtoError::BadSignature)
        ));
        // The device signs with a key the host doesn't have.
        let (d, m1) = DeviceHandshake::start(
            Mode::Device,
            *host.verifying_key(),
            device_id,
            Ephemeral::random(&mut OsRng),
        );
        let (h, m2) = HostHandshake::respond(&host, &m1, Ephemeral::random(&mut OsRng)).unwrap();
        let (m3, _) = d.finish(&m2, DeviceAuth::Key(&other)).unwrap();
        assert!(
            h.finish(&m3, HostCheck::Key(device.verifying_key()))
                .is_err()
        );
    }

    #[test]
    fn pairing_with_ticket() {
        let (host, device) = pair();
        let ticket = [9u8; 32];
        let device_id = id_of(device.verifying_key());
        let (d, m1) = DeviceHandshake::start(
            Mode::Pairing,
            *host.verifying_key(),
            device_id,
            Ephemeral::random(&mut OsRng),
        );
        let (h, m2) = HostHandshake::respond(&host, &m1, Ephemeral::random(&mut OsRng)).unwrap();
        let (m3, dc) = d.finish(&m2, DeviceAuth::Ticket(&ticket)).unwrap();
        let hc = h.finish(&m3, HostCheck::Ticket(&ticket)).unwrap();
        let proof = pairing_proof(&device, &dc.th3);
        verify_pairing_proof(&device_id, device.verifying_key(), &hc.th3, &proof).unwrap();
        let other = SigningKey::random(&mut OsRng);
        let proof = pairing_proof(&other, &dc.th3);
        assert!(verify_pairing_proof(&device_id, other.verifying_key(), &hc.th3, &proof).is_err());

        let (d, m1) = DeviceHandshake::start(
            Mode::Pairing,
            *host.verifying_key(),
            device_id,
            Ephemeral::random(&mut OsRng),
        );
        let (h, m2) = HostHandshake::respond(&host, &m1, Ephemeral::random(&mut OsRng)).unwrap();
        let (m3, _) = d.finish(&m2, DeviceAuth::Ticket(&[1u8; 32])).unwrap();
        assert!(h.finish(&m3, HostCheck::Ticket(&ticket)).is_err());
    }
}
