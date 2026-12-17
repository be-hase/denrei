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

/// A key or a cipher, whose bytes are all zero. It isn't one the crates would make (no point
/// on the curve, a zero scalar), so only a stub may be given it: none of them reads it.
///
/// SAFETY of the uses: these types are plain integers inside, and all zeros is a value of
/// each as far as the language is concerned.
fn unused<T>() -> T {
    unsafe { std::mem::zeroed() }
}

/// What the stubs were asked and answered, for a proof to assert: the checks that said yes
/// (a bit for each), whether one said no, the signature or tag checked last, the id
/// computed, the one record sealed or opened (its seq, what went in and what came out),
/// the reason of an abort, and what was released. Slices are told by their place.
struct Asked {
    yes: u8,
    no: bool,
    checked: (*const u8, usize),
    id: Option<Id>,
    sealed: Option<(u64, [u8; 18])>,
    opened: Option<(u64, (*const u8, usize), [u8; 2])>,
    reason: Option<(*const u8, usize, &'static str)>,
    released: Option<u64>,
}

fn place(b: &[u8]) -> (*const u8, usize) {
    (b.as_ptr(), b.len())
}
static mut ASKED: Asked = Asked {
    yes: 0,
    no: false,
    checked: (std::ptr::null(), 0),
    id: None,
    sealed: None,
    opened: None,
    reason: None,
    released: None,
};
const SIGNATURE: u8 = 1;
const TICKET: u8 = 2;
const TAG: u8 = 4;

/// SAFETY: a proof has one thread, and the reference doesn't outlive a statement.
fn asked() -> &'static mut Asked {
    unsafe { &mut *std::ptr::addr_of_mut!(ASKED) }
}

/// The answer of a check of `what`, whatever it is, remembered.
fn answer(check: u8, what: &[u8]) -> bool {
    asked().checked = place(what);
    let yes = kani::any();
    if yes {
        asked().yes |= check;
    } else {
        asked().no = true;
    }
    yes
}

/// Whether `check` was asked about `what`, and said yes, and nothing said no.
fn passed(check: u8, what: &[u8]) -> bool {
    asked().yes == check && !asked().no && asked().checked == place(what)
}

fn stub_sha256(_: &[&[u8]]) -> [u8; 32] {
    kani::any()
}
fn stub_tag(_: &[u8; 32], _: &[&[u8]]) -> [u8; 32] {
    kani::any()
}
fn stub_tag_ok(_: &[u8; 32], _: &[&[u8]], tag: &[u8]) -> bool {
    tag.len() == 32 && answer(TAG, tag)
}
fn stub_ticket_mac(_: &[u8; 32], _: &[u8; 32]) -> [u8; 32] {
    kani::any()
}
fn stub_ticket_mac_ok(_: &[u8; 32], _: &[u8; 32], proof: &[u8]) -> bool {
    proof.len() == 32 && answer(TICKET, proof)
}
fn stub_sign(_: &SigningKey, _: &[u8]) -> [u8; 64] {
    kani::any()
}
fn stub_verify(_: &VerifyingKey, _: &[u8], sig: &[u8]) -> Result<(), ProtoError> {
    if sig.len() == 64 && answer(SIGNATURE, sig) {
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
    let id = kani::any();
    asked().id = Some(id);
    id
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
/// The ciphertext is 16 bytes longer than the plaintext (of 2 bytes at most here), and
/// otherwise anything.
fn stub_aead_seal(_: &Aes256Gcm, seq: u64, _: &[u8], msg: &[u8]) -> Result<Vec<u8>, ProtoError> {
    assert!(asked().sealed.is_none(), "one record, sealed once");
    let ct: [u8; 18] = kani::any();
    asked().sealed = Some((seq, ct));
    if works() {
        Ok(ct[..msg.len() + 16].to_vec())
    } else {
        Err(ProtoError::Crypto)
    }
}
/// The plaintext is 16 bytes shorter than the ciphertext (of 18 bytes at most here), and
/// otherwise anything.
fn stub_aead_open(_: &Aes256Gcm, seq: u64, _: &[u8], ct: &[u8]) -> Result<Vec<u8>, ProtoError> {
    assert!(asked().opened.is_none(), "one record, opened once");
    let pt: [u8; 2] = kani::any();
    asked().opened = Some((seq, place(ct), pt));
    if ct.len() >= 16 && works() {
        Ok(pt[..ct.len() - 16].to_vec())
    } else {
        Err(ProtoError::Crypto)
    }
}

/// Whether the cipher takes the record, set by the proof beforehand.
static mut WORKS: bool = true;
fn works() -> bool {
    unsafe { WORKS }
}
fn set_works() -> bool {
    let works = kani::any();
    unsafe { WORKS = works };
    works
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
        assert!(m1.len() == M1_LEN && m1[..2] == [1, 1] && m1[2] < 2 && m1[19] == 4);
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
#[kani::stub(std::string::String::from_utf8_lossy, stub_lossy)]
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
        assert!(m2.len() == M2_LEN && m2[0] == 2 && m2[1] == 4 && passed(SIGNATURE, &m2[98..]));
        assert!(by_key == (mode == Mode::Device));
        assert!(m3[0] == 3 && m3.len() == if by_key { 65 } else { 33 });
        kani::cover!(by_key);
        kani::cover!(!by_key);
    }
    assert!(aborts(&r, m2));
    kani::cover!(r.is_err() && m2.first() == Some(&15) && m2.len() == 1);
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
    let device_id: Id = kani::any();
    let hs = HostHandshake {
        mode,
        device_id,
        th3: kani::any(),
        shared: kani::any(),
    };
    let r = hs.finish(m3, check);
    if r.is_ok() {
        assert!(m3[0] == 3 && by_key == (mode == Mode::Device));
        assert!(!by_key || asked().id == Some(device_id));
        assert!(m3.len() == if by_key { 65 } else { 33 });
        assert!(passed(if by_key { SIGNATURE } else { TICKET }, &m3[1..]));
        kani::cover!(by_key);
        kani::cover!(!by_key);
    }
    std::mem::forget(r);
}

/// The decoding of an abort's reason is the standard library's, and stubbed: it gives any
/// ASCII text of up to 3 characters.
fn stub_lossy(reason: &[u8]) -> std::borrow::Cow<'_, str> {
    static mut TEXT: [u8; 3] = [0; 3];
    let (bytes, len): ([u8; 3], usize) = (kani::any(), kani::any());
    kani::assume(bytes.is_ascii() && len <= 3);
    // SAFETY: a proof has one thread and decodes one reason, and ASCII is UTF-8.
    let text = unsafe {
        TEXT = bytes;
        std::str::from_utf8_unchecked((&*&raw const TEXT).split_at(len).0)
    };
    assert!(asked().reason.is_none(), "decoded once");
    asked().reason = Some((reason.as_ptr(), reason.len(), text));
    std::borrow::Cow::Borrowed(text)
}

/// Whether `r` is an abort exactly when `msg`, of any length, has its first byte, with the
/// whole text decoded from all the rest as the reason.
fn aborts<T>(r: &Result<T, ProtoError>, msg: &[u8]) -> bool {
    match (r, asked().reason) {
        (Err(ProtoError::Aborted(reason)), Some((at, len, text))) => {
            msg[0] == 15 && (at, len) == place(&msg[1..]) && reason.len() == text.len() && {
                let k: usize = kani::any();
                k >= text.len() || reason.as_bytes()[k] == text.as_bytes()[k]
            }
        }
        (Err(ProtoError::Aborted(_)), None) => false,
        _ => msg.first() != Some(&15),
    }
}

// ---------------------------------------------------------------- channels

/// A new channel, with any role, ids and secrets.
fn fresh() -> Channel {
    let role = if kani::any() {
        Role::Device
    } else {
        Role::Host
    };
    stub_derive(role, &[0; 32], kani::any())
}

/// [`Channel::derive`] without the derivation.
fn stub_derive(role: Role, _: &[u8; 32], th3: [u8; 32]) -> Channel {
    Channel::with_keys(role, th3, kani::any(), kani::any(), unused(), unused())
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

/// Any channel with `n` (up to [`KEPT`]) kept records of 1 to 3 bytes each, in a queue with room
/// for [`KEPT`] that starts at the first place of its buffer or at the third, where it wraps
/// around. Other sizes and places aren't covered. The length of a kept record matters only for
/// the sum.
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

/// Whether the parts of a channel that nothing changes are as in `before`, at any byte.
fn same_ids(c: &Channel, before: &(Role, [u8; 16], [u8; 32], [u8; 32])) -> bool {
    let k: usize = kani::any();
    kani::assume(k < 32);
    c.role == before.0
        && c.channel_id[k / 2] == before.1[k / 2]
        && c.th3[k] == before.2[k]
        && c.resume[k] == before.3[k]
}

fn ids(c: &Channel) -> (Role, [u8; 16], [u8; 32], [u8; 32]) {
    (c.role, c.channel_id, c.th3, c.resume)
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

/// As [`Channel::derive`] makes it, once the keys are derived.
#[kani::proof]
#[kani::unwind(1)]
fn a_new_channel_holds() {
    let c = fresh();
    assert!(holds(&c) && c.kept.is_empty() && c.send_seq == 0 && c.recv_next == 0);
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
            assert!(len > MAX && head[0] == 4);
            kani::cover!();
        }
        Err(_) => {
            assert!(len < 33 || head[0] != 4);
            kani::cover!(len == 0);
            kani::cover!(len == 33);
        }
    }
}

/// Different seqs give different nonces, and on one channel, different headers give different
/// additional data.
#[kani::proof]
fn nonce_and_aad_are_injective() {
    let (a, b): (u64, u64) = (kani::any(), kani::any());
    let (na, nb) = (Channel::nonce(a), Channel::nonce(b));
    assert!((na == nb) == (a == b));
    assert!(na[..4] == [0; 4]);
    let c = fresh();
    let (x, y): (u64, u64) = (kani::any(), kani::any());
    let (p, q) = (c.aad(a, x), c.aad(b, y));
    assert!(p.len() == 8 + 16 + 8 + 8);
    assert!((p == q) == (a == b && x == y));
    kani::cover!(a == b && x != y);
    std::mem::forget(c);
}

/// What the limits say of sealing `len` bytes on a channel with the numbers of `c`.
fn limits(c: &Channel, len: usize) -> Result<(), ProtoError> {
    let window = (8 << 20) + if len == 0 { 64 << 10 } else { 0 };
    if len > MAX_RECORD_PLAINTEXT {
        Err(ProtoError::TooLarge)
    } else if c.kept_bytes + len + 33 > window {
        Err(ProtoError::Stalled)
    } else if c.send_seq == MAX_RECORDS || c.sent_bytes + len as u64 > MAX_KEY_BYTES {
        Err(ProtoError::Exhausted)
    } else {
        Ok(())
    }
}

/// The window, record and byte limits, for any plaintext length: exactly [`limits`], without
/// overflow. `fits` is about the window of messages alone. The queue of kept records is
/// empty here, whatever their count of bytes: `seal_advances` has one in it.
#[kani::proof]
fn seal_limits() {
    let c = any_numbers();
    let len: usize = kani::any();
    let r = c.check_seal(len);
    assert!(c.fits(len) == (len <= 256 << 10 && c.kept_bytes + len + 33 <= 8 << 20));
    match limits(&c, len) {
        Err(ProtoError::TooLarge) => {
            assert!(matches!(r, Err(ProtoError::TooLarge)));
            kani::cover!(len == usize::MAX);
        }
        Err(ProtoError::Stalled) => {
            assert!(matches!(r, Err(ProtoError::Stalled)));
            kani::cover!(len == 0);
            kani::cover!(len > 0);
        }
        Err(_) => {
            assert!(matches!(r, Err(ProtoError::Exhausted)));
            kani::cover!(c.send_seq < MAX_RECORDS);
            kani::cover!(c.send_seq == MAX_RECORDS);
        }
        Ok(()) => {
            assert!(r.is_ok());
            kani::cover!(len == MAX_RECORD_PLAINTEXT);
            kani::cover!(len == 0 && !c.fits(0));
        }
    }
    std::mem::forget(c);
}

/// Sealing uses the next seq once, keeps the record as it was sent after the one kept
/// before, and changes nothing when it fails. For plaintexts of 0 and 2 bytes
/// ([`seal_limits`] has every length).
fn seal_advances<const N: usize>() {
    let lens = kani::any();
    let (mut c, kept) = any_channel(1, lens);
    let (before, fixed) = (numbers(&c), ids(&c));
    let pt: [u8; N] = kani::any();
    let allowed = limits(&c, N);
    let works = set_works();
    let r = c.seal(&pt);
    assert!(holds(&c) && same_ids(&c, &fixed));
    same(&c.kept[0], &kept[0], lens[0]);
    // Encrypted only when the limits allow it, and then failing only if that does.
    assert!(asked().sealed.map(|(seq, _)| seq) == allowed.is_ok().then_some(before.0));
    match &allowed {
        Ok(()) => assert!(r.is_ok() == works && (works || matches!(r, Err(ProtoError::Crypto)))),
        Err(e) => {
            assert!(matches!(&r, Err(f) if std::mem::discriminant(e) == std::mem::discriminant(f)))
        }
    }
    match &r {
        Ok(record) => {
            let (_, ct) = asked().sealed.unwrap();
            assert!(record.len() == 33 + N);
            assert!(record_header(record).unwrap() == (before.0, before.2));
            assert!(c.send_seq == before.0 + 1 && c.sent_bytes == before.1 + N as u64);
            assert!(c.recv_next == before.2 && c.recv_bytes == before.3);
            assert!(c.kept.len() == 2 && c.kept[1].len() == record.len());
            let k: usize = kani::any();
            assert!(k >= record.len() || c.kept[1][k] == record[k]);
            assert!(k >= N + 16 || record[17 + k] == ct[k]);
            kani::cover!();
        }
        Err(_) => {
            assert!(numbers(&c) == before);
            kani::cover!();
        }
    }
    std::mem::forget((c, r, allowed));
}

#[kani::proof]
#[kani::stub(aead_seal, stub_aead_seal)]
#[kani::stub(Channel::aad, stub_aad)]
#[kani::unwind(4)]
fn seal_advances_ack_only() {
    seal_advances::<0>();
}

#[kani::proof]
#[kani::stub(aead_seal, stub_aead_seal)]
#[kani::stub(Channel::aad, stub_aad)]
#[kani::unwind(4)]
fn seal_advances_message() {
    seal_advances::<2>();
}

/// What opening a record must come to.
#[derive(PartialEq)]
enum Opened {
    Malformed,
    Duplicate,
    Exhausted,
    Undecryptable,
    Gap,
    BadAck,
    Next,
}

/// Opening any record on any channel: exactly the answer worked out here. The next record
/// moves the channel on by one and releases what it acknowledges; everything else leaves the
/// channel as it was.
#[kani::proof]
#[kani::unwind(7)]
#[kani::stub(aead_open, stub_aead_open)]
#[kani::stub(Channel::aad, stub_aad)]
fn open_classifies() {
    let lens = kani::any();
    let (mut c, kept) = any_channel(kani::any(), lens);
    let (before, fixed) = (numbers(&c), ids(&c));
    let bytes: [u8; 33 + 2] = kani::any();
    let record = any_input(&bytes);
    let works = set_works();
    let r = c.open(record);
    let seq = u64::from_be_bytes(*bytes[1..].first_chunk().unwrap());
    let ack = u64::from_be_bytes(*bytes[9..].first_chunk().unwrap());
    let expected = if record.len() < 33 || record[0] != 4 {
        Opened::Malformed
    } else if seq < before.2 {
        Opened::Duplicate
    } else if before.2 == MAX_RECORDS {
        Opened::Exhausted
    } else if !works {
        Opened::Undecryptable
    } else if seq > before.2 {
        Opened::Gap
    } else if ack > before.0 {
        Opened::BadAck
    } else if before.3 + (record.len() - 33) as u64 > MAX_KEY_BYTES {
        Opened::Exhausted
    } else {
        Opened::Next
    };
    let got = match &r {
        Ok(None) => Opened::Duplicate,
        Ok(Some(pt)) => {
            let (_, _, made) = asked().opened.unwrap();
            assert!(pt.len() == record.len() - 33);
            let k: usize = kani::any();
            assert!(k >= pt.len() || pt[k] == made[k]);
            Opened::Next
        }
        Err(ProtoError::Malformed("record")) => Opened::Malformed,
        Err(ProtoError::Malformed("ack")) => Opened::BadAck,
        Err(ProtoError::Exhausted) => Opened::Exhausted,
        Err(ProtoError::Crypto) => Opened::Undecryptable,
        Err(ProtoError::OutOfOrder) => Opened::Gap,
        Err(_) => unreachable!(),
    };
    assert!(got == expected);
    // Decrypted with its own seq, and only when that decides.
    let early = matches!(got, Opened::Malformed | Opened::Duplicate) || before.2 == MAX_RECORDS;
    match asked().opened {
        Some((with, what, _)) => assert!(!early && with == seq && what == place(&record[17..])),
        None => assert!(early),
    }
    let mut gone = 0;
    if got == Opened::Next {
        let from = before.4.max(ack);
        gone = (from - before.4) as usize;
        assert!(c.recv_next == before.2 + 1);
        assert!(c.recv_bytes == before.3 + (record.len() - 33) as u64);
        assert!(c.send_seq == before.0 && c.sent_bytes == before.1 && c.peer_ack == from);
        assert!(c.kept.len() == before.7 - gone);
    } else {
        assert!(numbers(&c) == before);
    }
    assert!(holds(&c) && same_ids(&c, &fixed));
    let i: usize = kani::any();
    if i < c.kept.len() {
        same(&c.kept[i], &kept[gone + i], lens[gone + i]);
    }
    kani::cover!(got == Opened::Malformed);
    kani::cover!(got == Opened::Duplicate);
    kani::cover!(got == Opened::Exhausted && before.2 == MAX_RECORDS);
    kani::cover!(got == Opened::Exhausted && before.2 < MAX_RECORDS);
    kani::cover!(got == Opened::Undecryptable);
    kani::cover!(got == Opened::Gap);
    kani::cover!(got == Opened::BadAck);
    kani::cover!(got == Opened::Next && ack < before.4);
    kani::cover!(got == Opened::Next && gone == 1 && c.kept.len() == 2);
    kani::cover!(got == Opened::Next && gone == 3);
    std::mem::forget((c, r));
}

fn stub_aad(_: &Channel, _: u64, _: u64) -> Vec<u8> {
    Vec::new()
}

/// `release(next)`, for any `next`: forgets exactly the kept records below it, and leaves
/// the others unchanged and in order. With the acknowledgement its callers then note, the
/// channel is again one for which [`holds`].
#[kani::proof]
#[kani::unwind(5)]
fn release_keeps_the_rest() {
    let lens = kani::any();
    let (mut c, kept) = any_channel(kani::any(), lens);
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
        same(&c.kept[i], &kept[gone + i], lens[gone + i]);
    }
    kani::cover!(gone == 0 && next < before.5);
    kani::cover!(gone == 1 && c.kept.len() == 2);
    kani::cover!(gone == 3);
    assert!(c.send_seq == before.0 && c.peer_ack == before.4);
    c.peer_ack = c.peer_ack.max(next);
    assert!(holds(&c));
    std::mem::forget(c);
}

/// `resend(next)`, for any `next` above what was sent: refused, changing nothing.
#[kani::proof]
#[kani::unwind(5)]
#[kani::stub(Channel::release, stub_release)]
fn resend_refuses() {
    let lens = kani::any();
    let (mut c, kept) = any_channel(kani::any(), lens);
    let (before, fixed) = (numbers(&c), ids(&c));
    let next: u64 = kani::any();
    kani::assume(next > c.send_seq);
    let r = c.resend(next);
    assert!(matches!(r, Err(ProtoError::ResumePoint)) && asked().released.is_none());
    assert!(numbers(&c) == before && same_ids(&c, &fixed));
    let i: usize = kani::any();
    if i < c.kept.len() {
        same(&c.kept[i], &kept[i], lens[i]);
    }
    kani::cover!(next == u64::MAX && c.kept.len() == 3);
    std::mem::forget((c, r));
}

/// `resend(next)`, for any `next` up to what was sent ([`resend_refuses`] has the others) and
/// any channel with `KEPT_NOW` kept records, `GONE` of which are below `next`: it gives a
/// copy of each of the others, in order, and keeps those. `WRAPPED`: the queue, with room for
/// [`KEPT`], starts at the last place of its buffer and goes on at its start, instead of
/// starting at the first.
///
/// The release is stubbed to do what [`release_keeps_the_rest`] shows of it, with the number
/// of records fixed: together, the proofs below have every number of both.
fn resend_copies<const KEPT_NOW: usize, const GONE: usize, const WRAPPED: bool>() {
    let mut c = any_numbers();
    let (kept, lens): ([[u8; 3]; KEPT], [usize; KEPT]) = (kani::any(), kani::any());
    c.kept = VecDeque::with_capacity(KEPT);
    if WRAPPED {
        c.kept.push_back(Vec::new());
        c.kept.push_back(Vec::new());
        c.kept.pop_front();
        c.kept.pop_front();
    }
    for i in 0..KEPT_NOW {
        kani::assume(1 <= lens[i] && lens[i] <= 3);
        c.kept.push_back(kept[i][..lens[i]].to_vec());
    }
    kani::assume(holds(&c));
    let (before, fixed) = (numbers(&c), ids(&c));
    let next: u64 = kani::any();
    kani::assume(next <= c.send_seq && next.saturating_sub(c.kept_from) == GONE as u64);
    unsafe { BELOW = GONE };
    let records = c.resend(next).unwrap();
    assert!(c.peer_ack == before.4.max(next) && asked().released == Some(next));
    assert!(records.len() == KEPT_NOW - GONE && c.kept.len() == KEPT_NOW - GONE);
    for i in 0..KEPT_NOW - GONE {
        same(&records[i], &kept[GONE + i], lens[GONE + i]);
        same(&c.kept[i], &kept[GONE + i], lens[GONE + i]);
    }
    let after = numbers(&c);
    assert!((after.0, after.1, after.2, after.3) == (before.0, before.1, before.2, before.3));
    assert!(holds(&c) && same_ids(&c, &fixed));
    kani::cover!();
    std::mem::forget((c, records));
}

macro_rules! resend_copies {
    ($($name:ident: $kept:literal, $gone:literal, $wrapped:literal;)*) => {$(
        #[kani::proof]
        #[kani::unwind(5)]
        #[kani::stub(Channel::release, stub_release)]
        fn $name() {
            resend_copies::<$kept, $gone, $wrapped>();
        }
    )*};
}
resend_copies! {
    resend_copies_0_of_0: 0, 0, false;
    resend_copies_1_of_1: 1, 0, false;
    resend_copies_0_of_1: 1, 1, false;
    resend_copies_2_of_2: 2, 0, false;
    resend_copies_1_of_2: 2, 1, false;
    resend_copies_0_of_2: 2, 2, false;
    resend_copies_3_of_3: 3, 0, false;
    resend_copies_2_of_3: 3, 1, false;
    resend_copies_1_of_3: 3, 2, false;
    resend_copies_0_of_3: 3, 3, false;
    resend_copies_2_of_2_wrapped: 2, 0, true;
    resend_copies_3_of_3_wrapped: 3, 0, true;
    resend_copies_2_of_3_wrapped: 3, 1, true;
}

/// How many records are below `next`, set by the proof beforehand.
static mut BELOW: usize = 0;

/// Releases those records.
fn stub_release(c: &mut Channel, next: u64) {
    let below = unsafe { BELOW };
    assert!(asked().released.is_none(), "released once");
    asked().released = Some(next);
    assert!(next.saturating_sub(c.kept_from) == below as u64);
    for _ in 0..below {
        let r = c.kept.pop_front().unwrap();
        c.kept_bytes -= r.len();
        c.kept_from += 1;
        std::mem::forget(r);
    }
}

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
    let for_it = shaped && r1[1] == 1 && r1[18..34] == c.channel_id;
    assert!(r.is_ok() == for_it);
    if let Ok((_, r2)) = &r {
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
#[kani::stub(std::string::String::from_utf8_lossy, stub_lossy)]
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
            assert!(r2.len() == 73 && r2[0] == 6 && passed(TAG, &r2[41..]));
            assert!(next_h.to_be_bytes()[..] == r2[33..41] && *next_h <= c.send_seq);
            assert!(r3.len() == R3_LEN && r3[0] == 7);
            assert!(r3[1..9] == c.recv_next.to_be_bytes() && confirm.next_d == c.recv_next);
            kani::cover!(*next_h == c.send_seq);
        }
        Err(ProtoError::ResumePoint) => {
            assert!(r2.len() == 73 && passed(TAG, &r2[41..]));
            assert!(u64::from_be_bytes(*r2[33..].first_chunk().unwrap()) > c.send_seq);
            kani::cover!();
        }
        Err(ProtoError::BadSignature) => {
            assert!(r2.len() == 73 && r2[0] == 6 && asked().no);
            assert!(asked().checked == place(&r2[41..]));
            kani::cover!();
        }
        Err(ProtoError::Aborted(_)) => {
            assert!(r2[0] == 15);
            kani::cover!();
        }
        Err(_) => assert!((r2.len() != 73 || r2[0] != 6) && r2.first() != Some(&15)),
    }
    assert!(aborts(&r, r2));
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
            assert!(r3.len() == 41 && r3[0] == 7 && passed(TAG, &r3[9..]));
            assert!(next.to_be_bytes()[..] == r3[1..9] && *next <= c.send_seq);
            assert!(r4.len() == R4_LEN && r4[0] == 8);
            kani::cover!();
        }
        Err(ProtoError::ResumePoint) => {
            assert!(r3.len() == 41 && passed(TAG, &r3[9..]));
            assert!(u64::from_be_bytes(*r3[1..].first_chunk().unwrap()) > c.send_seq);
            kani::cover!();
        }
        Err(ProtoError::BadSignature) => {
            assert!(r3.len() == 41 && r3[0] == 7 && asked().no);
            assert!(asked().checked == place(&r3[9..]));
            kani::cover!();
        }
        Err(_) => assert!(r3.len() != 41 || r3[0] != 7),
    }
    std::mem::forget((c, r));
}

/// The device takes only a whole `r4` whose MAC holds.
#[kani::proof]
#[kani::stub(resume_tag_ok, stub_tag_ok)]
#[kani::stub(std::string::String::from_utf8_lossy, stub_lossy)]
fn r4_check() {
    let bytes: [u8; R4_LEN + 1] = kani::any();
    let r4 = any_input(&bytes);
    let c = fresh();
    let confirm = ResumeConfirm {
        tr2: kani::any(),
        next_d: kani::any(),
    };
    let r = confirm.check(&c, r4);
    match &r {
        Ok(()) => {
            assert!(r4.len() == 33 && r4[0] == 8 && passed(TAG, &r4[1..]));
            kani::cover!();
        }
        Err(ProtoError::BadSignature) => assert!(
            r4.len() == 33 && r4[0] == 8 && asked().no && asked().checked == place(&r4[1..])
        ),
        Err(ProtoError::Aborted(_)) => {
            assert!(r4[0] == 15);
            kani::cover!();
        }
        Err(_) => assert!((r4.len() != 33 || r4[0] != 8) && r4.first() != Some(&15)),
    }
    assert!(aborts(&r, r4));
    std::mem::forget((c, r));
}
