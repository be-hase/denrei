//! Kani proofs of the handshake and resumption messages and of a channel's records
//! (docs/model/kani.md). The cryptography is stubbed: a check says yes or no as Kani likes,
//! and what it makes is arbitrary bytes of the right length.

use super::*;

/// `N` arbitrary bytes, of which the input is a prefix of any length.
fn any_input<const N: usize>(bytes: &[u8; N]) -> &[u8] {
    let len: usize = kani::any();
    kani::assume(len <= N);
    &bytes[..len]
}

/// A value whose bytes are all zero, for types the stubs never look into.
///
/// SAFETY of the uses: a round key schedule, a field element and a scalar are plain
/// integers, and all zeros is a value of each.
fn unused<T>() -> T {
    unsafe { std::mem::zeroed() }
}

/// The checks that said yes (a bit for each), whether one said no, and the seqs sealed and
/// opened with: what a proof asserts was asked before anything was accepted.
struct Asked {
    yes: u8,
    no: bool,
    sealed: Option<u64>,
    opened: Option<u64>,
}
static mut ASKED: Asked = Asked {
    yes: 0,
    no: false,
    sealed: None,
    opened: None,
};
const SIGNATURE: u8 = 1;
const TICKET: u8 = 2;
const TAG: u8 = 4;

/// SAFETY: a proof has one thread, and the reference doesn't outlive a statement.
fn asked() -> &'static mut Asked {
    unsafe { &mut *std::ptr::addr_of_mut!(ASKED) }
}

/// A check's answer, whatever it is, remembered.
fn answer(check: u8) -> bool {
    let yes = kani::any();
    if yes {
        asked().yes |= check;
    } else {
        asked().no = true;
    }
    yes
}

/// Whether `checks`, and only they, were asked, and said yes.
fn passed(checks: u8) -> bool {
    asked().yes == checks && !asked().no
}

fn stub_sha256(_: &[&[u8]]) -> [u8; 32] {
    kani::any()
}
fn stub_tag(_: &[u8; 32], _: &[&[u8]]) -> [u8; 32] {
    kani::any()
}
fn stub_tag_ok(_: &[u8; 32], _: &[&[u8]], tag: &[u8]) -> bool {
    tag.len() == 32 && answer(TAG)
}
fn stub_ticket_mac(_: &[u8; 32], _: &[u8; 32]) -> [u8; 32] {
    kani::any()
}
fn stub_ticket_mac_ok(_: &[u8; 32], _: &[u8; 32], proof: &[u8]) -> bool {
    proof.len() == 32 && answer(TICKET)
}
fn stub_sign(_: &SigningKey, _: &[u8]) -> [u8; 64] {
    kani::any()
}
fn stub_verify(_: &VerifyingKey, _: &[u8], sig: &[u8]) -> Result<(), ProtoError> {
    if sig.len() == 64 && answer(SIGNATURE) {
        Ok(())
    } else {
        Err(ProtoError::BadSignature)
    }
}
fn stub_low_s(sig: &[u8]) -> Result<[u8; 64], ProtoError> {
    if sig.len() == 64 && kani::any() {
        Ok(kani::any())
    } else {
        Err(ProtoError::BadSignature)
    }
}
fn stub_id_of(_: &VerifyingKey) -> Id {
    kani::any()
}
fn stub_public(_: &Ephemeral) -> [u8; 65] {
    kani::any()
}
fn stub_ecdh(_: &SecretKey, peer: &[u8]) -> Result<[u8; 32], ProtoError> {
    if peer.len() == 65 && peer[0] == 0x04 && kani::any() {
        Ok(kani::any())
    } else {
        Err(ProtoError::Malformed("ephemeral key"))
    }
}
/// The ciphertext is 16 bytes longer than the plaintext, and otherwise anything.
fn stub_aead_seal(_: &Aes256Gcm, seq: u64, _: &[u8], msg: &[u8]) -> Result<Vec<u8>, ProtoError> {
    if kani::any() {
        return Err(ProtoError::Crypto);
    }
    asked().sealed = Some(seq);
    let mut ct = vec![0u8; msg.len() + 16];
    ct[msg.len() + 15] = kani::any();
    Ok(ct)
}
/// The plaintext is 16 bytes shorter than the ciphertext, and otherwise anything.
fn stub_aead_open(_: &Aes256Gcm, seq: u64, _: &[u8], ct: &[u8]) -> Result<Vec<u8>, ProtoError> {
    if kani::any() {
        return Err(ProtoError::Crypto);
    }
    asked().opened = Some(seq);
    Ok(vec![0u8; ct.len() - 16])
}

// ---------------------------------------------------------------- handshake messages

/// `m1` is taken exactly when it is 116 bytes of type 1, version 1 and mode 0 or 1, and
/// gives the mode and the device id at their places.
#[kani::proof]
fn m1_peek() {
    let bytes: [u8; M1_LEN + 1] = kani::any();
    let m1 = any_input(&bytes);
    let shaped = m1.len() == 116 && m1[0] == 1;
    match HostHandshake::peek(m1) {
        Ok((mode, id)) => {
            assert!(shaped && m1[1] == 1 && m1[2] < 2);
            assert!(mode as u8 == m1[2]);
            assert!(id[..] == m1[3..19]);
            kani::cover!(mode == Mode::Device);
            kani::cover!(mode == Mode::Pairing);
        }
        Err(ProtoError::Version(v)) => {
            assert!(shaped && v == m1[1] && v != 1);
            kani::cover!(v == 2);
        }
        Err(e) => {
            assert!(!shaped || (m1[1] == 1 && m1[2] > 1));
            assert!(matches!(e, ProtoError::Malformed(_)));
            kani::cover!(m1.is_empty());
            kani::cover!(m1.len() == 117);
            kani::cover!(shaped);
        }
    }
}

/// What a device sends as `m1`, the host reads back.
#[kani::proof]
#[kani::stub(crate::ids::id_of, stub_id_of)]
#[kani::stub(Ephemeral::public, stub_public)]
fn m1_round_trip() {
    let mode = if kani::any() {
        Mode::Device
    } else {
        Mode::Pairing
    };
    let id: Id = kani::any();
    let nonce: [u8; 32] = kani::any();
    let eph = Ephemeral {
        secret: unused(),
        nonce,
    };
    let (hs, m1) = DeviceHandshake::start(mode, unused(), id, eph);
    std::mem::forget(hs);
    assert!(m1.len() == M1_LEN);
    assert!(m1[84..116] == nonce);
    let (m, d) = HostHandshake::peek(&m1).unwrap();
    assert!(m == mode && d == id);
    kani::cover!(m == Mode::Pairing);
}

/// The host answers any input without panicking; an answer is a whole `m2`, for an `m1`
/// whose key starts with 4.
#[kani::proof]
#[kani::stub(crate::ids::id_of, stub_id_of)]
#[kani::stub(crate::ids::sha256, stub_sha256)]
#[kani::stub(crate::ids::sign, stub_sign)]
#[kani::stub(crate::ids::low_s, stub_low_s)]
#[kani::stub(Ephemeral::public, stub_public)]
#[kani::stub(ecdh, stub_ecdh)]
fn m1_respond() {
    let bytes: [u8; M1_LEN + 1] = kani::any();
    let m1 = any_input(&bytes);
    let nonce: [u8; 32] = kani::any();
    let key: SigningKey = unused();
    let eph = Ephemeral {
        secret: unused(),
        nonce,
    };
    if let Ok((hs, m2)) = HostHandshake::respond(&key, m1, eph) {
        assert!(m1.len() == M1_LEN && m1[19] == 4);
        assert!(hs.mode as u8 == m1[2] && hs.device_id[..] == m1[3..19]);
        assert!(m2.len() == M2_LEN && m2[0] == 2 && m2[66..98] == nonce);
        kani::cover!();
    }
    std::mem::forget(key);
}

/// The device takes only a whole `m2` (or an abort), and answers with an
/// `m3` of the length its mode has.
#[kani::proof]
#[kani::stub(crate::ids::sha256, stub_sha256)]
#[kani::stub(crate::ids::sign, stub_sign)]
#[kani::stub(crate::ids::verify, stub_verify)]
#[kani::stub(crate::ids::low_s, stub_low_s)]
#[kani::stub(Ephemeral::public, stub_public)]
#[kani::stub(ecdh, stub_ecdh)]
#[kani::stub(ticket_mac, stub_ticket_mac)]
#[kani::stub(check_abort, stub_check_abort)]
#[kani::stub(Channel::derive, stub_derive)]
fn m2_finish() {
    let bytes: [u8; M2_LEN + 1] = kani::any();
    let m2 = any_input(&bytes);
    let mode = if kani::any() {
        Mode::Device
    } else {
        Mode::Pairing
    };
    let key: SigningKey = unused();
    let ticket: [u8; 32] = kani::any();
    let auth = if kani::any() {
        DeviceAuth::Key(&key)
    } else {
        DeviceAuth::Ticket(&ticket)
    };
    let by_key = matches!(auth, DeviceAuth::Key(_));
    let hs = DeviceHandshake {
        mode,
        host_id: kani::any(),
        host_key: unused(),
        device_id: kani::any(),
        eph: Ephemeral {
            secret: unused(),
            nonce: kani::any(),
        },
    };
    let r = hs.finish(m2, auth);
    if let Ok((m3, _)) = &r {
        assert!(m2.len() == M2_LEN && m2[0] == 2 && m2[1] == 4 && passed(SIGNATURE));
        assert!(by_key == (mode == Mode::Device));
        assert!(m3[0] == 3 && m3.len() == if by_key { 65 } else { 33 });
        kani::cover!(by_key);
        kani::cover!(!by_key);
    }
    std::mem::forget((key, r));
}

/// The host takes only an `m3` of the length its mode has, checked the way the mode wants.
#[kani::proof]
#[kani::stub(crate::ids::id_of, stub_id_of)]
#[kani::stub(crate::ids::verify, stub_verify)]
#[kani::stub(ticket_mac_ok, stub_ticket_mac_ok)]
#[kani::stub(Channel::derive, stub_derive)]
fn m3_finish() {
    let bytes: [u8; 1 + 64 + 1] = kani::any();
    let m3 = any_input(&bytes);
    let mode = if kani::any() {
        Mode::Device
    } else {
        Mode::Pairing
    };
    let key: VerifyingKey = unused();
    let ticket: [u8; 32] = kani::any();
    let check = if kani::any() {
        HostCheck::Key(&key)
    } else {
        HostCheck::Ticket(&ticket)
    };
    let by_key = matches!(check, HostCheck::Key(_));
    let hs = HostHandshake {
        mode,
        device_id: kani::any(),
        th3: kani::any(),
        shared: kani::any(),
    };
    let r = hs.finish(m3, check);
    if r.is_ok() {
        assert!(m3[0] == 3 && by_key == (mode == Mode::Device));
        assert!(m3.len() == if by_key { 65 } else { 33 });
        assert!(passed(if by_key { SIGNATURE } else { TICKET }));
        kani::cover!(by_key);
        kani::cover!(!by_key);
    }
    std::mem::forget(r);
}

/// An abort is told by its first byte alone, in place of any answer. The decoding of its
/// reason is the standard library's (`String::from_utf8_lossy`), and stubbed.
#[kani::proof]
#[kani::stub(std::string::String::from_utf8_lossy, stub_lossy)]
fn abort_is_told_by_its_type() {
    let bytes: [u8; 4] = kani::any();
    let msg = any_input(&bytes);
    match check_abort(msg) {
        Ok(()) => assert!(msg.is_empty() || msg[0] != 0x0f),
        Err(e) => {
            assert!(msg[0] == 0x0f && matches!(e, ProtoError::Aborted(_)));
            kani::cover!(msg.len() == 1);
            kani::cover!(msg.len() == 4);
        }
    }
}

fn stub_lossy(_: &[u8]) -> std::borrow::Cow<'_, str> {
    std::borrow::Cow::Borrowed("")
}

/// [`check_abort`] without the decoding ([`abort_is_told_by_its_type`]).
fn stub_check_abort(msg: &[u8]) -> Result<(), ProtoError> {
    if msg.first() == Some(&MSG_ABORT) {
        Err(ProtoError::Aborted(String::new()))
    } else {
        Ok(())
    }
}

// ---------------------------------------------------------------- channels

fn fresh() -> Channel {
    Channel {
        role: if kani::any() {
            Role::Device
        } else {
            Role::Host
        },
        channel_id: kani::any(),
        th3: kani::any(),
        resume: kani::any(),
        send: unused(),
        recv: unused(),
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

fn stub_derive(role: Role, _: &[u8; 32], th3: [u8; 32]) -> Channel {
    Channel {
        role,
        th3,
        ..fresh()
    }
}

/// What holds of a channel between calls, whatever was sealed, opened and resumed: proved
/// for a new one ([`a_new_channel_holds`]) and kept by each operation.
fn holds(c: &Channel) -> bool {
    let sum: usize = c.kept.iter().map(Vec::len).sum();
    numbers_hold(c) && c.kept_bytes == sum && c.send_seq - c.kept_from == c.kept.len() as u64
}

/// The part of [`holds`] that doesn't look at the kept records.
fn numbers_hold(c: &Channel) -> bool {
    c.send_seq <= MAX_RECORDS
        && c.recv_next <= MAX_RECORDS
        && c.sent_bytes <= MAX_KEY_BYTES
        && c.recv_bytes <= MAX_KEY_BYTES
        && c.kept_from == c.peer_ack
        && c.peer_ack <= c.send_seq
        && c.kept_bytes <= WINDOW + ACK_ALLOWANCE
}

/// Any numbers a channel can have, without its kept records.
fn any_numbers() -> Channel {
    let c = Channel {
        send_seq: kani::any(),
        sent_bytes: kani::any(),
        recv_next: kani::any(),
        recv_bytes: kani::any(),
        peer_ack: kani::any(),
        kept_from: kani::any(),
        kept_bytes: kani::any(),
        ..fresh()
    };
    kani::assume(numbers_hold(&c));
    c
}

/// Records of the channels below hold this many kept records at most.
const KEPT: usize = 3;

/// Any channel with `n` (up to [`KEPT`]) kept records of 1 to 3 bytes each, in a queue that may
/// wrap around its buffer. The length of a kept record matters only for the sum.
/// Also gives the records, each in the first `lens` bytes of its array.
fn any_channel(n: usize, lens: [usize; KEPT]) -> (Channel, [[u8; 3]; KEPT]) {
    let mut c = any_numbers();
    let records: [[u8; 3]; KEPT] = kani::any();
    kani::assume(n <= KEPT);
    c.kept = VecDeque::with_capacity(KEPT);
    if kani::any() {
        // Starts in the middle of the buffer.
        c.kept.push_back(Vec::new());
        c.kept.push_back(Vec::new());
        c.kept.pop_front();
        c.kept.pop_front();
    }
    let mut sum = 0;
    for i in 0..n {
        kani::assume(1 <= lens[i] && lens[i] <= 3);
        c.kept.push_back(records[i][..lens[i]].to_vec());
        sum += lens[i];
    }
    c.kept_bytes = sum;
    kani::assume(holds(&c));
    (c, records)
}

/// The numbers of a channel, to see what an operation changed.
fn numbers(c: &Channel) -> (u64, u64, u64, u64, u64, u64, usize, usize) {
    (
        c.send_seq,
        c.sent_bytes,
        c.recv_next,
        c.recv_bytes,
        c.peer_ack,
        c.kept_from,
        c.kept_bytes,
        c.kept.len(),
    )
}

#[kani::proof]
fn a_new_channel_holds() {
    let c = fresh();
    assert!(numbers_hold(&c) && c.kept.is_empty() && c.kept_bytes == 0 && c.send_seq == 0);
    std::mem::forget(c);
}

/// A record's header is read exactly from records of 33 bytes to 33 and the largest
/// plaintext, whatever the length announced by the transport.
#[kani::proof]
fn record_header_lengths() {
    const MAX: usize = 33 + 256 * 1024;
    // Only the first 17 bytes and the length are looked at.
    let mut bytes = vec![0u8; MAX + 2];
    let head: [u8; 17] = kani::any();
    bytes[..17].copy_from_slice(&head);
    let len: usize = kani::any();
    kani::assume(len <= MAX + 2);
    match record_header(&bytes[..len]) {
        Ok((seq, ack)) => {
            assert!((33..=MAX).contains(&len) && head[0] == 4);
            assert!(seq.to_be_bytes()[..] == head[1..9]);
            assert!(ack.to_be_bytes()[..] == head[9..17]);
            kani::cover!(len == 33);
            kani::cover!(len == MAX);
        }
        Err(ProtoError::TooLarge) => {
            assert!(len > MAX);
            kani::cover!();
        }
        Err(_) => {
            assert!(len < 33 || head[0] != 4);
            kani::cover!(len == 0);
            kani::cover!(len == 33);
        }
    }
}

/// No two records of a channel share a nonce, nor do two headers share additional data.
#[kani::proof]
fn nonce_and_aad_are_injective() {
    let (a, b): (u64, u64) = (kani::any(), kani::any());
    let (na, nb) = (Channel::nonce(a), Channel::nonce(b));
    assert!((na == nb) == (a == b));
    assert!(na[..4] == [0; 4]);
    let c = fresh();
    let (x, y): (u64, u64) = (kani::any(), kani::any());
    let (p, q) = (c.aad(a, x), c.aad(b, y));
    assert!(p.len() == 5 + 16 + 8 + 8);
    assert!((p == q) == (a == b && x == y));
    kani::cover!(a == b && x != y);
    std::mem::forget(c);
}

/// The window, record and byte limits, for any plaintext length: no overflow, and `fits`
/// says yes exactly to what the window takes.
#[kani::proof]
fn seal_limits() {
    let c = any_numbers();
    let len: usize = kani::any();
    let r = c.check_seal(len);
    let window = if len == 0 {
        WINDOW + ACK_ALLOWANCE
    } else {
        WINDOW
    };
    if r.is_ok() {
        assert!(len <= MAX_RECORD_PLAINTEXT && c.kept_bytes + len + 33 <= window);
        assert!(c.send_seq < MAX_RECORDS && c.sent_bytes + len as u64 <= MAX_KEY_BYTES);
        kani::cover!(len == MAX_RECORD_PLAINTEXT);
        kani::cover!(len == 0 && c.kept_bytes > WINDOW);
    }
    if c.fits(len) {
        assert!(matches!(r, Ok(()) | Err(ProtoError::Exhausted)));
        kani::cover!(r.is_err());
    } else {
        assert!(len == 0 || r.is_err());
        kani::cover!(matches!(r, Err(ProtoError::Stalled)));
        kani::cover!(matches!(r, Err(ProtoError::TooLarge)));
    }
    std::mem::forget(c);
}

/// Sealing uses the next seq once, keeps the record as it was sent, and changes nothing
/// when it fails. For plaintexts of 0 and 2 bytes ([`seal_limits`] has every length); the
/// records kept before are left out: sealing only adds one at the end.
fn seal_advances<const N: usize>() {
    let mut c = any_numbers();
    c.kept = VecDeque::with_capacity(1);
    let before = numbers(&c);
    let pt: [u8; N] = kani::any();
    match c.seal(&pt) {
        Ok(record) => {
            assert!(record.len() == 33 + pt.len() && asked().sealed == Some(before.0));
            assert!(record_header(&record).unwrap() == (before.0, before.2));
            assert!(c.send_seq == before.0 + 1 && c.sent_bytes == before.1 + pt.len() as u64);
            assert!(c.recv_next == before.2 && c.recv_bytes == before.3);
            assert!(c.kept_bytes == before.6 + record.len());
            assert!(c.kept.len() == 1 && c.kept[0].len() == record.len());
            let k: usize = kani::any();
            assert!(k >= record.len() || c.kept[0][k] == record[k]);
            assert!(numbers_hold(&c));
            kani::cover!();
            std::mem::forget(record);
        }
        Err(_) => {
            assert!(numbers(&c) == before);
            kani::cover!();
        }
    }
    std::mem::forget(c);
}

#[kani::proof]
#[kani::stub(aead_seal, stub_aead_seal)]
#[kani::stub(Channel::aad, stub_aad)]
fn seal_advances_ack_only() {
    seal_advances::<0>();
}

#[kani::proof]
#[kani::stub(aead_seal, stub_aead_seal)]
#[kani::stub(Channel::aad, stub_aad)]
fn seal_advances_message() {
    seal_advances::<2>();
}

/// Opening any record on any channel: a duplicate changes nothing, a gap is reported only
/// once it was authenticated, the next record moves the channel on by one and releases what
/// it acknowledges, and every error leaves the channel as it was.
#[kani::proof]
#[kani::unwind(5)]
#[kani::stub(aead_open, stub_aead_open)]
#[kani::stub(Channel::aad, stub_aad)]
fn open_classifies() {
    let (mut c, _) = any_channel(kani::any(), kani::any());
    let before = numbers(&c);
    let bytes: [u8; 33 + 2] = kani::any();
    let record = any_input(&bytes);
    let r = c.open(record);
    let header = record_header(record);
    match &r {
        Ok(None) => {
            assert!(header.unwrap().0 < before.2);
            assert!(numbers(&c) == before);
            kani::cover!();
        }
        Ok(Some(pt)) => {
            let (seq, ack) = header.unwrap();
            assert!(seq == before.2 && seq < MAX_RECORDS && ack <= before.0);
            assert!(asked().opened == Some(seq));
            assert!(pt.len() == record.len() - 33);
            assert!(c.recv_next == before.2 + 1 && c.recv_bytes == before.3 + pt.len() as u64);
            assert!(c.send_seq == before.0 && c.sent_bytes == before.1);
            assert!(c.peer_ack == before.4.max(ack));
            kani::cover!(ack > before.4 && c.kept.is_empty());
            kani::cover!(ack > before.4 && c.kept.len() == 1);
            kani::cover!(ack < before.4);
        }
        Err(e) => {
            assert!(numbers(&c) == before);
            match e {
                ProtoError::OutOfOrder => {
                    let seq = header.unwrap().0;
                    assert!(seq > before.2 && asked().opened == Some(seq));
                    kani::cover!();
                }
                ProtoError::Malformed("ack") => {
                    let (seq, ack) = header.unwrap();
                    assert!(seq == before.2 && ack > before.0);
                    assert!(asked().opened == Some(seq));
                    kani::cover!();
                }
                ProtoError::Exhausted => {
                    kani::cover!(before.2 == MAX_RECORDS);
                    kani::cover!(before.2 < MAX_RECORDS);
                }
                ProtoError::Crypto => {
                    assert!(header.unwrap().0 >= before.2);
                    kani::cover!();
                }
                _ => {
                    assert!(header.is_err());
                    kani::cover!();
                }
            }
        }
    }
    assert!(holds(&c));
    std::mem::forget((c, r));
}

fn stub_aad(_: &Channel, _: u64, _: u64) -> Vec<u8> {
    Vec::new()
}

/// The lengths of the kept records in the two proofs below, which tell them apart.
const LENS: [usize; KEPT] = [1, 2, 3];

/// `release(next)`, for any `next`: forgets exactly the kept records below it, and leaves
/// the others unchanged and in order.
#[kani::proof]
#[kani::unwind(5)]
fn release_keeps_the_rest() {
    let (mut c, kept) = any_channel(kani::any(), LENS);
    let before = numbers(&c);
    let next: u64 = kani::any();
    // Its callers check this first.
    kani::assume(next <= c.send_seq);
    c.release(next);
    let from = before.5.max(next);
    let gone = (from - before.5) as usize;
    assert!(c.kept_from == from && c.kept.len() == before.7 - gone);
    let i: usize = kani::any();
    if i < c.kept.len() {
        same(&c.kept[i], &kept[gone + i], LENS[gone + i]);
    }
    kani::cover!(gone == 0 && next < before.5);
    kani::cover!(gone == 1 && c.kept.len() == 2);
    kani::cover!(gone == 3);
    c.peer_ack = c.peer_ack.max(next);
    assert!(holds(&c) && c.send_seq == before.0);
    std::mem::forget(c);
}

/// `resend(next)`, for any `next`: refused above what was sent, changing nothing; otherwise
/// a copy of each record still kept after releasing those below `next`, in order. The
/// releasing is stubbed to keep them all ([`release_keeps_the_rest`] has the rest), here three.
#[kani::proof]
#[kani::unwind(5)]
#[kani::stub(Channel::release, stub_release)]
fn resend_copies_what_is_kept() {
    let kept: [[u8; 3]; KEPT] = kani::any();
    let mut c = any_numbers();
    c.kept = VecDeque::with_capacity(KEPT);
    for i in 0..KEPT {
        c.kept.push_back(kept[i][..LENS[i]].to_vec());
    }
    let before = numbers(&c);
    let next: u64 = kani::any();
    match c.resend(next) {
        Ok(records) => {
            assert!(next <= before.0 && c.peer_ack == before.4.max(next));
            assert!(records.len() == KEPT && c.kept.len() == KEPT);
            for i in 0..KEPT {
                same(&records[i], &kept[i], LENS[i]);
            }
            kani::cover!();
            std::mem::forget(records);
        }
        Err(e) => {
            assert!(matches!(e, ProtoError::ResumePoint) && next > before.0);
            assert!(numbers(&c) == before);
            kani::cover!(next == u64::MAX);
        }
    }
    std::mem::forget(c);
}

fn stub_release(_: &mut Channel, _: u64) {}

/// `record` is the first `len` bytes of `kept`.
fn same(record: &[u8], kept: &[u8; 3], len: usize) {
    assert!(record.len() == len);
    let k: usize = kani::any();
    assert!(k >= len || record[k] == kept[k]);
}

// ---------------------------------------------------------------- resumption messages

/// `r1` is taken exactly when it is 66 bytes of type 5 and version 1, and gives the device
/// and channel ids at their places; the host answers it with a whole `r2`, for its channel
/// only.
#[kani::proof]
#[kani::stub(crate::ids::sha256, stub_sha256)]
#[kani::stub(resume_tag, stub_tag)]
fn r1_respond() {
    let bytes: [u8; R1_LEN + 1] = kani::any();
    let r1 = any_input(&bytes);
    let shaped = r1.len() == 66 && r1[0] == 5;
    let peeked = HostResume::peek(r1);
    match &peeked {
        Ok((device, channel)) => {
            assert!(shaped && r1[1] == 1);
            assert!(device[..] == r1[2..18] && channel[..] == r1[18..34]);
        }
        Err(ProtoError::Version(v)) => {
            assert!(shaped && *v == r1[1] && *v != 1);
            kani::cover!();
        }
        Err(_) => assert!(!shaped),
    }
    let c = any_numbers();
    let n_h: [u8; 32] = kani::any();
    let r = HostResume::respond(&c, r1, n_h);
    if let Ok((_, r2)) = &r {
        assert!(peeked.unwrap().1 == c.channel_id);
        assert!(r2.len() == R2_LEN && r2[0] == 6 && r2[1..33] == n_h);
        assert!(r2[33..41] == c.recv_next.to_be_bytes());
        kani::cover!();
    }
    std::mem::forget((c, r));
}

/// What a device sends as `r1`, the host reads back.
#[kani::proof]
fn r1_round_trip() {
    let c = fresh();
    let (id, n_d): (Id, [u8; 32]) = (kani::any(), kani::any());
    let (_, r1) = DeviceResume::start(&c, id, n_d);
    assert!(r1.len() == R1_LEN && r1[34..66] == n_d);
    assert!(HostResume::peek(&r1).unwrap() == (id, c.channel_id));
    std::mem::forget(c);
}

/// The device takes only a whole `r2` whose MAC holds, and never one that asks for records
/// it didn't send; its `r3` carries the next seq it expects.
#[kani::proof]
#[kani::stub(crate::ids::sha256, stub_sha256)]
#[kani::stub(resume_tag, stub_tag)]
#[kani::stub(resume_tag_ok, stub_tag_ok)]
#[kani::stub(check_abort, stub_check_abort)]
fn r2_finish() {
    let bytes: [u8; R2_LEN + 1] = kani::any();
    let r2 = any_input(&bytes);
    let c = any_numbers();
    let resume = DeviceResume {
        device_id: kani::any(),
        n_d: kani::any(),
    };
    let r = resume.finish(&c, r2);
    match &r {
        Ok((r3, next_h, confirm)) => {
            assert!(r2.len() == 73 && r2[0] == 6 && passed(TAG));
            assert!(next_h.to_be_bytes()[..] == r2[33..41] && *next_h <= c.send_seq);
            assert!(r3.len() == R3_LEN && r3[0] == 7);
            assert!(r3[1..9] == c.recv_next.to_be_bytes() && confirm.next_d == c.recv_next);
            kani::cover!(*next_h == c.send_seq);
        }
        Err(ProtoError::ResumePoint) => {
            assert!(r2.len() == 73 && passed(TAG));
            kani::cover!();
        }
        Err(ProtoError::BadSignature) => {
            assert!(r2.len() == 73);
            kani::cover!();
        }
        Err(_) => assert!(r2.len() != 73 || r2[0] != 6),
    }
    std::mem::forget((c, r));
}

/// The host takes only a whole `r3` whose MAC holds, and never one that asks for records it
/// didn't send; what it returns, [`Channel::resend`] accepts.
#[kani::proof]
#[kani::stub(resume_tag, stub_tag)]
#[kani::stub(resume_tag_ok, stub_tag_ok)]
fn r3_finish() {
    let bytes: [u8; R3_LEN + 1] = kani::any();
    let r3 = any_input(&bytes);
    let c = any_numbers();
    let r = HostResume { tr2: kani::any() }.finish(&c, r3);
    match &r {
        Ok((next, r4)) => {
            assert!(r3.len() == 41 && r3[0] == 7 && passed(TAG));
            assert!(next.to_be_bytes()[..] == r3[1..9] && *next <= c.send_seq);
            assert!(r4.len() == R4_LEN && r4[0] == 8);
            kani::cover!();
        }
        Err(ProtoError::ResumePoint | ProtoError::BadSignature) => {
            assert!(r3.len() == 41);
            kani::cover!();
        }
        Err(_) => assert!(r3.len() != 41 || r3[0] != 7),
    }
    std::mem::forget((c, r));
}

/// The device takes only a whole `r4` whose MAC holds.
#[kani::proof]
#[kani::stub(resume_tag_ok, stub_tag_ok)]
#[kani::stub(check_abort, stub_check_abort)]
fn r4_check() {
    let bytes: [u8; R4_LEN + 1] = kani::any();
    let r4 = any_input(&bytes);
    let c = fresh();
    let confirm = ResumeConfirm {
        tr2: kani::any(),
        next_d: kani::any(),
    };
    match confirm.check(&c, r4) {
        Ok(()) => {
            assert!(r4.len() == 33 && r4[0] == 8 && passed(TAG));
            kani::cover!();
        }
        Err(ProtoError::BadSignature) => assert!(r4.len() == 33 && r4[0] == 8),
        Err(_) => assert!(r4.len() != 33 || r4[0] != 8),
    }
    std::mem::forget(c);
}
