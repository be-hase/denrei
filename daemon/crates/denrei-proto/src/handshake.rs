//! Channel handshake `denrei-hs/1` and the record layer
//! (docs/spec/06-security.md#channel-handshake, docs/spec/05-protocol.md#records).
//!
//! Sans-IO: the functions take and return whole messages. Each message starts with a type
//! byte, so handshake messages and records can share one frame stream.
//!
//! ```text
//! M1      01 | version(1) | mode(1) | device_id(16) | eD(65) | nD(32)
//! M2      02 | eH(65) | nH(32) | sigH(64)
//! M3      03 | sigD(64)  or, when pairing, macD(32)
//! RECORD  04 | seq(u64 BE) | ack(u64 BE) | AES-256-GCM ciphertext and tag
//! R1      05 | version(1) | device_id(16) | channel_id(16) | nD(32)
//! R2      06 | nH(32) | next_h(u64 BE) | macH(32)
//! R3      07 | next_d(u64 BE) | macD(32)
//! R4      08 | macA(32)
//! ABORT   0f | reason (UTF-8)
//!
//! TH2 = SHA-256("denrei-hs/1" || mode || host_id || device_id || eD || nD || eH || nH)
//! TH3 = SHA-256(TH2 || lowS(sigH))
//! sigH = ECDSA(host, TH2), sigD = ECDSA(device, TH3), macD = HMAC-SHA-256(T, TH3)
//! ECDSA is ECDSA-P256-SHA256 over the 32-byte TH2 or TH3 (hashed again by the signature)
//! lowS(sig) = r || min(s, n - s): a signature verifies in either form, and hashes as one
//! PRK = HKDF-Extract(salt = TH3, ikm = ECDH(eD, eH)); keys expanded with "denrei/1 …" labels
//! nonce = 00000000 || seq, aad = "denrei/1" || channel_id || seq || ack
//!
//! TR2 = SHA-256("denrei-resume/1" || device_id || channel_id || nD || nH || next_h)
//! macH = HMAC(resume, "denrei/1 resume host" || TR2)
//! macD = HMAC(resume, "denrei/1 resume device" || TR2 || next_d)
//! macA = HMAC(resume, "denrei/1 resume done" || TR2 || next_d)
//! ```

use std::collections::VecDeque;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use p256::ecdsa::{SigningKey, VerifyingKey};
use p256::elliptic_curve::Generate;
use p256::{PublicKey, SecretKey};
use rand_core::CryptoRng;
use sha2::Sha256;

use crate::ProtoError;
use crate::ids::{Id, Signer, id_of, low_s, sha256, sign, verify};

pub const VERSION: u8 = 1;
pub const MSG_M1: u8 = 0x01;
pub const MSG_M2: u8 = 0x02;
pub const MSG_M3: u8 = 0x03;
pub const MSG_RECORD: u8 = 0x04;
pub const MSG_R1: u8 = 0x05;
pub const MSG_R2: u8 = 0x06;
pub const MSG_R3: u8 = 0x07;
pub const MSG_R4: u8 = 0x08;
pub const MSG_ABORT: u8 = 0x0f;

/// Record bytes a side keeps unacknowledged before it holds back new application messages
/// (docs/spec/05-protocol.md#records).
pub const WINDOW: usize = 8 * 1024 * 1024;

/// Ack-only records a side may keep beyond [`WINDOW`] before it counts the peer as stalled.
pub const ACK_ALLOWANCE: usize = 64 * 1024;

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
const R1_LEN: usize = 1 + 1 + 16 + 16 + 32;
const R2_LEN: usize = 1 + 32 + 8 + 32;
const R3_LEN: usize = 1 + 8 + 32;
const R4_LEN: usize = 1 + 32;
/// Bytes a record adds to its plaintext.
const RECORD_OVERHEAD: usize = 17 + 16;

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
    pub fn random(rng: &mut impl CryptoRng) -> Self {
        let mut nonce = [0u8; 32];
        rng.fill_bytes(&mut nonce);
        Self {
            secret: SecretKey::generate_from_rng(rng),
            nonce,
        }
    }

    fn public(&self) -> [u8; 65] {
        crate::ids::pub_bytes(&VerifyingKey::from(self.secret.public_key()))
    }
}

/// How the device proves itself in M3.
pub enum DeviceAuth<'a> {
    Key(&'a dyn Signer),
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
        b"denrei-hs/1",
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
    let mut mac = Hmac::<Sha256>::new_from_slice(ticket).expect("any key length");
    mac.update(th3);
    mac.finalize().into_bytes().into()
}

/// Whether `proof` is [`ticket_mac`], in constant time.
fn ticket_mac_ok(ticket: &[u8; 32], th3: &[u8; 32], proof: &[u8]) -> bool {
    let mut mac = Hmac::<Sha256>::new_from_slice(ticket).expect("any key length");
    mac.update(th3);
    mac.verify_slice(proof).is_ok()
}

fn ecdh(secret: &SecretKey, peer: &[u8]) -> Result<[u8; 32], ProtoError> {
    if peer.len() != 65 || peer[0] != 0x04 {
        return Err(ProtoError::Malformed("ephemeral key"));
    }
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
        check_abort(m2)?;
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
        let th3 = sha256(&[&th2, &low_s(sig_h)?]);
        let mut m3 = vec![MSG_M3];
        match (self.mode, auth) {
            (Mode::Device, DeviceAuth::Key(key)) => m3.extend_from_slice(&key.sign_message(&th3)?),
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
        let th3 = sha256(&[&th2, &low_s(&sig_h)?]);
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
                if !ticket_mac_ok(t, &self.th3, proof) {
                    return Err(ProtoError::BadSignature);
                }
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
    /// The records sent and not yet acknowledged, from seq `kept_from` on, and their size.
    kept: VecDeque<Vec<u8>>,
    kept_from: u64,
    kept_bytes: usize,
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
    hk.expand(b"denrei/1 d2h", &mut keys.d2h)
        .expect("valid length");
    hk.expand(b"denrei/1 h2d", &mut keys.h2d)
        .expect("valid length");
    hk.expand(b"denrei/1 channel id", &mut keys.channel_id)
        .expect("valid length");
    hk.expand(b"denrei/1 resume", &mut keys.resume)
        .expect("valid length");
    keys
}

/// Encrypts `msg` under the nonce of `seq`: the ciphertext and its tag.
fn aead_seal(key: &Aes256Gcm, seq: u64, aad: &[u8], msg: &[u8]) -> Result<Vec<u8>, ProtoError> {
    key.encrypt(&Nonce::from(Channel::nonce(seq)), Payload { msg, aad })
        .map_err(|_| ProtoError::Crypto)
}

/// Decrypts `ct` (ciphertext and tag) under the nonce of `seq`.
fn aead_open(key: &Aes256Gcm, seq: u64, aad: &[u8], ct: &[u8]) -> Result<Vec<u8>, ProtoError> {
    key.decrypt(&Nonce::from(Channel::nonce(seq)), Payload { msg: ct, aad })
        .map_err(|_| ProtoError::Crypto)
}

/// The `seq` and `ack` of a record, once its type and length are checked.
fn record_header(record: &[u8]) -> Result<(u64, u64), ProtoError> {
    if record.len() < RECORD_OVERHEAD || record[0] != MSG_RECORD {
        return Err(ProtoError::Malformed("record"));
    }
    if record.len() > RECORD_OVERHEAD + MAX_RECORD_PLAINTEXT {
        return Err(ProtoError::TooLarge);
    }
    Ok((
        u64::from_be_bytes(record[1..9].try_into().expect("8 bytes")),
        u64::from_be_bytes(record[9..17].try_into().expect("8 bytes")),
    ))
}

impl Channel {
    fn derive(role: Role, shared: &[u8; 32], th3: [u8; 32]) -> Self {
        let k = derive_keys(shared, &th3);
        let (send, recv) = match role {
            Role::Device => (k.d2h, k.h2d),
            Role::Host => (k.h2d, k.d2h),
        };
        let (send, recv) = (Aes256Gcm::new(&send.into()), Aes256Gcm::new(&recv.into()));
        Self::with_keys(role, th3, k.channel_id, k.resume, send, recv)
    }

    /// A channel that has sent and received nothing.
    fn with_keys(
        role: Role,
        th3: [u8; 32],
        channel_id: [u8; 16],
        resume: [u8; 32],
        send: Aes256Gcm,
        recv: Aes256Gcm,
    ) -> Self {
        Self {
            role,
            channel_id,
            th3,
            resume,
            send,
            recv,
            send_seq: 0,
            sent_bytes: 0,
            recv_next: 0,
            recv_bytes: 0,
            peer_ack: 0,
            kept: VecDeque::new(),
            kept_from: 0,
            kept_bytes: 0,
        }
    }

    fn nonce(seq: u64) -> [u8; 12] {
        let mut n = [0u8; 12];
        n[4..].copy_from_slice(&seq.to_be_bytes());
        n
    }

    fn aad(&self, seq: u64, ack: u64) -> Vec<u8> {
        [
            b"denrei/1".as_slice(),
            &self.channel_id,
            &seq.to_be_bytes(),
            &ack.to_be_bytes(),
        ]
        .concat()
    }

    /// Whether [`Self::seal`] takes a plaintext of `len` bytes now.
    fn check_seal(&self, len: usize) -> Result<(), ProtoError> {
        if len > MAX_RECORD_PLAINTEXT {
            return Err(ProtoError::TooLarge);
        }
        let limit = if len == 0 {
            WINDOW + ACK_ALLOWANCE
        } else {
            WINDOW
        };
        if self.kept_bytes + len + RECORD_OVERHEAD > limit {
            return Err(ProtoError::Stalled);
        }
        if self.send_seq >= MAX_RECORDS || self.sent_bytes + len as u64 > MAX_KEY_BYTES {
            return Err(ProtoError::Exhausted);
        }
        Ok(())
    }

    /// Encrypts one application message into a record, or an empty one into an ack-only
    /// record. An application message must fit the window ([`Self::fits`]); ack-only records
    /// may go [`ACK_ALLOWANCE`] beyond it, and fail with [`ProtoError::Stalled`] after that.
    pub fn seal(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, ProtoError> {
        self.check_seal(plaintext.len())?;
        let (seq, ack) = (self.send_seq, self.recv_next);
        let aad = self.aad(seq, ack);
        let ct = aead_seal(&self.send, seq, &aad, plaintext)?;
        self.send_seq += 1;
        self.sent_bytes += plaintext.len() as u64;
        let mut out = Vec::with_capacity(17 + ct.len());
        out.push(MSG_RECORD);
        out.extend_from_slice(&seq.to_be_bytes());
        out.extend_from_slice(&ack.to_be_bytes());
        out.extend_from_slice(&ct);
        // Kept until acknowledged, to be sent again byte for byte after a resumption.
        self.kept_bytes += out.len();
        self.kept.push_back(out.clone());
        Ok(out)
    }

    /// Forgets the records below `next`, which the peer has.
    fn release(&mut self, next: u64) {
        while self.kept_from < next {
            let Some(r) = self.kept.pop_front() else {
                break;
            };
            self.kept_bytes -= r.len();
            self.kept_from += 1;
        }
    }

    /// The records to send again on a resumed channel, whose peer expects `next`: those
    /// still kept from `next` on, unchanged (those below it that aren't kept any more were
    /// acknowledged meanwhile). Fails when `next` is above what was sent.
    pub fn resend(&mut self, next: u64) -> Result<Vec<Vec<u8>>, ProtoError> {
        if next > self.send_seq {
            return Err(ProtoError::ResumePoint);
        }
        self.release(next);
        self.peer_ack = self.peer_ack.max(next);
        Ok(self.kept.iter().cloned().collect())
    }

    /// Bytes of the records sent and not yet acknowledged.
    pub fn unacked_bytes(&self) -> usize {
        self.kept_bytes
    }

    /// Whether an application message of `len` bytes fits the window now (and [`Self::seal`]
    /// takes it).
    pub fn fits(&self, len: usize) -> bool {
        len <= MAX_RECORD_PLAINTEXT && self.kept_bytes + len + RECORD_OVERHEAD <= WINDOW
    }

    /// The next seq expected from the peer (the `ack` of the next record sent): every
    /// record below it was received.
    pub fn next_expected(&self) -> u64 {
        self.recv_next
    }

    /// The seq of the next record this side seals.
    pub fn next_seq(&self) -> u64 {
        self.send_seq
    }

    /// Decrypts a record. Returns `None` for a duplicate (already received).
    ///
    /// Only records are accepted: a cleartext abort is a handshake message, and on an
    /// established channel anyone on the path could forge one. Close reasons travel inside
    /// records.
    pub fn open(&mut self, record: &[u8]) -> Result<Option<Vec<u8>>, ProtoError> {
        let (seq, ack) = record_header(record)?;
        if seq < self.recv_next {
            return Ok(None);
        }
        if self.recv_next >= MAX_RECORDS {
            return Err(ProtoError::Exhausted);
        }
        let aad = self.aad(seq, ack);
        let pt = aead_open(&self.recv, seq, &aad, &record[17..])?;
        // Authenticated, and not the next one: a gap. (One that doesn't decrypt is only a
        // record that can't be authenticated.)
        if seq > self.recv_next {
            return Err(ProtoError::OutOfOrder);
        }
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
        self.release(self.peer_ack);
        Ok(Some(pt))
    }

    /// Records the peer has acknowledged (the next seq it expects from us).
    pub fn peer_ack(&self) -> u64 {
        self.peer_ack
    }
}

fn tr2(device_id: &Id, channel_id: &[u8; 16], n_d: &[u8], n_h: &[u8], next_h: u64) -> [u8; 32] {
    sha256(&[
        b"denrei-resume/1",
        device_id,
        channel_id,
        n_d,
        n_h,
        &next_h.to_be_bytes(),
    ])
}

fn resume_mac(key: &[u8; 32], parts: &[&[u8]]) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("any key length");
    for p in parts {
        mac.update(p);
    }
    mac
}

fn resume_tag(key: &[u8; 32], parts: &[&[u8]]) -> [u8; 32] {
    resume_mac(key, parts).finalize().into_bytes().into()
}

/// Whether `tag` is [`resume_tag`], in constant time.
fn resume_tag_ok(key: &[u8; 32], parts: &[&[u8]], tag: &[u8]) -> bool {
    resume_mac(key, parts).verify_slice(tag).is_ok()
}

/// Device side of a channel resumption (docs/spec/06-security.md#channel-resumption), after
/// sending R1.
pub struct DeviceResume {
    device_id: Id,
    n_d: [u8; 32],
}

impl DeviceResume {
    /// Starts resuming `channel` on a new transport. Returns R1.
    pub fn start(channel: &Channel, device_id: Id, n_d: [u8; 32]) -> (Self, Vec<u8>) {
        let mut r1 = Vec::with_capacity(R1_LEN);
        r1.extend_from_slice(&[MSG_R1, VERSION]);
        r1.extend_from_slice(&device_id);
        r1.extend_from_slice(&channel.channel_id);
        r1.extend_from_slice(&n_d);
        (Self { device_id, n_d }, r1)
    }

    /// Checks R2 and returns R3, `next_h` (the seq the host expects next: the records to
    /// send again start there, [`Channel::resend`]) and what to check R4 against. Records go
    /// on the new transport only after R4.
    pub fn finish(
        self,
        channel: &Channel,
        r2: &[u8],
    ) -> Result<(Vec<u8>, u64, ResumeConfirm), ProtoError> {
        check_abort(r2)?;
        if r2.len() != R2_LEN || r2[0] != MSG_R2 {
            return Err(ProtoError::Malformed("r2"));
        }
        let n_h = &r2[1..33];
        let next_h = u64::from_be_bytes(r2[33..41].try_into().expect("8 bytes"));
        let tr2 = tr2(&self.device_id, &channel.channel_id, &self.n_d, n_h, next_h);
        if !resume_tag_ok(
            &channel.resume,
            &[b"denrei/1 resume host", &tr2],
            &r2[41..73],
        ) {
            return Err(ProtoError::BadSignature);
        }
        // Authenticated, but asks for records never sent: the channel can't go on.
        if next_h > channel.send_seq {
            return Err(ProtoError::ResumePoint);
        }
        let next_d = channel.recv_next;
        let mac_d = resume_tag(
            &channel.resume,
            &[b"denrei/1 resume device", &tr2, &next_d.to_be_bytes()],
        );
        let mut r3 = Vec::with_capacity(R3_LEN);
        r3.push(MSG_R3);
        r3.extend_from_slice(&next_d.to_be_bytes());
        r3.extend_from_slice(&mac_d);
        Ok((r3, next_h, ResumeConfirm { tr2, next_d }))
    }
}

/// What the device checks the host's R4 against.
pub struct ResumeConfirm {
    tr2: [u8; 32],
    next_d: u64,
}

impl ResumeConfirm {
    /// Checks R4: the host moved the channel to this transport.
    pub fn check(&self, channel: &Channel, r4: &[u8]) -> Result<(), ProtoError> {
        check_abort(r4)?;
        if r4.len() != R4_LEN || r4[0] != MSG_R4 {
            return Err(ProtoError::Malformed("r4"));
        }
        let parts: &[&[u8]] = &[
            b"denrei/1 resume done",
            &self.tr2,
            &self.next_d.to_be_bytes(),
        ];
        if !resume_tag_ok(&channel.resume, parts, &r4[1..]) {
            return Err(ProtoError::BadSignature);
        }
        Ok(())
    }
}

/// Host side of a channel resumption, after sending R2.
pub struct HostResume {
    tr2: [u8; 32],
}

impl HostResume {
    /// Peeks at R1: the device and the channel it names.
    pub fn peek(r1: &[u8]) -> Result<(Id, [u8; 16]), ProtoError> {
        if r1.len() != R1_LEN || r1[0] != MSG_R1 {
            return Err(ProtoError::Malformed("r1"));
        }
        if r1[1] != VERSION {
            return Err(ProtoError::Version(r1[1]));
        }
        Ok((
            r1[2..18].try_into().expect("16 bytes"),
            r1[18..34].try_into().expect("16 bytes"),
        ))
    }

    /// Answers R1 for `channel` (the one R1 names) with R2, with a fresh `n_h`. The caller
    /// must have found `channel` among the device channels it keeps, made by the device R1
    /// names: this checks only the channel id. It checks again, with the device's current
    /// enrollment, before it moves the channel (docs/spec/06-security.md#channel-resumption).
    pub fn respond(
        channel: &Channel,
        r1: &[u8],
        n_h: [u8; 32],
    ) -> Result<(Self, Vec<u8>), ProtoError> {
        let (device_id, channel_id) = Self::peek(r1)?;
        if channel_id != channel.channel_id {
            return Err(ProtoError::Malformed("r1 channel"));
        }
        let next_h = channel.recv_next;
        let tr2 = tr2(&device_id, &channel_id, &r1[34..66], &n_h, next_h);
        let mac_h = resume_tag(&channel.resume, &[b"denrei/1 resume host", &tr2]);
        let mut r2 = Vec::with_capacity(R2_LEN);
        r2.push(MSG_R2);
        r2.extend_from_slice(&n_h);
        r2.extend_from_slice(&next_h.to_be_bytes());
        r2.extend_from_slice(&mac_h);
        Ok((Self { tr2 }, r2))
    }

    /// Checks R3 (in constant time) and returns `next_d`, the seq the device expects next
    /// (the records to send again start there, [`Channel::resend`]), and R4, to send once
    /// the channel has moved to this transport.
    pub fn finish(self, channel: &Channel, r3: &[u8]) -> Result<(u64, Vec<u8>), ProtoError> {
        if r3.len() != R3_LEN || r3[0] != MSG_R3 {
            return Err(ProtoError::Malformed("r3"));
        }
        let next_d = &r3[1..9];
        let parts: &[&[u8]] = &[b"denrei/1 resume device", &self.tr2, next_d];
        if !resume_tag_ok(&channel.resume, parts, &r3[9..41]) {
            return Err(ProtoError::BadSignature);
        }
        let next = u64::from_be_bytes(next_d.try_into().expect("8 bytes"));
        if next > channel.send_seq {
            return Err(ProtoError::ResumePoint);
        }
        let mac_a = resume_tag(
            &channel.resume,
            &[b"denrei/1 resume done", &self.tr2, next_d],
        );
        let mut r4 = Vec::with_capacity(R4_LEN);
        r4.push(MSG_R4);
        r4.extend_from_slice(&mac_a);
        Ok((next, r4))
    }
}

/// Fails with the reason if `msg` is an abort, which may take the place of `m2`, `r2` and `r4`.
fn check_abort(msg: &[u8]) -> Result<(), ProtoError> {
    match msg.split_first() {
        Some((&MSG_ABORT, reason)) => Err(ProtoError::Aborted(
            String::from_utf8_lossy(reason).into_owned(),
        )),
        _ => Ok(()),
    }
}

pub fn abort(reason: &str) -> Vec<u8> {
    let mut out = vec![MSG_ABORT];
    out.extend_from_slice(reason.as_bytes());
    out
}

/// Proof that the pairing device holds its new signing key, bound to the pairing channel.
pub fn pairing_proof(device_key: &dyn Signer, th3: &[u8; 32]) -> Result<[u8; 64], ProtoError> {
    device_key.sign_message(&[b"denrei-pair/1".as_slice(), th3].concat())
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
    verify(
        device_key,
        &[b"denrei-pair/1".as_slice(), th3].concat(),
        sig,
    )
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::OsRng;
    use p256::elliptic_curve::Generate;

    fn pair() -> (SigningKey, SigningKey) {
        (
            SigningKey::generate_from_rng(&mut OsRng),
            SigningKey::generate_from_rng(&mut OsRng),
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
        let other = SigningKey::generate_from_rng(&mut OsRng);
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

    fn channels() -> (Channel, Channel, Id) {
        let (host, device) = pair();
        let device_id = id_of(device.verifying_key());
        let (d, m1) = DeviceHandshake::start(
            Mode::Device,
            *host.verifying_key(),
            device_id,
            Ephemeral::random(&mut OsRng),
        );
        let (h, m2) = HostHandshake::respond(&host, &m1, Ephemeral::random(&mut OsRng)).unwrap();
        let (m3, dc) = d.finish(&m2, DeviceAuth::Key(&device)).unwrap();
        let hc = h
            .finish(&m3, HostCheck::Key(device.verifying_key()))
            .unwrap();
        (dc, hc, device_id)
    }

    fn resume(dc: &Channel, hc: &Channel, device_id: Id) -> (u64, u64) {
        let (d, r1) = DeviceResume::start(dc, device_id, [1; 32]);
        assert_eq!(HostResume::peek(&r1).unwrap(), (device_id, hc.channel_id));
        let (h, r2) = HostResume::respond(hc, &r1, [2; 32]).unwrap();
        let (r3, next_h, confirm) = d.finish(dc, &r2).unwrap();
        let (next_d, r4) = h.finish(hc, &r3).unwrap();
        confirm.check(dc, &r4).unwrap();
        (next_h, next_d)
    }

    #[test]
    fn a_channel_resumes_and_sends_again_what_was_lost() {
        let (mut dc, mut hc, device_id) = channels();
        let d0 = dc.seal(b"d0").unwrap();
        let d1 = dc.seal(b"d1").unwrap();
        let h0 = hc.seal(b"h0").unwrap();
        let _h1 = hc.seal(b"h1").unwrap();
        assert_eq!(hc.open(&d0).unwrap().unwrap(), b"d0");
        assert_eq!(dc.open(&h0).unwrap().unwrap(), b"h0");
        // d1 and h1 are lost with the transport.
        assert_eq!(
            (dc.unacked_bytes() > 0, hc.unacked_bytes() > 0),
            (true, true)
        );
        let (next_h, next_d) = resume(&dc, &hc, device_id);
        assert_eq!((next_h, next_d), (1, 1));
        let again_d = dc.resend(next_h).unwrap();
        assert_eq!(again_d, vec![d1.clone()], "byte for byte");
        let again_h = hc.resend(next_d).unwrap();
        assert_eq!(again_h.len(), 1);
        assert_eq!(hc.open(&again_d[0]).unwrap().unwrap(), b"d1");
        assert_eq!(dc.open(&again_h[0]).unwrap().unwrap(), b"h1");
        // A copy that still comes on the old transport is a duplicate.
        assert_eq!(hc.open(&d1).unwrap(), None);
        // A gap is an error (it closes the transport).
        let _skipped = dc.seal(b"d2").unwrap();
        let d3 = dc.seal(b"d3").unwrap();
        assert!(matches!(hc.open(&d3), Err(ProtoError::OutOfOrder)));
        assert!(hc.open(&d3).unwrap_err().closes_transport());
        // A gap that can't be authenticated is only a bad record.
        let mut forged = d3.clone();
        let last = forged.len() - 1;
        forged[last] ^= 1;
        assert!(matches!(hc.open(&forged), Err(ProtoError::Crypto)));
        // What was acknowledged is forgotten; asking from below it gets what is kept.
        assert_eq!(hc.next_expected(), 2);
        let ack = hc.seal(b"").unwrap();
        dc.open(&ack).unwrap();
        assert_eq!(dc.resend(1).unwrap().len(), 2);
        assert!(dc.resend(dc.next_seq() + 1).is_err());
        assert_eq!(dc.resend(2).unwrap().len(), 2);
    }

    #[test]
    fn the_window_holds_back_messages_but_not_acks() {
        let (mut dc, _hc, _) = channels();
        let big = vec![0u8; MAX_RECORD_PLAINTEXT];
        while dc.fits(big.len()) {
            dc.seal(&big).unwrap();
        }
        assert!(dc.unacked_bytes() <= WINDOW);
        assert!(matches!(dc.seal(&big), Err(ProtoError::Stalled)));
        assert!(!dc.fits(MAX_RECORD_PLAINTEXT + 1) && !dc.fits(usize::MAX));
        let mut acks = 0;
        while dc.seal(b"").is_ok() {
            acks += 1;
        }
        assert!(acks > 0 && dc.unacked_bytes() <= WINDOW + ACK_ALLOWANCE);
    }

    #[test]
    fn a_resumption_needs_the_channel_secret() {
        let (dc, hc, device_id) = channels();
        let (other, _, other_id) = channels();
        // Not this channel.
        let (_, r1) = DeviceResume::start(&other, other_id, [1; 32]);
        assert!(HostResume::respond(&hc, &r1, [2; 32]).is_err());
        // The right channel id, without its secret.
        let mut forged = Channel::derive(Role::Device, &[7; 32], [8; 32]);
        forged.channel_id = dc.channel_id;
        let (d, r1) = DeviceResume::start(&forged, device_id, [1; 32]);
        let (h, r2) = HostResume::respond(&hc, &r1, [2; 32]).unwrap();
        assert!(matches!(
            d.finish(&forged, &r2),
            Err(ProtoError::BadSignature)
        ));
        let (d, _) = DeviceResume::start(&dc, device_id, [1; 32]);
        let (r3, _, _) = d.finish(&dc, &r2).unwrap();
        assert!(h.finish(&forged, &r3).is_err());
        // An R3 from an earlier resumption doesn't answer a new challenge.
        let (d, r1) = DeviceResume::start(&dc, device_id, [1; 32]);
        let (_, r2) = HostResume::respond(&hc, &r1, [2; 32]).unwrap();
        let (old_r3, _, _) = d.finish(&dc, &r2).unwrap();
        let (h, _) = HostResume::respond(&hc, &r1, [3; 32]).unwrap();
        assert!(matches!(
            h.finish(&hc, &old_r3),
            Err(ProtoError::BadSignature)
        ));
        // A changed next_d is caught.
        let (d, r1) = DeviceResume::start(&dc, device_id, [4; 32]);
        let (h, r2) = HostResume::respond(&hc, &r1, [5; 32]).unwrap();
        let (mut r3, _, confirm) = d.finish(&dc, &r2).unwrap();
        r3[8] ^= 1;
        assert!(h.finish(&hc, &r3).is_err());
        // R4 is checked too: one for another resumption, or a changed one, is refused.
        let (d, r1) = DeviceResume::start(&dc, device_id, [6; 32]);
        let (h, r2) = HostResume::respond(&hc, &r1, [7; 32]).unwrap();
        let (r3, _, this) = d.finish(&dc, &r2).unwrap();
        let (_, mut r4) = h.finish(&hc, &r3).unwrap();
        assert!(matches!(
            confirm.check(&dc, &r4),
            Err(ProtoError::BadSignature)
        ));
        this.check(&dc, &r4).unwrap();
        r4[1] ^= 1;
        assert!(this.check(&dc, &r4).is_err());
        assert!(matches!(
            this.check(&dc, &abort("gone")),
            Err(ProtoError::Aborted(_))
        ));
        // A resumption point beyond what was sent is authenticated, and ends the channel.
        let mut ahead = Channel::derive(Role::Host, &[0; 32], [0; 32]);
        ahead.channel_id = hc.channel_id;
        ahead.resume = hc.resume;
        ahead.recv_next = dc.next_seq() + 1;
        let (d, r1) = DeviceResume::start(&dc, device_id, [8; 32]);
        let (_, r2) = HostResume::respond(&ahead, &r1, [9; 32]).unwrap();
        assert!(matches!(d.finish(&dc, &r2), Err(ProtoError::ResumePoint)));
        assert!(matches!(
            DeviceResume::start(&dc, device_id, [1; 32])
                .0
                .finish(&dc, &abort("unknown channel")),
            Err(ProtoError::Aborted(_))
        ));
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
        let proof = pairing_proof(&device, &dc.th3).unwrap();
        verify_pairing_proof(&device_id, device.verifying_key(), &hc.th3, &proof).unwrap();
        let other = SigningKey::generate_from_rng(&mut OsRng);
        let proof = pairing_proof(&other, &dc.th3).unwrap();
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
