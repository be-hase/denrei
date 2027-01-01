//! Shared test vectors in `protocol/vectors/denrei-1.json`.
//!
//! The vectors are built from fixed keys and nonces and compared with the checked-in file.
//! `DENREI_UPDATE_VECTORS=1 cargo test -p denrei-proto --test vectors` rewrites the file. Every
//! other implementation (the iOS app) checks itself against the same file.

// The application messages are one `json!`, deeper than the default limit.
#![recursion_limit = "256"]

use data_encoding::HEXLOWER;
use denrei_proto::fingerprint;
use denrei_proto::handshake::{
    Channel, DeviceAuth, DeviceHandshake, DeviceResume, Ephemeral, HostCheck, HostHandshake,
    HostResume, Mode, derive_keys, pairing_proof, verify_pairing_proof,
};
use denrei_proto::ids::{b64, encode_id, id_of, low_s, pub_bytes, sha256, sign, unb64, verify};
use denrei_proto::local;
use denrei_proto::rtc::{self, Candidate, Ice, Reassembler};
use denrei_proto::sealed::{self, Kind, box_public};
use denrei_proto::signed::Signed;
use p256::SecretKey;
use p256::ecdsa::SigningKey;
use rand_core::{Infallible, TryCryptoRng, TryRng};
use serde_json::{Value, json};

const PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../protocol/vectors/denrei-1.json"
);

fn hex(b: &[u8]) -> String {
    HEXLOWER.encode(b)
}

/// A scalar from a label, so every key in the file can be re-derived by hand.
fn secret(label: &str) -> SecretKey {
    SecretKey::from_slice(&sha256(&[b"denrei-test-vector/", label.as_bytes()]))
        .expect("valid scalar")
}

fn signing(label: &str) -> SigningKey {
    SigningKey::from(secret(label))
}

fn bytes32(label: &str) -> [u8; 32] {
    sha256(&[b"denrei-test-vector/", label.as_bytes()])
}

/// Deterministic RNG for HPKE encapsulation: SHA-256 in counter mode. Tests only.
struct TestRng {
    seed: [u8; 32],
    counter: u64,
    buf: Vec<u8>,
}

impl TestRng {
    fn new(label: &str) -> Self {
        Self {
            seed: bytes32(label),
            counter: 0,
            buf: Vec::new(),
        }
    }
}

impl TryRng for TestRng {
    type Error = Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Infallible> {
        let mut b = [0u8; 4];
        self.try_fill_bytes(&mut b)?;
        Ok(u32::from_be_bytes(b))
    }
    fn try_next_u64(&mut self) -> Result<u64, Infallible> {
        let mut b = [0u8; 8];
        self.try_fill_bytes(&mut b)?;
        Ok(u64::from_be_bytes(b))
    }
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), Infallible> {
        for d in dest.iter_mut() {
            if self.buf.is_empty() {
                self.buf = sha256(&[&self.seed, &self.counter.to_be_bytes()]).to_vec();
                self.counter += 1;
            }
            *d = self.buf.remove(0);
        }
        Ok(())
    }
}

impl TryCryptoRng for TestRng {}

fn key_json(label: &str) -> Value {
    let k = signing(label);
    json!({
        "label": label,
        "secret": hex(&secret(label).to_bytes()),
        "public": hex(&pub_bytes(k.verifying_key())),
        "id_hex": hex(&id_of(k.verifying_key())),
        "id": encode_id(&id_of(k.verifying_key())),
    })
}

fn handshake(mode: Mode) -> Value {
    let name = match mode {
        Mode::Device => "device",
        Mode::Pairing => "pairing",
    };
    let host = signing("host");
    let device = signing("device");
    let ticket = bytes32("ticket");
    let host_id = id_of(host.verifying_key());
    let device_id = id_of(device.verifying_key());
    let e_d = Ephemeral {
        secret: secret(&format!("{name}/eD")),
        nonce: bytes32(&format!("{name}/nD")),
    };
    let e_h = Ephemeral {
        secret: secret(&format!("{name}/eH")),
        nonce: bytes32(&format!("{name}/nH")),
    };
    let (e_d_secret, n_d) = (e_d.secret.clone(), e_d.nonce);
    let (e_h_secret, n_h) = (e_h.secret.clone(), e_h.nonce);

    let (d, m1) = DeviceHandshake::start(mode, *host.verifying_key(), device_id, e_d);
    let (h, m2) = HostHandshake::respond(&host, &m1, e_h).unwrap();
    let auth = match mode {
        Mode::Device => DeviceAuth::Key(&device),
        Mode::Pairing => DeviceAuth::Ticket(&ticket),
    };
    let (m3, mut dc) = d.finish(&m2, auth).unwrap();
    let check = match mode {
        Mode::Device => HostCheck::Key(device.verifying_key()),
        Mode::Pairing => HostCheck::Ticket(&ticket),
    };
    let mut hc = h.finish(&m3, check).unwrap();

    // Recomputed independently of the handshake code.
    let e_d_pub = pub_bytes(&e_d_secret.public_key().into());
    let e_h_pub = pub_bytes(&e_h_secret.public_key().into());
    assert_eq!(&m1[19..84], e_d_pub);
    assert_eq!(&m2[1..66], e_h_pub);
    let th2 = sha256(&[
        b"denrei-hs/1",
        &[mode as u8],
        &host_id,
        &device_id,
        &e_d_pub,
        &n_d,
        &e_h_pub,
        &n_h,
    ]);
    let sig_h = &m2[98..162];
    verify(host.verifying_key(), &th2, sig_h).unwrap();
    let th3 = sha256(&[&th2, &low_s(sig_h).unwrap()]);
    assert_eq!(th3, dc.th3);
    let shared = p256::ecdh::diffie_hellman(
        e_d_secret.to_nonzero_scalar(),
        e_h_secret.public_key().as_affine(),
    );
    let shared: [u8; 32] = (*shared.raw_secret_bytes()).into();
    let keys = derive_keys(&shared, &th3);
    assert_eq!(keys.channel_id, dc.channel_id);

    let records = exchange(&mut dc, &mut hc);
    let mut v = json!({
        "mode": mode as u8,
        "name": name,
        "host": "host",
        "device": "device",
        "eD_secret": hex(&e_d_secret.to_bytes()),
        "nD": hex(&n_d),
        "eH_secret": hex(&e_h_secret.to_bytes()),
        "nH": hex(&n_h),
        "m1": hex(&m1),
        "m2": hex(&m2),
        "m3": hex(&m3),
        "th2": hex(&th2),
        "th3": hex(&th3),
        "ecdh": hex(&shared),
        "k_d2h": hex(&keys.d2h),
        "k_h2d": hex(&keys.h2d),
        "channel_id": hex(&keys.channel_id),
        "resume": hex(&keys.resume),
        "fingerprint": fingerprint::words(&th3),
        "records": records,
    });
    if mode == Mode::Device {
        v["resumption"] = resumption(&mut dc, &mut hc, device_id);
        let first_h2d = v["records"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["dir"] == "h2d" && r["seq"] == 0)
            .map(|r| {
                HEXLOWER
                    .decode(r["record"].as_str().unwrap().as_bytes())
                    .unwrap()
            })
            .unwrap();
        let ephemerals = (&e_d_secret, n_d, &e_h_secret, n_h);
        v["rejected"] = rejected(&m1, &m2, &th3, ephemerals, &first_h2d);
    }
    if mode == Mode::Pairing {
        v["ticket"] = json!(hex(&ticket));
        v["pairing_tag"] = json!(local::pairing_tag(&ticket));
        let proof = pairing_proof(&device, &th3).unwrap();
        verify_pairing_proof(&device_id, device.verifying_key(), &th3, &proof).unwrap();
        v["pairing_proof"] = json!(hex(&proof));
    }
    v
}

/// What a device must refuse in place of the `device` handshake's M2, and what it must
/// accept: each `m2` answers the same M1, from the same `eD` and `nD`.
fn rejected(
    m1: &[u8],
    m2: &[u8],
    th3: &[u8; 32],
    (e_d, n_d, e_h, n_h): (&SecretKey, [u8; 32], &SecretKey, [u8; 32]),
    first_h2d: &[u8],
) -> Value {
    let host = signing("host");
    let device = signing("device");
    let device_id = id_of(device.verifying_key());
    let finish = |m2: &[u8]| {
        let eph = Ephemeral {
            secret: e_d.clone(),
            nonce: n_d,
        };
        let (d, again) =
            DeviceHandshake::start(Mode::Device, *host.verifying_key(), device_id, eph);
        assert_eq!(again, m1);
        d.finish(m2, DeviceAuth::Key(&device)).map(|(_, c)| c.th3)
    };
    let respond = |key: &SigningKey, m1: &[u8]| {
        let eph = Ephemeral {
            secret: e_h.clone(),
            nonce: n_h,
        };
        HostHandshake::respond(key, m1, eph).unwrap().1
    };
    assert_eq!(&finish(m2).unwrap(), th3);

    // The host's first record (`records`, h2d seq 0) sent back to the host as the device's
    // first: sealed under k_h2d, it can't be authenticated. Opened on a channel of the same
    // handshake that has received nothing yet; nothing new is sealed under these keys.
    {
        let eph = Ephemeral {
            secret: e_d.clone(),
            nonce: n_d,
        };
        let (d, _) = DeviceHandshake::start(Mode::Device, *host.verifying_key(), device_id, eph);
        let eph = Ephemeral {
            secret: e_h.clone(),
            nonce: n_h,
        };
        let (h, m2) = HostHandshake::respond(&host, m1, eph).unwrap();
        let (m3, _) = d.finish(&m2, DeviceAuth::Key(&device)).unwrap();
        let mut hc = h
            .finish(&m3, HostCheck::Key(device.verifying_key()))
            .unwrap();
        assert!(matches!(
            hc.open(first_h2d),
            Err(denrei_proto::ProtoError::Crypto)
        ));
    }

    // The other valid s of the same signature, n - s: it verifies, and TH3 is unchanged.
    let sig = p256::ecdsa::Signature::from_slice(&m2[98..162]).unwrap();
    let (r, s) = sig.split_scalars();
    let other = p256::ecdsa::Signature::from_scalars(r, -*s).unwrap();
    let mut alt = m2.to_vec();
    alt[98..162].copy_from_slice(&other.to_bytes());
    assert_ne!(alt, m2);
    assert_eq!(&finish(&alt).unwrap(), th3);

    // The host's answer to an M1 changed on the way: its sigH covers another TH2.
    let changes: [(&str, usize, Vec<u8>); 3] = [
        ("mode", 2, vec![Mode::Pairing as u8]),
        (
            "device_id",
            3,
            id_of(signing("other-device").verifying_key()).to_vec(),
        ),
        ("nD", 84, bytes32("other/nD").to_vec()),
    ];
    let mut changed = Vec::new();
    for (field, at, bytes) in changes {
        let mut m1x = m1.to_vec();
        m1x[at..at + bytes.len()].copy_from_slice(&bytes);
        let m2x = respond(&host, &m1x);
        assert!(finish(&m2x).is_err(), "{field}");
        changed.push(json!({"field": field, "m1": hex(&m1x), "m2": hex(&m2x)}));
    }
    // An answer signed by another host key.
    let other_host = respond(&signing("other-host"), m1);
    assert!(finish(&other_host).is_err());

    // A signed M2 whose eH isn't a valid uncompressed point.
    let e_h_pub = pub_bytes(&e_h.public_key().into());
    let bad_points = bad_points(&e_h_pub);
    let mut bad_eh = Vec::new();
    for (why, point) in &bad_points {
        let th2 = sha256(&[
            b"denrei-hs/1",
            &[Mode::Device as u8],
            &id_of(host.verifying_key()),
            &device_id,
            &m1[19..84],
            &n_d,
            point,
            &n_h,
        ]);
        let mut m2x = vec![0x02];
        m2x.extend_from_slice(point);
        m2x.extend_from_slice(&n_h);
        m2x.extend_from_slice(&sign(&host, &th2));
        assert!(finish(&m2x).is_err(), "{why}");
        bad_eh.push(json!({"why": why, "m2": hex(&m2x)}));
    }
    json!({
        "about": "Each m2 answers the device handshake's m1 (its eD_secret and nD). accept: the device finishes with the same th3. reject: the device refuses the m2.",
        "accept": [{"why": "the other s of sigH (n - s)", "m2": hex(&alt), "th3": hex(th3)}],
        "reject": {
            "changed_m1": changed,
            "other_host": hex(&other_host),
            "bad_eH": bad_eh,
        },
        "reflected_h2d": {
            "about": "The h2d record with seq 0 in `records`, given back to the host as the device's first record: it can't be authenticated, and closes the transport.",
            "record": hex(first_h2d),
        },
        "invalid_keys": invalid_keys(&bad_points, e_h),
    })
}

/// Keys every boundary refuses: only the 65-byte uncompressed form of a point on the curve
/// is a key.
fn invalid_keys(bad_points: &[(&str, [u8; 65])], key: &SecretKey) -> Vec<Value> {
    use p256::elliptic_curve::sec1::ToSec1Point as _;
    let point = key.public_key().to_sec1_point(true);
    let good = pub_bytes(&key.public_key().into());
    let mut out: Vec<Value> = bad_points
        .iter()
        .map(|(why, k)| json!({"why": why, "key": hex(k)}))
        .collect();
    out.push(json!({"why": "compressed", "key": hex(point.as_bytes())}));
    out.push(json!({"why": "no prefix", "key": hex(&good[1..])}));
    out.push(json!({"why": "the point at infinity", "key": "00"}));
    for k in &out {
        let k = HEXLOWER
            .decode(k["key"].as_str().unwrap().as_bytes())
            .unwrap();
        assert!(denrei_proto::ids::parse_pub(&k).is_err());
    }
    out
}

/// Encodings of a public key that travel in a 65-byte field but aren't an uncompressed
/// point on the curve.
fn bad_points(good: &[u8; 65]) -> Vec<(&'static str, [u8; 65])> {
    let mut hybrid = *good;
    hybrid[0] = 0x06 | (good[64] & 1);
    let mut off_curve = *good;
    off_curve[64] ^= 1;
    let mut zero = [0u8; 65];
    zero[0] = 0x04;
    let mut prefix = *good;
    prefix[0] = 0x02;
    vec![
        ("hybrid encoding", hybrid),
        ("not on the curve", off_curve),
        ("x = y = 0", zero),
        ("a compressed prefix", prefix),
    ]
}

/// After the exchange, a record in each direction is lost with the transport, and the
/// channel resumes on another: R1 to R4, the records each side sends again, and a gap after
/// it.
fn resumption(dc: &mut Channel, hc: &mut Channel, device_id: denrei_proto::ids::Id) -> Value {
    let lost_d = dc.seal(b"lost d2h").unwrap();
    let lost_h = hc.seal(b"lost h2d").unwrap();
    let (n_d, n_h) = (bytes32("resume/nD"), bytes32("resume/nH"));
    let (d, r1) = DeviceResume::start(dc, device_id, n_d);
    let (h, r2) = HostResume::respond(hc, &r1, n_h).unwrap();
    let (r3, next_h, confirm) = d.finish(dc, &r2).unwrap();
    let (next_d, r4) = h.finish(hc, &r3).unwrap();
    confirm.check(dc, &r4).unwrap();
    // Recomputed independently of the resumption code.
    let tr2 = sha256(&[
        b"denrei-resume/1",
        &device_id,
        &dc.channel_id,
        &n_d,
        &n_h,
        &next_h.to_be_bytes(),
    ]);
    let mac = |label: &[u8], parts: &[&[u8]]| {
        use hmac::{Hmac, KeyInit, Mac};
        let mut m = Hmac::<sha2::Sha256>::new_from_slice(&dc.resume).unwrap();
        m.update(label);
        for p in parts {
            m.update(p);
        }
        m.finalize().into_bytes().to_vec()
    };
    let mac_h = mac(b"denrei/1 resume host", &[&tr2]);
    let mac_d = mac(b"denrei/1 resume device", &[&tr2, &next_d.to_be_bytes()]);
    let mac_a = mac(b"denrei/1 resume done", &[&tr2, &next_d.to_be_bytes()]);
    assert_eq!(&r2[41..], mac_h.as_slice());
    assert_eq!(&r3[9..], mac_d.as_slice());
    assert_eq!(&r4[1..], mac_a.as_slice());
    let again_d = dc.resend(next_h).unwrap();
    let again_h = hc.resend(next_d).unwrap();
    assert_eq!(again_d, vec![lost_d.clone()]);
    assert_eq!(again_h, vec![lost_h.clone()]);
    assert_eq!(hc.open(&again_d[0]).unwrap().unwrap(), b"lost d2h");
    assert_eq!(dc.open(&again_h[0]).unwrap().unwrap(), b"lost h2d");
    // After the resumption, a record that skips one: authenticated, it is a gap; changed,
    // it can't be authenticated. Either closes only the transport, and the channel resumes.
    let _skipped = dc.seal(b"skipped").unwrap();
    let gap = dc.seal(b"after a gap").unwrap();
    let mut forged = gap.clone();
    let last = forged.len() - 1;
    forged[last] ^= 1;
    assert!(matches!(
        hc.open(&forged),
        Err(denrei_proto::ProtoError::Crypto)
    ));
    assert!(matches!(
        hc.open(&gap),
        Err(denrei_proto::ProtoError::OutOfOrder)
    ));
    assert!(denrei_proto::ProtoError::OutOfOrder.closes_transport());
    assert!(denrei_proto::ProtoError::Crypto.closes_transport());
    json!({
        "lost": [
            {"dir": "d2h", "plaintext": hex(b"lost d2h"), "record": hex(&lost_d)},
            {"dir": "h2d", "plaintext": hex(b"lost h2d"), "record": hex(&lost_h)},
        ],
        "nD": hex(&n_d),
        "nH": hex(&n_h),
        "next_h": next_h,
        "next_d": next_d,
        "r1": hex(&r1),
        "r2": hex(&r2),
        "r3": hex(&r3),
        "r4": hex(&r4),
        "tr2": hex(&tr2),
        "macH": hex(&mac_h),
        "macD": hex(&mac_d),
        "macA": hex(&mac_a),
        "resent_d2h": again_d.iter().map(|r| hex(r)).collect::<Vec<_>>(),
        "resent_h2d": again_h.iter().map(|r| hex(r)).collect::<Vec<_>>(),
        "gap_d2h": {"record": hex(&gap), "expect": "gap", "closes": "transport"},
        "forged_gap_d2h": {"record": hex(&forged), "expect": "unauthenticated", "closes": "transport"},
    })
}

/// Records in both directions, including a piggybacked ack.
fn exchange(dc: &mut Channel, hc: &mut Channel) -> Value {
    let mut out = Vec::new();
    let steps: [(&str, &[u8]); 4] = [
        ("d2h", br#"{"t":"hello"}"#),
        ("d2h", b"second"),
        ("h2d", b""),
        ("d2h", b"after ack"),
    ];
    for (dir, pt) in steps {
        let (from, to) = if dir == "d2h" {
            (&mut *dc, &mut *hc)
        } else {
            (&mut *hc, &mut *dc)
        };
        let rec = from.seal(pt).unwrap();
        assert_eq!(to.open(&rec).unwrap().as_deref(), Some(pt));
        out.push(json!({
            "dir": dir,
            "seq": u64::from_be_bytes(rec[1..9].try_into().unwrap()),
            "ack": u64::from_be_bytes(rec[9..17].try_into().unwrap()),
            "plaintext": hex(pt),
            "record": hex(&rec),
        }));
    }
    json!(out)
}

fn sealed_vectors() -> Value {
    let host = signing("host");
    let device = signing("device");
    let (host_id, device_id) = (id_of(host.verifying_key()), id_of(device.verifying_key()));
    let host_box = secret("host/box");
    let device_box = secret("device/box");
    let cases = [
        (
            Kind::Command,
            "command",
            &device,
            &host_box,
            br#"{"op":"approval.decide","n":3}"#.as_slice(),
        ),
        (
            Kind::Push,
            "push",
            &host,
            &device_box,
            br#"{"t":"approval","n":3}"#.as_slice(),
        ),
    ];
    let mut out = Vec::new();
    for (kind, name, signer, recipient, payload) in cases {
        let mut rng = TestRng::new(&format!("sealed/{name}"));
        let sealed = sealed::seal(
            kind,
            &host_id,
            &device_id,
            signer,
            &box_public(recipient),
            payload,
            &mut rng,
        )
        .unwrap();
        let opened = sealed::open(
            kind,
            &host_id,
            &device_id,
            signer.verifying_key(),
            &recipient.to_bytes(),
            &sealed,
        )
        .unwrap();
        assert_eq!(opened, payload);
        // An `enc` that isn't a valid uncompressed point is refused, whatever follows it.
        let enc: [u8; 65] = sealed[..65].try_into().unwrap();
        for (why, bad) in bad_points(&enc) {
            let mut x = sealed.clone();
            x[..65].copy_from_slice(&bad);
            let r = sealed::open(
                kind,
                &host_id,
                &device_id,
                signer.verifying_key(),
                &recipient.to_bytes(),
                &x,
            );
            assert!(r.is_err(), "{why}");
        }
        out.push(json!({
            "kind": name,
            "info": hex(&sealed::info(kind, &host_id, &device_id)),
            "sender": if kind == Kind::Command { "device" } else { "host" },
            "recipient_box_secret": hex(&recipient.to_bytes()),
            "recipient_box_public": hex(&box_public(recipient)),
            "payload": hex(payload),
            "sealed": hex(&sealed),
        }));
    }
    json!(out)
}

fn local_vectors() -> Value {
    let key = bytes32("discovery");
    let tags: Vec<Value> = [0u64, 20_000, 20_001]
        .iter()
        .map(|&day| json!({"day": day, "tag": local::discovery_tag(&key, day)}))
        .collect();
    let frames: Vec<Value> = [&b""[..], b"\x01m1"]
        .iter()
        .map(|p| json!({"payload": hex(p), "frame": hex(&local::encode_frame(p).unwrap())}))
        .collect();
    json!({
        "discovery_key": hex(&key),
        "tags": tags,
        "frames": frames,
        "max_frame": local::MAX_FRAME,
        "invalid_headers": [hex(&((local::MAX_FRAME + 1) as u32).to_be_bytes())],
    })
}

fn check_invalid_headers(v: &Value) {
    for f in v["local"]["invalid_headers"].as_array().unwrap() {
        let bytes = HEXLOWER.decode(f.as_str().unwrap().as_bytes()).unwrap();
        assert!(local::frame_len(bytes.try_into().unwrap()).is_err());
    }
}

/// The compact `ice` object, candidate strings and their classes, and data channel
/// fragments (docs/spec/05-protocol.md#signaling-messages, docs/spec/04-transport.md#ice).
fn rtc_vectors() -> Value {
    let ice = Ice {
        ufrag: "aBcD1234".into(),
        pwd: "zYxW+/0987abcdefghijKLmn".into(),
        fingerprint: bytes32("rtc-fingerprint"),
        candidates: vec![
            "3854125057 1 1694498815 8.8.4.4 61000 srflx".into(),
            "2191467233 1 1694498815 2606:4700:4700::1111 50001 host".into(),
            "1052453380 1 2130706431 8.8.8.8 50000 host".into(),
        ],
    };
    let candidates: Vec<Value> = ice
        .candidates
        .iter()
        .map(String::as_str)
        .chain(["7 1 2130706431 192.168.1.20 50000 host"])
        .map(|s| {
            let c = Candidate::parse(s).unwrap();
            assert_eq!(c.to_string(), s);
            json!({
                "string": s,
                "foundation": c.foundation,
                "component": c.component,
                "priority": c.priority,
                "ip": c.addr.ip().to_string(),
                "port": c.addr.port(),
                "type": c.kind.as_str(),
                "signaled": c.is_signaled_class(),
            })
        })
        .collect();
    let base = ice.to_value();
    let with = |k: &str, v: Value| {
        let mut x = base.clone();
        x[k] = v;
        x
    };
    let invalid_ice = vec![
        with("u", json!("abc")),
        with("u", json!("a".repeat(33))),
        with("u", json!("abc-")),
        with("p", json!("a".repeat(21))),
        with("p", json!("a".repeat(65))),
        with("fp", json!(b64(&[0; 31]))),
        with("fp", json!(hex(&[0; 32]))),
        with("c", json!(vec!["1 1 1 8.8.8.8 1 host"; 9])),
        with("c", json!(["1 1 1 8.8.8.8 1 relay"])),
        json!({"u": "aBcD1234", "p": "zYxW+/0987abcdefghijKLmn", "c": []}),
    ];
    let invalid_candidates = [
        "1 1 1 8.8.8.8 1",
        "1 1 1 8.8.8.8 1 host 0.0.0.0 0",
        "1 2 1 8.8.8.8 1 host",
        "1 1 0 8.8.8.8 1 host",
        "1 1 4294967296 8.8.8.8 1 host",
        "1 1 01 8.8.8.8 1 host",
        "1 1 1 8.8.8.8 0 host",
        "1 1 1 8.8.8.8 65536 host",
        "1 1 1 8.8.8.8 1 prflx",
        "1 1 1 fe80::1%en0 1 host",
        "1 1 1 example.com 1 host",
        "a_b 1 1 8.8.8.8 1 host",
    ];
    let classes: Vec<Value> = [
        "8.8.8.8",
        "100.128.0.1",
        "2606:4700:4700::1111",
        "10.0.0.1",
        "172.16.0.1",
        "192.168.0.1",
        "100.64.0.1",
        "127.0.0.1",
        "169.254.0.1",
        "0.0.0.0",
        "255.255.255.255",
        "224.0.0.1",
        "192.0.2.1",
        "::1",
        "::ffff:8.8.8.8",
        "fd00::1",
        "fe80::1",
        "ff02::1",
        "2001:db8::1",
        "192.0.0.9",
        "192.31.196.1",
        "192.52.193.1",
        "192.175.48.1",
        "198.18.0.1",
        "2001:3::1",
        "2001:20::1",
        "2002:808:808::1",
        "2620:4f:8000::1",
        "2620:4f:8001::1",
        "3fff::1",
    ]
    .iter()
    .map(|ip| json!({"ip": ip, "signaled": rtc::is_signaled_ip(ip.parse().unwrap())}))
    .collect();
    // Frames whose byte i is i % 251, split into messages.
    let frames: Vec<Value> = [0usize, 1, 65535, 65536, 131070, 131071, local::MAX_FRAME]
        .iter()
        .map(|&len| {
            let frame: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let msgs = rtc::split(&frame);
            let mut r = Reassembler::default();
            let now = std::time::Instant::now();
            let mut out = None;
            for m in &msgs {
                out = r.push(m, now).unwrap();
            }
            assert_eq!(out.unwrap(), frame);
            let m: Vec<Value> = msgs
                .iter()
                .map(|m| json!({"flags": m[0], "len": m.len()}))
                .collect();
            json!({"len": len, "messages": m})
        })
        .collect();
    let small: Vec<Value> = [&b""[..], b"\x01m1"]
        .iter()
        .map(|f| json!({"frame": hex(f), "messages": rtc::split(f).iter().map(|m| hex(m)).collect::<Vec<_>>()}))
        .collect();
    let invalid_sequences: Vec<Vec<String>> = [
        vec![vec![0x00, 1]],
        vec![vec![0x01, 1]],
        vec![vec![0x06]],
        vec![vec![0x82]],
        vec![vec![]],
        vec![vec![0x03, 1], vec![0x02, 2]],
    ]
    .iter()
    .map(|seq| seq.iter().map(|m| hex(m)).collect())
    .collect();
    json!({
        "ice": {"object": base, "json": ice.to_json()},
        "candidates": candidates,
        "invalid_ice": invalid_ice,
        "invalid_candidates": invalid_candidates,
        "classes": classes,
        "fragments": {
            "max_message": rtc::MAX_MESSAGE,
            "flag_more": rtc::FLAG_MORE,
            "flag_first": rtc::FLAG_FIRST,
            "pattern": "byte i of a frame is i % 251",
            "frames": frames,
            "small": small,
            "invalid_sequences": invalid_sequences,
        },
    })
}

/// Checks what only the file can say: the invalid inputs fail, the valid ones round-trip.
fn check_rtc(v: &Value) {
    let r = &v["rtc"];
    let ice = Ice::from_value(&r["ice"]["object"]).unwrap();
    assert_eq!(
        Ice::parse(r["ice"]["json"].as_str().unwrap().as_bytes()).unwrap(),
        ice
    );
    for c in r["candidates"].as_array().unwrap() {
        let p = Candidate::parse(c["string"].as_str().unwrap()).unwrap();
        assert_eq!(p.priority as u64, c["priority"].as_u64().unwrap());
        assert_eq!(p.is_signaled_class(), c["signaled"].as_bool().unwrap());
    }
    for bad in r["invalid_ice"].as_array().unwrap() {
        assert!(Ice::from_value(bad).is_err(), "{bad}");
    }
    for bad in r["invalid_candidates"].as_array().unwrap() {
        assert!(Candidate::parse(bad.as_str().unwrap()).is_err(), "{bad}");
    }
    let now = std::time::Instant::now();
    for seq in r["fragments"]["invalid_sequences"].as_array().unwrap() {
        let mut re = Reassembler::default();
        let res: Result<Vec<_>, _> = seq
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                re.push(
                    &HEXLOWER.decode(m.as_str().unwrap().as_bytes()).unwrap(),
                    now,
                )
            })
            .collect();
        assert!(res.is_err(), "{seq}");
    }
}

/// The relay (docs/spec/04-transport.md#relay): a device's grant, a pairing link's grant
/// from the ticket's relay key, a relay request, the host's proof on its connection, and a
/// `pair.offer` proof.
fn relay_vectors() -> Value {
    use denrei_proto::relay::{self, RelayBody};
    let host = signing("host");
    let device = signing("device");
    let t = 1_765_700_000u64;
    let grant = relay::issue_grant(
        &host,
        device.verifying_key(),
        relay::Purpose::Peer,
        t + relay::GRANT_LIFETIME,
    )
    .unwrap();
    let ticket = bytes32("ticket");
    let pair_key = relay::pair_relay_key(&ticket);
    let pair_grant = relay::issue_grant(
        &host,
        pair_key.verifying_key(),
        relay::Purpose::Pair,
        t + 300,
    )
    .unwrap();
    let device_id = id_of(device.verifying_key());
    let message = relay::relay_message(&device_id, b"sealed message");
    let id: [u8; 16] = bytes32("relay-request-id")[..16].try_into().unwrap();
    let body = RelayBody::new(&device, grant.clone(), id, t, message.clone()).unwrap();
    let origin = "gateway.example.com";
    let nonce = bytes32("relay-nonce");
    let auth = relay::host_auth_message(origin, &nonce).unwrap();
    let auth_sig = sign(&host, &auth);

    let attempt = &bytes32("attempt")[..16];
    let device_box = box_public(&secret("device/box"));
    let device_sign = pub_bytes(device.verifying_key());
    let offer_proof = {
        use hmac::{Hmac, KeyInit, Mac};
        let mut m = Hmac::<sha2::Sha256>::new_from_slice(&ticket).unwrap();
        for part in [
            &b"denrei-pair-offer/2"[..],
            attempt,
            &device_sign,
            &device_box,
        ] {
            m.update(part);
        }
        m.finalize().into_bytes().to_vec()
    };

    // Checked as a reader would.
    let opened = relay::open_grant(&grant).unwrap();
    assert_eq!(opened.sender, b64(&device_sign));
    let r: relay::RequestBody = body
        .request
        .open(device.verifying_key(), relay::CTX_RELAY_REQUEST)
        .unwrap();
    assert_eq!(r.grant, grant.sig);
    assert_eq!(relay::read_relay_message(&message).unwrap().0, device_id);
    verify(host.verifying_key(), &auth, &auth_sig).unwrap();

    json!({
        "grant": serde_json::to_value(&grant).unwrap(),
        "grant_json": String::from_utf8(unb64(&grant.body).unwrap()).unwrap(),
        "pair_relay": {
            "ticket": hex(&ticket),
            "secret": hex(&pair_key.to_bytes()),
            "public": hex(&pub_bytes(pair_key.verifying_key())),
        },
        "pair_grant": serde_json::to_value(&pair_grant).unwrap(),
        "pair_grant_json": String::from_utf8(unb64(&pair_grant.body).unwrap()).unwrap(),
        "message": message,
        "body": serde_json::to_value(&body).unwrap(),
        "request_json": String::from_utf8(unb64(&body.request.body).unwrap()).unwrap(),
        "host_auth": {
            "origin": origin, "nonce": hex(&nonce),
            "message": hex(&auth), "sig": b64(&auth_sig),
        },
        "pair_offer": {
            "ticket": hex(&ticket),
            "ticket_hash": hex(&sha256(&[&ticket])),
            "attempt": hex(attempt),
            "sign_key": hex(&device_sign),
            "box_key": hex(&device_box),
            "proof": hex(&offer_proof),
        },
    })
}

/// The notification objects, as the device, the host and the gateway make and read them.
fn notify_vectors() -> Value {
    use denrei_proto::notify::{self, *};
    let (host, device, hub) = (signing("host"), signing("device"), signing("hub"));
    let (host_id, device_id) = (id_of(host.verifying_key()), id_of(device.verifying_key()));
    let (gateway, key) = (secret("gateway/notify"), secret("device/notify"));
    let public = |k: &SigningKey| b64(&pub_bytes(k.verifying_key()));
    let t = 1_765_700_000u64;
    let mut rng = TestRng::new("notify");
    let token = bytes32("apns-token");
    let address = AddressBody {
        v: 1,
        device: public(&device),
        host: public(&host),
        enrollment: 1_765_600_000_000,
        service: Service::Apns,
        app: "app.example".into(),
        env: Some(Environment::Development),
        token: seal_token(
            &box_public(&gateway),
            device.verifying_key(),
            &token,
            &mut rng,
        )
        .unwrap(),
        hubs: vec![HubRef {
            host: public(&hub),
            enrollment: 1_765_500_000_000,
        }],
        expires: t + ADDRESS_LIFETIME,
    };
    let signed = Signed::seal(&device, CTX_ADDRESS, &address).unwrap();
    let id: [u8; 16] = bytes32("notify-request-id")[..16].try_into().unwrap();
    let content = Content {
        event: b64(&bytes32("notify-event")[..16]),
        t,
        enrollment: address.enrollment,
        s: "claude:6f1e2a3b-0000-4000-8000-000000000000".into(),
        reason: Reason::Approval,
        title: Some("Fix the “login” tests".into()),
    };
    let message = seal_content(
        &host_id,
        &device_id,
        &host,
        &box_public(&key),
        &content,
        &mut rng,
    )
    .unwrap();
    let replaces: [u8; 16] = bytes32("notify-replaces")[..16].try_into().unwrap();
    let body = NotifyBody::new(&host, signed.clone(), id, t, &replaces, message.clone()).unwrap();
    body.check(t).unwrap();
    assert_eq!(open_token(&gateway.to_bytes(), &address).unwrap(), token);
    let text = |s: &Signed| String::from_utf8(unb64(&s.body).unwrap()).unwrap();
    // The same for an Android device.
    let installation = "cFcmInstallation0000id";
    let fcm = AddressBody {
        service: Service::Fcm,
        env: None,
        token: seal_token(
            &box_public(&gateway),
            device.verifying_key(),
            installation.as_bytes(),
            &mut rng,
        )
        .unwrap(),
        ..address.clone()
    };
    let fcm_signed = Signed::seal(&device, CTX_ADDRESS, &fcm).unwrap();
    let fcm_body =
        NotifyBody::new(&host, fcm_signed.clone(), id, t, &replaces, message.clone()).unwrap();
    fcm_body.check(t).unwrap();
    json!({
        "now": t,
        "fcm": {
            "installation": installation,
            "address_json": text(&fcm_signed),
            "body": fcm_body,
        },
        "gateway_secret": hex(&gateway.to_bytes()),
        "gateway_public": hex(&box_public(&gateway)),
        "token": hex(&token),
        "token_info": hex(&notify::token_info(&address.device).unwrap()),
        "address": signed,
        "address_json": text(&signed),
        "content": {
            "info": hex(&sealed::info(Kind::Notify, &host_id, &device_id)),
            "notify_secret": hex(&key.to_bytes()),
            "notify_public": hex(&box_public(&key)),
            "message": message,
            "json": serde_json::to_string(&content).unwrap(),
        },
        "body": body,
        "request_json": text(&body.request),
        "host_id": encode_id(&host_id),
    })
}

/// Application messages whose fields both sides must read and write alike: each one as the
/// daemon writes it, from its types.
fn message_vectors() -> Value {
    use denrei_proto::{
        Agent, AgentModel, AppInfo, AtMac, BackgroundTask, BatteryUsage, ClientMessage, Command,
        CommandOp, CommandResult, CommandsList, Conversation, DiskUsage, Event, EventBody, FileRef,
        Fit, Hello, HostInfo, LaunchHistory, LaunchInfo, LaunchModels, LaunchRef, LaunchSettings,
        LaunchState, LogItem, MIN_REVISION, MemoryUsage, NoticeLevel, NotifyHub, Origin,
        PromptCommand, PromptState, REVISION, Refused, Resume, ServerMessage, SessionStatus,
        SessionSummary, SidePartial, SideState, SlashCommand, Subagent, Surface, TakeOver,
        TaskInfo, TaskLog, TaskOutput, TasksList, Text, TurnState, Usage, Want, Welcome,
    };
    let cmd = |op: CommandOp| {
        serde_json::to_value(ClientMessage::Cmd(Command {
            id: Some("7".into()),
            command_id: "0193b2c4-0000-7000-8000-000000000001".into(),
            sent_at: 1_765_700_000_123,
            op,
        }))
        .unwrap()
    };
    let side = |seq: i64,
                state: SideState,
                question: Option<&str>,
                answer: Option<&str>,
                why: Option<Text>| {
        let (reason, detail) = why.map(Text::into_parts).unzip();
        serde_json::to_value(ServerMessage::Event(Event {
            s: "codex:019b2c4d-0000-7000-8000-000000000002".into(),
            seq,
            at: 1_765_700_001_100,
            body: EventBody::SideUpdated {
                side: "5f0c1a3e-0000-4000-8000-000000000001".into(),
                command_id: "0193b2c4-0000-7000-8000-000000000005".into(),
                state,
                question: question.map(str::to_owned),
                answer: answer.map(str::to_owned),
                reason,
                detail: detail.flatten(),
            },
        }))
        .unwrap()
    };
    let models_result = |data: LaunchModels| {
        serde_json::to_value(ServerMessage::Result(CommandResult {
            id: Some("7".into()),
            data: serde_json::to_value(data).ok(),
            ..CommandResult::ok("0193b2c4-0000-7000-8000-000000000001", None)
        }))
        .unwrap()
    };
    let chosen = LaunchSettings {
        model: Some("opus".into()),
        effort: Some("high".into()),
        mode: Some("plan".into()),
    };
    let session = |launch: LaunchRef| {
        serde_json::to_value(ServerMessage::Event(Event {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            seq: 12,
            at: 1_765_700_000_456,
            body: EventBody::SessionUpdated(SessionSummary {
                id: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
                agent: Agent::Claude,
                cwd: "/Users/u/src/my-repo".into(),
                label: None,
                title: Some("write the release notes".into()),
                surface: Surface::Launched,
                rc: true,
                status: SessionStatus::Active,
                turn: TurnState::Idle,
                turn_gen: 41,
                aside: false,
                turn_at_mac: false,
                synced: true,
                queue: 1,
                last_seq: 12,
                launch: Some(launch),
                background: vec![],
                subagents: vec![],
            }),
        }))
        .unwrap()
    };
    json!({
        // The revisions each side speaks (docs/spec/05-protocol.md#versions-and-compatibility):
        // a `hello` and a `welcome` that give them, and the daemon's refusal of an app that is
        // too old for it.
        "hello_revisions": serde_json::to_value(ClientMessage::Hello(Hello {
            app: AppInfo {
                version: "1.0.0".into(),
                build: Some(12),
            },
            clock: 1_765_700_000_123,
            resume: Resume::default(),
            want: Want { history: 200 },
            rev: Some(REVISION),
            min_rev: Some(MIN_REVISION),
        }))
        .unwrap(),
        "welcome_revisions": serde_json::to_value(ServerMessage::Welcome(Welcome {
            host: HostInfo {
                name: "my-mac".into(),
                version: "0.1.0".into(),
                grant: None,
                discovery_key: None,
                discovery_epoch: None,
                enrollment: None,
                internet: None,
                hub: None,
                addrs: Vec::new(),
                side_chat: Some(true),
                prompt_cancel: Some(true),
                video_bytes: Some(52_428_800),
                notify: Some(true),
                hub_notify: Some(true),
            },
            clock: 1_765_700_000_456,
            sessions: vec![],
            launches: vec![],
            gaps: Default::default(),
            rev: Some(REVISION),
            min_rev: Some(MIN_REVISION),
        }))
        .unwrap(),
        "welcome_local_only": serde_json::to_value(ServerMessage::Welcome(Welcome {
            host: HostInfo {
                name: "my-mac".into(),
                version: "0.1.0".into(),
                grant: None,
                discovery_key: None,
                discovery_epoch: None,
                enrollment: None,
                internet: Some(false),
                hub: None,
                addrs: Vec::new(),
                side_chat: None,
                prompt_cancel: None,
                video_bytes: None,
                notify: None,
                hub_notify: None,
            },
            clock: 1_765_700_000_456,
            sessions: vec![],
            launches: vec![],
            gaps: Default::default(),
            rev: Some(REVISION),
            min_rev: Some(MIN_REVISION),
        }))
        .unwrap(),
        "refused_app_too_old": serde_json::to_value(ServerMessage::Refused(
            Refused::of(Fit::PeerTooOld).unwrap(),
        ))
        .unwrap(),
        "refused_mac_too_old": serde_json::to_value(ServerMessage::Refused(
            Refused::of(Fit::PeerTooNew).unwrap(),
        ))
        .unwrap(),
        "launch_start": cmd(CommandOp::LaunchStart {
            agent: Agent::Claude,
            path: "/Users/u/src/my-repo".into(),
            worktree: false,
            prompt: Some("write the release notes".into()),
            attachments: vec![],
            model: chosen.model.clone(),
            effort: chosen.effort.clone(),
            mode: chosen.mode.clone(),
            resume: None,
            take_over: None,
            copy: false,
            read: false,
        }),
        "launch_start_defaults": cmd(CommandOp::LaunchStart {
            agent: Agent::Codex,
            path: "/Users/u/src/my-repo".into(),
            worktree: true,
            prompt: None,
            attachments: vec![],
            model: None,
            effort: None,
            mode: None,
            resume: None,
            take_over: None,
            copy: false,
            read: false,
        }),
        // Continues a past conversation (`id` of a `launch.history` entry).
        "launch_start_resume": cmd(CommandOp::LaunchStart {
            agent: Agent::Claude,
            path: "/Users/u/src/my-repo".into(),
            worktree: false,
            prompt: Some("now the changelog".into()),
            attachments: vec![],
            model: None,
            effort: None,
            mode: None,
            resume: Some("b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into()),
            take_over: Some(TakeOver {
                hold: "q3ZkX0pXb1mY2tq0b1cJ5g".into(),
                interrupt: false,
                when_idle: true,
            }),
            copy: false,
            read: false,
        }),
        // Opens one that is open at the Mac as it is there, to be read.
        "launch_start_read": cmd(CommandOp::LaunchStart {
            agent: Agent::Claude,
            path: "/Users/u/src/my-repo".into(),
            worktree: false,
            prompt: None,
            attachments: vec![],
            model: None,
            effort: None,
            mode: None,
            resume: Some("b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into()),
            take_over: None,
            copy: false,
            read: true,
        }),
        // Goes on in a copy of one another Codex at the Mac has open.
        "launch_start_copy": cmd(CommandOp::LaunchStart {
            agent: Agent::Codex,
            path: "/Users/u/src/my-repo".into(),
            worktree: false,
            prompt: Some("now the changelog".into()),
            attachments: vec![],
            model: None,
            effort: None,
            mode: Some("manual".into()),
            resume: Some("019b2c4d-0000-7000-8000-000000000002".into()),
            take_over: None,
            copy: true,
            read: false,
        }),
        "launch_history": cmd(CommandOp::LaunchHistory {
            agent: Agent::Codex,
            path: "/Users/u/src/my-repo".into(),
            cursor: Some("1797898867|019b2c4d-0000-7000-8000-000000000002".into()),
        }),
        "launch_history_result": serde_json::to_value(ServerMessage::Result(CommandResult {
            id: Some("7".into()),
            data: serde_json::to_value(LaunchHistory {
                conversations: vec![
                    Conversation {
                        id: "019b2c4d-0000-7000-8000-000000000002".into(),
                        title: Some("Fix the login bug".into()),
                        updated_at: 1_765_700_000_000,
                        running: false,
                        at_mac: false,
                        mac: None,
                        session: Some("codex:019b2c4d-0000-7000-8000-000000000002".into()),
                    },
                    Conversation {
                        id: "019b2c4d-0000-7000-8000-000000000003".into(),
                        title: None,
                        updated_at: 1_765_600_000_000,
                        running: true,
                        at_mac: true,
                        mac: Some(AtMac {
                            place: "claude_app".into(),
                            state: "busy".into(),
                            read: true,
                            ..Default::default()
                        }),
                        session: None,
                    },
                    Conversation {
                        id: "019b2c4d-0000-7000-8000-000000000004".into(),
                        title: Some("Speed up the build".into()),
                        updated_at: 1_765_500_000_000,
                        running: true,
                        at_mac: true,
                        mac: Some(AtMac {
                            place: "codex_app".into(),
                            state: "busy".into(),
                            app: Some("ChatGPT".into()),
                            copy: true,
                            ..Default::default()
                        }),
                        session: None,
                    },
                ],
                cursor: Some("1765600000|019b2c4d-0000-7000-8000-000000000003".into()),
            })
            .ok(),
            ..CommandResult::ok("0193b2c4-0000-7000-8000-000000000001", None)
        }))
        .unwrap(),
        "launch_settings": cmd(CommandOp::LaunchSettings {
            s: "codex:019b2c4d-0000-7000-8000-000000000002".into(),
            model: Some("gpt-5.2-codex".into()),
            effort: Some("xhigh".into()),
            mode: None,
            keep: vec![],
        }),
        // The model alone: the effort and the mode stay as the Mac has them.
        "launch_settings_keep": cmd(CommandOp::LaunchSettings {
            s: "claude:019b2c4d-0000-7000-8000-000000000002".into(),
            model: Some("opus".into()),
            effort: Some("high".into()),
            mode: Some("plan".into()),
            keep: vec!["effort".into(), "mode".into()],
        }),
        // A Codex session's permission mode.
        "launch_settings_codex_mode": cmd(CommandOp::LaunchSettings {
            s: "codex:019b2c4d-0000-7000-8000-000000000002".into(),
            model: Some("gpt-5.2-codex".into()),
            effort: None,
            mode: Some("auto".into()),
            keep: vec![],
        }),
        "launch_models": cmd(CommandOp::LaunchModels {
            agent: Agent::Codex,
        }),
        "launch_defaults": cmd(CommandOp::LaunchDefaults {
            agent: Agent::Claude,
            path: Some("/Users/u/src/my-repo".into()),
        }),
        "launch_defaults_anywhere": cmd(CommandOp::LaunchDefaults {
            agent: Agent::Codex,
            path: None,
        }),
        // Its answer: the first model with all its fields, the second without a default,
        // the third with no effort levels.
        "launch_models_result": models_result(LaunchModels {
            models: vec![
                    AgentModel {
                        model: "gpt-5.2-codex".into(),
                        name: "GPT-5.2-Codex".into(),
                        default_effort: Some("medium".into()),
                        efforts: vec![
                            "low".into(),
                            "medium".into(),
                            "high".into(),
                            "xhigh".into(),
                            "persistent".into(),
                        ],
                        default: false,
                        older: false,
                    },
                    AgentModel {
                        model: "gpt-5.2".into(),
                        name: "GPT-5.2".into(),
                        default_effort: None,
                        efforts: vec!["low".into(), "high".into()],
                        default: false,
                        older: false,
                    },
                    AgentModel {
                        model: "gpt-5.2-mini".into(),
                        name: "GPT-5.2-Mini".into(),
                        default_effort: None,
                        efforts: vec![],
                        default: false,
                        older: false,
                    },
                ],
            permission_modes: ["manual", "plan", "auto"].map(String::from).to_vec(),
            resume: true,
            copy: true,
        }),
        // Claude Code's list, as the daemon has it.
        "launch_models_claude_result": models_result(LaunchModels {
            models: vec![AgentModel {
                model: "claude-opus-5-5".into(),
                name: "Opus 5.5".into(),
                default_effort: None,
                efforts: ["low", "medium", "high", "xhigh", "max"]
                    .map(String::from)
                    .to_vec(),
                default: false,
                older: false,
            }],
            permission_modes: ["manual", "acceptEdits", "plan", "auto", "dontAsk"]
                .map(String::from)
                .to_vec(),
            resume: true,
            copy: false,
        }),
        // Claude Code's own list, with the model its `default` entry resolves to marked, and an
        // earlier one.
        "launch_models_claude_default_result": models_result(LaunchModels {
            models: vec![
                AgentModel {
                    model: "claude-opus-5-5".into(),
                    name: "Opus 5.5".into(),
                    default_effort: None,
                    efforts: vec!["low".into(), "high".into()],
                    default: true,
                    older: false,
                },
                AgentModel {
                    model: "claude-sonnet-5-5".into(),
                    name: "Sonnet 5.5".into(),
                    default_effort: None,
                    efforts: vec!["low".into()],
                    default: false,
                    older: true,
                },
            ],
            permission_modes: vec![],
            resume: false,
            copy: false,
        }),
        "session_restarting": session(LaunchRef {
            id: "k3v7q2xa".into(),
            attach_hint: Some("claude --resume b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into()),
            settings: chosen.clone(),
            restarting: true,
            restart_reason: Some("settings".into()),
            held: Some("daemon".into()),
            mac: None,
            archived: false,
            model: None,
            effort: None,
            mode: None,
        }),
        "session_compacting": session(LaunchRef {
            id: "k3v7q2xa".into(),
            attach_hint: Some("claude --resume b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into()),
            settings: chosen.clone(),
            restarting: true,
            restart_reason: Some("compact".into()),
            held: Some("daemon".into()),
            mac: None,
            archived: false,
            model: None,
            effort: None,
            mode: None,
        }),
        "session_defaults": session(LaunchRef {
            id: "k3v7q2xa".into(),
            attach_hint: Some("claude --resume b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into()),
            settings: LaunchSettings::default(),
            restarting: false,
            restart_reason: None,
            held: Some("released".into()),
            mac: None,
            archived: false,
            model: Some("claude-opus-5-6".into()),
            effort: Some("high".into()),
            mode: Some("auto".into()),
        }),
        "session_at_mac": session(LaunchRef {
            id: "k3v7q2xa".into(),
            attach_hint: None,
            settings: LaunchSettings::default(),
            restarting: false,
            restart_reason: None,
            held: Some("mac".into()),
            mac: Some(Box::new(AtMac {
                place: "terminal".into(),
                state: "waiting".into(),
                since: Some(1_765_700_000_000),
                take_over: true,
                hold: Some("q3ZkX0pXb1mY2tq0b1cJ5g".into()),
                remote: true,
                ..Default::default()
            })),
            archived: false,
            model: Some("claude-opus-5-6".into()),
            effort: None,
            mode: None,
        }),
        "session_archived": session(LaunchRef {
            id: "k3v7q2xa".into(),
            attach_hint: None,
            settings: LaunchSettings::default(),
            restarting: false,
            restart_reason: None,
            held: None,
            mac: None,
            archived: true,
            model: None,
            effort: None,
            mode: None,
        }),
        // A session with a background subagent and a background shell running, after its turn
        // ended.
        "session_running": serde_json::to_value(ServerMessage::Event(Event {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            seq: 13,
            at: 1_765_700_000_456,
            body: EventBody::SessionUpdated(SessionSummary {
                id: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
                agent: Agent::Claude,
                cwd: "/Users/u/src/my-repo".into(),
                label: None,
                title: None,
                surface: Surface::Terminal,
                rc: true,
                status: SessionStatus::Active,
                turn: TurnState::AwaitingApproval,
                turn_gen: 42,
                aside: true,
                turn_at_mac: true,
                synced: true,
                queue: 0,
                last_seq: 13,
                launch: None,
                background: vec![
                    BackgroundTask {
                        id: "a1e745a84c9b23f96".into(),
                        kind: "subagent".into(),
                        description: "Look for the config loader".into(),
                        agent_type: Some("Explore".into()),
                        by: Some("mac".into()),
                    },
                    BackgroundTask {
                        id: "b5k2x9".into(),
                        kind: "shell".into(),
                        description: "npm run dev".into(),
                        agent_type: None,
                        by: None,
                    },
                ],
                subagents: vec![Subagent {
                    id: "a1e745a84c9b23f96".into(),
                    agent_type: Some("Explore".into()),
                }],
            }),
        }))
        .unwrap(),
        // A device's instruction as delivered, and its state, under the same command_id.
        "message_user_device": serde_json::to_value(ServerMessage::Event(Event {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            seq: 13,
            at: 1_765_700_000_500,
            body: EventBody::MessageUser {
                origin: Origin::Device,
                device: Some("q4mzz3v5ud6wq7xqk2lnbfjpxm".into()),
                command_id: Some("0193b2c4-0000-7000-8000-000000000001".into()),
                text: "run the tests".into(),
                attachments: vec![],
                command: None,
            },
        }))
        .unwrap(),
        // The Mac's use (docs/spec/05-protocol.md#hostusage).
        "host_usage": cmd(CommandOp::HostUsage {}),
        "host_usage_result": serde_json::to_value(ServerMessage::Result(CommandResult {
            id: Some("11".into()),
            data: serde_json::to_value(Usage {
                cpu: Some(0.24),
                memory: MemoryUsage {
                    used: 11_703_000_000,
                    total: 17_179_869_184,
                },
                disk: Some(DiskUsage {
                    free: 95_000_000_000,
                    total: 494_384_795_648,
                }),
                battery: Some(BatteryUsage {
                    charge: 0.58,
                    plugged_in: true,
                    charging: true,
                }),
            })
            .ok(),
            ..CommandResult::ok("0193b2c4-0000-7000-8000-000000000006", None)
        }))
        .unwrap(),
        // Background tasks (docs/spec/05-protocol.md#background-tasks).
        "tasks_list": cmd(CommandOp::TasksList {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
        }),
        "tasks_list_result": serde_json::to_value(ServerMessage::Result(CommandResult {
            id: Some("8".into()),
            data: serde_json::to_value(TasksList {
                tasks: vec![
                    TaskInfo {
                        id: "b6u4pbyg1".into(),
                        kind: "shell".into(),
                        state: "running".into(),
                        title: "Start the dev server".into(),
                        command: Some("npm run dev".into()),
                        started_at: Some(1_765_700_000_000),
                        can_stop: true,
                        ..TaskInfo::default()
                    },
                    TaskInfo {
                        id: "a5e462e0472933f12".into(),
                        kind: "subagent".into(),
                        state: "running".into(),
                        title: "Find the parser".into(),
                        started_at: Some(1_765_700_000_000),
                        can_stop: true,
                        calls: Some(12),
                        tool: Some("Grep".into()),
                        ..TaskInfo::default()
                    },
                    TaskInfo {
                        id: "exec-1".into(),
                        kind: "shell".into(),
                        state: "running".into(),
                        title: "make watch".into(),
                        by: Some("mac".into()),
                        can_stop: true,
                        ..TaskInfo::default()
                    },
                    TaskInfo {
                        id: "402d7b4d".into(),
                        kind: "schedule".into(),
                        state: "scheduled".into(),
                        title: "Check the build".into(),
                        next_at: Some(1_765_703_600_000),
                        recurring: true,
                        cancel: Some("ask".into()),
                        ..TaskInfo::default()
                    },
                    TaskInfo {
                        id: "ac5e462e0472933f1".into(),
                        kind: "subagent".into(),
                        state: "stopped".into(),
                        title: "Look around".into(),
                        agent_type: Some("Explore".into()),
                        started_at: Some(1_765_699_000_000),
                        ended_at: Some(1_765_699_060_000),
                        ..TaskInfo::default()
                    },
                    TaskInfo {
                        id: "bhxvyhm81".into(),
                        kind: "shell".into(),
                        state: "failed".into(),
                        title: "Run all tests".into(),
                        exit: Some(101),
                        ..TaskInfo::default()
                    },
                ],
            })
            .ok(),
            ..CommandResult::ok("0193b2c4-0000-7000-8000-000000000004", None)
        }))
        .unwrap(),
        "task_output": cmd(CommandOp::TaskOutput {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            task: "b6u4pbyg1".into(),
        }),
        "task_output_result": serde_json::to_value(ServerMessage::Result(CommandResult {
            id: Some("9".into()),
            data: serde_json::to_value(TaskOutput {
                text: "listening on 3000".into(),
                truncated: true,
                binary: false,
                state: "running".into(),
            })
            .ok(),
            ..CommandResult::ok("0193b2c4-0000-7000-8000-000000000005", None)
        }))
        .unwrap(),
        "task_log": cmd(CommandOp::TaskLog {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            task: "a5e462e0472933f12".into(),
            after: Some("1024.0".into()),
            before: None,
        }),
        "task_log_before": cmd(CommandOp::TaskLog {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            task: "a5e462e0472933f12".into(),
            after: None,
            before: Some("1024.0".into()),
        }),
        "task_log_result": serde_json::to_value(ServerMessage::Result(CommandResult {
            id: Some("10".into()),
            data: serde_json::to_value(TaskLog {
                items: vec![
                    LogItem {
                        id: "0.0".into(),
                        kind: "prompt".into(),
                        at: Some(1_765_700_000_000),
                        text: Some("Find who parses dates".into()),
                        ..LogItem::default()
                    },
                    LogItem {
                        id: "812.0".into(),
                        kind: "tool".into(),
                        name: Some("Edit".into()),
                        summary: Some("Edit /r/date.rs".into()),
                        input: Some(json!({"file_path": "/r/date.rs"})),
                        diff: Some("--- a//r/date.rs\n+++ b//r/date.rs\n@@ -1 +1 @@\n-a\n+b\n".into()),
                        ok: Some(true),
                        excerpt: Some("updated".into()),
                        ..LogItem::default()
                    },
                    LogItem {
                        id: "1024.0".into(),
                        kind: "text".into(),
                        text: Some("`date.rs` does.".into()),
                        ..LogItem::default()
                    },
                    LogItem {
                        id: "1390.0".into(),
                        kind: "tool".into(),
                        name: Some("Bash".into()),
                        summary: Some("Bash: Run its tests".into()),
                        input: Some(json!({"command": "cargo test date"})),
                        open: true,
                        ..LogItem::default()
                    },
                ],
                earlier: true,
                gap: true,
                state: "running".into(),
            })
            .ok(),
            ..CommandResult::ok("0193b2c4-0000-7000-8000-000000000006", None)
        }))
        .unwrap(),
        "task_stop": cmd(CommandOp::TaskStop {
            s: "codex:019b2c4d-0000-7000-8000-000000000002".into(),
            task: Some("exec-1".into()),
            mac: true,
        }),
        "task_stop_all": cmd(CommandOp::TaskStop {
            s: "codex:019b2c4d-0000-7000-8000-000000000002".into(),
            task: None,
            mac: false,
        }),
        "schedule_cancel": cmd(CommandOp::ScheduleCancel {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            task: "402d7b4d".into(),
        }),
        // Slash commands (docs/spec/05-protocol.md#slash-commands).
        "commands_list": cmd(CommandOp::CommandsList {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
        }),
        "commands_list_result": serde_json::to_value(ServerMessage::Result(CommandResult {
            id: Some("7".into()),
            data: serde_json::to_value(CommandsList {
                commands: vec![
                    SlashCommand {
                        name: "compact".into(),
                        description: "Free up context by summarizing the conversation so far"
                            .into(),
                        hint: Some("<optional custom summarization instructions>".into()),
                        kind: "builtin".into(),
                        source: None,
                        run: "daemon".into(),
                        why: None,
                    },
                    SlashCommand {
                        name: "model".into(),
                        description: "Set the AI model for Claude Code".into(),
                        hint: Some("<model>".into()),
                        kind: "builtin".into(),
                        source: None,
                        run: "none".into(),
                        why: Some("launched_only".into()),
                    },
                    SlashCommand {
                        name: "hello".into(),
                        description: "Say hello to someone".into(),
                        hint: Some("<name>".into()),
                        kind: "custom".into(),
                        source: Some("project".into()),
                        run: "agent".into(),
                        why: None,
                    },
                    SlashCommand {
                        name: "sub:deep".into(),
                        description: String::new(),
                        hint: None,
                        kind: "custom".into(),
                        source: Some("plugin:tools".into()),
                        run: "none".into(),
                        why: Some("user_only".into()),
                    },
                ],
                fresh_at: 1_765_700_000_100,
            })
            .ok(),
            ..CommandResult::ok("0193b2c4-0000-7000-8000-000000000001", None)
        }))
        .unwrap(),
        "prompt_send_command": cmd(CommandOp::PromptSend {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            text: "/hello Carol".into(),
            attachments: vec![],
            epoch: None,
            after_seq: None,
            command: Some(PromptCommand {
                name: "hello".into(),
                args: "Carol".into(),
            }),
        }),
        "prompt_cancel": cmd(CommandOp::PromptCancel {
            s: "codex:019b2c4d-0000-7000-8000-000000000002".into(),
            prompt: "0193b2c4-0000-7000-8000-000000000005".into(),
        }),
        "notify_set": cmd(CommandOp::NotifySet {
            on: vec!["answer".into(), "done".into()],
            address: Some(denrei_proto::signed::Signed {
                body: "eyJ2IjoxfQ".into(),
                sig: "c2ln".into(),
            }),
            key: Some("BEtleQ".into()),
            hubs: vec![NotifyHub {
                host: "BEh1Yg".into(),
                box_key: "BEJveA".into(),
                addrs: vec!["192.168.1.20:63335".into()],
            }],
        }),
        "notify_set_off": cmd(CommandOp::NotifySet {
            on: vec![],
            address: None,
            key: None,
            hubs: vec![],
        }),
        // A Codex skill: its text, for a daemon that ignores `command`, is `$name args`.
        "prompt_send_command_codex": cmd(CommandOp::PromptSend {
            s: "codex:019b2c4d-0000-7000-8000-000000000002".into(),
            text: PromptCommand {
                name: "cgreet".into(),
                args: "Frank".into(),
            }
            .text(Agent::Codex),
            attachments: vec![],
            epoch: None,
            after_seq: None,
            command: Some(PromptCommand {
                name: "cgreet".into(),
                args: "Frank".into(),
            }),
        }),
        "message_user_command": serde_json::to_value(ServerMessage::Event(Event {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            seq: 14,
            at: 1_765_700_000_600,
            body: EventBody::MessageUser {
                origin: Origin::Device,
                device: Some("q4mzz3v5ud6wq7xqk2lnbfjpxm".into()),
                command_id: Some("0193b2c4-0000-7000-8000-000000000001".into()),
                text: "/hello Carol".into(),
                attachments: vec![],
                command: Some(PromptCommand {
                    name: "hello".into(),
                    args: "Carol".into(),
                }),
            },
        }))
        .unwrap(),
        // A reply that names a page and an image on the Mac, and a part of what the page needs.
        "message_assistant_files": serde_json::to_value(ServerMessage::Event(Event {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            seq: 16,
            at: 1_765_700_000_800,
            body: EventBody::MessageAssistant {
                is_final: true,
                markdown: "The report is in `reports/november.html`, its chart in `chart.png`.".into(),
                files: vec![
                    FileRef {
                        path: "/Users/u/src/my-repo/reports/november.html".into(),
                        mime: "text/html".into(),
                        bytes: 6_120,
                    },
                    FileRef {
                        path: "/Users/u/src/my-repo/reports/chart.png".into(),
                        mime: "image/png".into(),
                        bytes: 240_000,
                    },
                ],
            },
        }))
        .unwrap(),
        "file_get": cmd(CommandOp::FileGet {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            seq: 16,
            path: "/Users/u/src/my-repo/reports/november.html".into(),
            asset: Some("img/logo.svg".into()),
            offset: 131_072,
        }),
        // Takes a disconnected session off the list; refused while its launch runs.
        "session_take_over": cmd(CommandOp::SessionTakeOver {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            hold: "q3ZkX0pXb1mY2tq0b1cJ5g".into(),
            interrupt: true,
            when_idle: None,
        }),
        "session_take_over_when_idle": cmd(CommandOp::SessionTakeOver {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            hold: "q3ZkX0pXb1mY2tq0b1cJ5g".into(),
            interrupt: false,
            when_idle: Some(true),
        }),
        "session_unarchive": cmd(CommandOp::SessionUnarchive { s: "codex:5e0d".into() }),
        "session_release": cmd(CommandOp::SessionRelease {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            interrupt: true,
        }),
        "session_close": cmd(CommandOp::SessionClose {
            s: "codex:019b2c4d-0000-7000-8000-000000000002".into(),
        }),
        "session_close_refused": serde_json::to_value(ServerMessage::Result(CommandResult {
            id: Some("7".into()),
            ..CommandResult::err(
                "0193b2c4-0000-7000-8000-000000000001",
                "launch_active",
                Text::close_launch_active(),
            )
        }))
        .unwrap(),
        "session_command": cmd(CommandOp::SessionCommand {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            name: "compact".into(),
            args: Some("keep the API decisions".into()),
        }),
        "session_command_result": serde_json::to_value(ServerMessage::Result(CommandResult {
            id: Some("7".into()),
            ..CommandResult::ok("0193b2c4-0000-7000-8000-000000000001", Some(Text::compacting()))
        }))
        .unwrap(),
        "command_output": serde_json::to_value(ServerMessage::Event(Event {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            seq: 15,
            at: 1_765_700_000_700,
            body: EventBody::CommandOutput {
                command_id: "0193b2c4-0000-7000-8000-000000000002".into(),
                name: "context".into(),
                args: None,
                text: "## Context Usage\n\n**Model:** claude-opus-5-5  \n**Tokens:** 27.7k / 200k (14%)".into(),
                format: None,
            },
        }))
        .unwrap(),
        // `/diff`: a unified diff, which `format` says.
        "command_output_diff": serde_json::to_value(ServerMessage::Event(Event {
            s: "codex:019b2c4d-0000-7000-8000-000000000002".into(),
            seq: 17,
            at: 1_765_700_000_900,
            body: EventBody::CommandOutput {
                command_id: "0193b2c4-0000-7000-8000-000000000003".into(),
                name: "diff".into(),
                args: None,
                text: "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1,2 @@\n hello\n+world\n".into(),
                format: Some("diff".into()),
            },
        }))
        .unwrap(),
        // `/btw`: its question goes with the answer.
        "command_output_btw": serde_json::to_value(ServerMessage::Event(Event {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            seq: 18,
            at: 1_765_700_001_000,
            body: EventBody::CommandOutput {
                command_id: "0193b2c4-0000-7000-8000-000000000004".into(),
                name: "btw".into(),
                args: Some("which file holds the config?".into()),
                text: "`daemon/crates/denrei-daemon/src/config.rs`.".into(),
                format: None,
            },
        }))
        .unwrap(),
        // A side chat: asked, answered as it comes (Codex), answered, failed, cleared.
        "side_ask": cmd(CommandOp::SideAsk {
            s: "codex:019b2c4d-0000-7000-8000-000000000002".into(),
            side: "5f0c1a3e-0000-4000-8000-000000000001".into(),
            text: "which test covers this?".into(),
        }),
        "side_cancel": cmd(CommandOp::SideCancel {
            s: "codex:019b2c4d-0000-7000-8000-000000000002".into(),
            side: "5f0c1a3e-0000-4000-8000-000000000001".into(),
            asked: "0193b2c4-0000-7000-8000-000000000005".into(),
        }),
        "side_clear": cmd(CommandOp::SideClear {
            s: "codex:019b2c4d-0000-7000-8000-000000000002".into(),
            side: "5f0c1a3e-0000-4000-8000-000000000001".into(),
        }),
        "side_asking": side(19, SideState::Asking, Some("which test covers this?"), None, None),
        "side_answered": side(20, SideState::Answered, None, Some("`parses_dates` in `date.rs`."), None),
        "side_failed": side(21, SideState::Failed, None, None, Some(Text::command_slow())),
        "side_cleared": side(22, SideState::Cleared, None, None, None),
        "side_partial": serde_json::to_value(ServerMessage::SidePartial(SidePartial {
            s: "codex:019b2c4d-0000-7000-8000-000000000002".into(),
            side: "5f0c1a3e-0000-4000-8000-000000000001".into(),
            command_id: "0193b2c4-0000-7000-8000-000000000005".into(),
            text: "`parses_dates` in".into(),
        }))
        .unwrap(),
        "notice_compacted": serde_json::to_value(ServerMessage::Event(Event {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            seq: 16,
            at: 1_765_700_000_800,
            body: EventBody::notice(
                NoticeLevel::Info,
                "command.compacted",
                Text::compacted(27_712, 6_840),
                Some("k3v7q2xa".into()),
            ),
        }))
        .unwrap(),
        "prompt_delivered": serde_json::to_value(ServerMessage::Event(Event {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            seq: 12,
            at: 1_765_700_000_500,
            body: EventBody::PromptState {
                command_id: "0193b2c4-0000-7000-8000-000000000001".into(),
                state: PromptState::Delivered,
                reason: None,
                detail: None,
                position: None,
                text: None,
                partial: false,
                images: None,
                command: None,
            },
        }))
        .unwrap(),
        "prompt_queued": serde_json::to_value(ServerMessage::Event(Event {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            seq: 11,
            at: 1_765_700_000_400,
            body: EventBody::prompt_queued(
                "0193b2c4-0000-7000-8000-000000000001",
                Some(Text::queued_at_mac()),
                2,
                ("/review-pr 42".into(), true),
                1,
                Some(PromptCommand {
                    name: "review-pr".into(),
                    args: "42".into(),
                }),
            ),
        }))
        .unwrap(),
        "tool_lost": serde_json::to_value(ServerMessage::Event(Event {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            seq: 13,
            at: 1_765_700_000_550,
            body: EventBody::ToolFinished {
                tool_use_id: Some("toolu_1".into()),
                ok: false,
                excerpt: None,
                image: None,
                lost: true,
            },
        }))
        .unwrap(),
        // Texts for the user, by code beside their English (docs/spec/05-protocol.md#text-codes).
        "result_queued": serde_json::to_value(ServerMessage::Result(CommandResult {
            id: Some("7".into()),
            data: Some(json!({"state": "queued", "position": 2})),
            ..CommandResult::ok("0193b2c4-0000-7000-8000-000000000001", Some(Text::queued_behind(2)))
        }))
        .unwrap(),
        "result_refused": serde_json::to_value(ServerMessage::Result(CommandResult {
            id: Some("7".into()),
            ..CommandResult::err("0193b2c4-0000-7000-8000-000000000001", "queue_full", Text::queue_full(20))
        }))
        .unwrap(),
        "prompt_discarded": serde_json::to_value(ServerMessage::Event(Event {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            seq: 14,
            at: 1_765_700_000_600,
            body: EventBody::prompt_state(
                "0193b2c4-0000-7000-8000-000000000001",
                PromptState::Discarded,
                Some(Text::rc_turned_off(&Text::ended_from("iPhone"))),
                None,
            ),
        }))
        .unwrap(),
        "session_disconnected": serde_json::to_value(ServerMessage::Event(Event {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            seq: 15,
            at: 1_765_700_000_600,
            body: EventBody::disconnected(Origin::Device, Text::ended_from("iPhone")),
        }))
        .unwrap(),
        "notice_settings_failed": serde_json::to_value(ServerMessage::Event(Event {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            seq: 16,
            at: 1_765_700_000_700,
            body: EventBody::notice(
                NoticeLevel::Warn,
                "launch.settings_failed",
                Text::claude_settings_stopped(
                    &Text::plain("exit status 1"),
                    "claude attach b3372839",
                ),
                Some("k3v7q2xa".into()),
            ),
        }))
        .unwrap(),
        "launch_updated": serde_json::to_value(ServerMessage::Event(Event {
            s: String::new(),
            seq: 40,
            at: 1_765_700_000_789,
            body: EventBody::LaunchUpdated(LaunchInfo {
                launch: "k3v7q2xa".into(),
                agent: Agent::Claude,
                path: "/Users/u/src/my-repo".into(),
                worktree: false,
                state: LaunchState::Bound,
                device: "iPhone".into(),
                session: Some("claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into()),
                reason: None,
                detail: None,
                attach_hint: Some("claude --resume b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into()),
                command_id: Some("0193b2c4-0000-7000-8000-000000000001".into()),
                settings: chosen,
            }),
        }))
        .unwrap(),
        "launch_failed": serde_json::to_value(ServerMessage::Event(Event {
            s: String::new(),
            seq: 41,
            at: 1_765_700_000_800,
            body: EventBody::LaunchUpdated(LaunchInfo {
                launch: "k3v7q2xa".into(),
                agent: Agent::Codex,
                path: "/Users/u/src/my-repo".into(),
                worktree: false,
                state: LaunchState::Failed,
                device: "iPhone".into(),
                session: None,
                reason: Some("the codex command wasn't found".into()),
                detail: Text::command_not_found("codex").detail().cloned(),
                attach_hint: None,
                command_id: Some("0193b2c4-0000-7000-8000-000000000001".into()),
                settings: LaunchSettings::default(),
            }),
        }))
        .unwrap(),
        "approval_diff_unavailable": serde_json::to_value(ServerMessage::Event(Event {
            s: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c".into(),
            seq: 17,
            at: 1_765_700_000_900,
            body: EventBody::ApprovalRequested {
                n: 3,
                tool: "Write".into(),
                summary: "Write /Users/u/src/my-repo/.env".into(),
                input: json!({"file_path": "/Users/u/src/my-repo/.env", "content": "[REDACTED]"}),
                diff: Some(Text::diff_unavailable("/Users/u/src/my-repo/.env").english().into()),
                diff_partial: true,
                diff_detail: Text::diff_unavailable("/Users/u/src/my-repo/.env").detail().cloned(),
                command: None,
                cwd: None,
                options: vec![
                    denrei_proto::Decision::Allow,
                    denrei_proto::Decision::AllowSession,
                    denrei_proto::Decision::Deny,
                ],
                wait_until: 1_765_700_300_000,
                displayable: true,
                session_rules: None,
                session_rules_partial: false,
                digest: None,
            },
        }))
        .unwrap(),
    })
}

fn build() -> Value {
    json!({
        "about": "denrei/1 test vectors. Keys: secret = SHA-256(\"denrei-test-vector/\" || label). ECDSA signatures here are deterministic (RFC 6979), but implementations may sign with random k: check them with verify, not by comparison. HPKE encapsulation is randomized: open the sealed vectors, don't recreate them.",
        "keys": [key_json("host"), key_json("device")],
        "handshakes": [handshake(Mode::Device), handshake(Mode::Pairing)],
        "sealed": sealed_vectors(),
        "local": local_vectors(),
        "relay": relay_vectors(),
        "notify": notify_vectors(),
        "rtc": rtc_vectors(),
        "messages": message_vectors(),
        "texts": text_vectors(),
        "revisions": revision_vectors(),
    })
}

/// How a side fits a peer by their revisions (docs/spec/05-protocol.md#versions-and-compatibility):
/// `ours` and `peer` as messages give them (a field left out is absent), and the outcome:
/// `speaks` with the channel's revision, `peer_too_old` or `peer_too_new`.
fn revision_vectors() -> Value {
    use denrei_proto::revision::{Revisions, fit};
    // Ours (`rev`, `min_rev`), then the peer's as sent.
    type Case = ((u32, u32), (Option<u32>, Option<u32>));
    let cases: &[Case] = &[
        ((1, 1), (None, None)),
        ((1, 1), (Some(1), Some(1))),
        ((1, 1), (Some(2), Some(1))),
        ((1, 1), (Some(2), Some(2))),
        ((1, 1), (Some(2), None)),
        ((1, 1), (Some(0), Some(0))),
        ((1, 1), (Some(0), None)),
        ((1, 1), (Some(1), Some(3))),
        ((3, 2), (Some(2), Some(1))),
        ((3, 2), (Some(4), Some(3))),
        ((3, 2), (Some(5), Some(4))),
        ((3, 2), (Some(1), Some(1))),
        ((3, 2), (None, None)),
    ];
    Value::Array(
        cases
            .iter()
            .map(|&((rev, min_rev), (peer_rev, peer_min))| {
                let ours = Revisions {
                    rev: Some(rev),
                    min_rev: Some(min_rev),
                };
                let peer = Revisions {
                    rev: peer_rev,
                    min_rev: peer_min,
                };
                let outcome = match fit(ours, peer) {
                    denrei_proto::Fit::Speaks(r) => json!({"speaks": r}),
                    denrei_proto::Fit::PeerTooOld => json!("peer_too_old"),
                    denrei_proto::Fit::PeerTooNew => json!("peer_too_new"),
                };
                json!({"ours": ours, "peer": peer, "fit": outcome})
            })
            .collect(),
    )
}

/// One text of each code (docs/spec/05-protocol.md#text-codes): its English and its detail,
/// as the daemon writes them.
fn text_vectors() -> Value {
    Value::Array(
        denrei_proto::Text::examples()
            .into_iter()
            .map(|t| {
                let mut v = json!({"english": t.english(), "detail": t.detail()});
                if t.is_mac_app_only() {
                    v["mac_app_only"] = json!(true);
                }
                v
            })
            .collect(),
    )
}

#[test]
fn vectors_match_the_checked_in_file() {
    let built = build();
    let text = serde_json::to_string_pretty(&built).unwrap() + "\n";
    if std::env::var("DENREI_UPDATE_VECTORS").as_deref() == Ok("1") {
        std::fs::create_dir_all(std::path::Path::new(PATH).parent().unwrap()).unwrap();
        std::fs::write(PATH, &text).unwrap();
        return;
    }
    let on_disk = std::fs::read_to_string(PATH)
        .expect("run with DENREI_UPDATE_VECTORS=1 to create the vectors");
    let on_disk: Value = serde_json::from_str(&on_disk).unwrap();
    check_invalid_headers(&on_disk);
    check_rtc(&on_disk);
    assert!(
        on_disk == built,
        "protocol/vectors/denrei-1.json is out of date; rerun with DENREI_UPDATE_VECTORS=1 and review the diff"
    );
}

#[test]
fn checked_in_sealed_vectors_open() {
    // Opens what is on disk, as a client that can't recreate HPKE output would.
    let text = std::fs::read_to_string(PATH).expect("protocol/vectors/denrei-1.json");
    let v: Value = serde_json::from_str(&text).unwrap();
    let host = signing("host");
    let device = signing("device");
    let (host_id, device_id) = (id_of(host.verifying_key()), id_of(device.verifying_key()));
    for s in v["sealed"].as_array().unwrap() {
        let unhex = |k: &str| HEXLOWER.decode(s[k].as_str().unwrap().as_bytes()).unwrap();
        let (kind, sender) = match s["kind"].as_str().unwrap() {
            "command" => (Kind::Command, &device),
            _ => (Kind::Push, &host),
        };
        let out = sealed::open(
            kind,
            &host_id,
            &device_id,
            sender.verifying_key(),
            &unhex("recipient_box_secret"),
            &unhex("sealed"),
        )
        .unwrap();
        assert_eq!(out, unhex("payload"));
    }
}

#[test]
fn message_vectors_read_back() {
    // What is on disk reads into the daemon's types and writes out the same.
    let text = std::fs::read_to_string(PATH).expect("protocol/vectors/denrei-1.json");
    let v: Value = serde_json::from_str(&text).unwrap();
    for (name, m) in v["messages"].as_object().unwrap() {
        let back = if m["t"] == "cmd" || m["t"] == "hello" {
            serde_json::to_value(
                serde_json::from_value::<denrei_proto::ClientMessage>(m.clone()).unwrap(),
            )
        } else {
            serde_json::to_value(
                serde_json::from_value::<denrei_proto::ServerMessage>(m.clone()).unwrap(),
            )
        }
        .unwrap();
        assert_eq!(&back, m, "{name}");
    }
}
