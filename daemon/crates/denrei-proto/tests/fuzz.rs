//! Property tests of everything that reads bytes from the other side: frames, channel
//! records, handshake and resumption messages, sealed messages, signed push bodies,
//! signaling messages and application messages (docs/spec/06-security.md#fuzzing).
//!
//! Each runs a bounded number of cases under `cargo test`; `PROPTEST_CASES=100000` runs
//! more. Whatever the input, nothing panics, and a record or sealed message changed in any
//! byte is refused.

use denrei_proto::handshake::{
    Channel, DeviceAuth, DeviceHandshake, DeviceResume, Ephemeral, HostCheck, HostHandshake,
    HostResume, Mode,
};
use denrei_proto::ids::{b64, decode_id, encode_id, id_of, parse_pub, pub_bytes, unb64};
use denrei_proto::push::{Address, BindingBody, Purpose, PushBody, RequestBody, Signed};
use denrei_proto::rtc::{self, Candidate, Ice, Reassembler};
use denrei_proto::sealed::{self, Kind, box_public};
use denrei_proto::{ClientMessage, ServerMessage, local};
use p256::SecretKey;
use p256::ecdsa::SigningKey;
use proptest::prelude::*;
use proptest::test_runner::Config;
use rand_core::OsRng;
use serde_json::Value;

/// `n` cases, unless `PROPTEST_CASES` asks for another number; no failure files are
/// written into the source tree.
fn cases(n: u32) -> Config {
    let n = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(n);
    Config {
        cases: n,
        failure_persistence: None,
        ..Config::default()
    }
}

/// JSON shaped like the protocol's: known keys and tags, and anything else.
fn json() -> impl Strategy<Value = Value> {
    let key = prop_oneof![
        Just("t".to_owned()),
        Just("op".to_owned()),
        Just("s".to_owned()),
        Just("v".to_owned()),
        Just("command_id".to_owned()),
        Just("sent_at".to_owned()),
        Just("body".to_owned()),
        Just("sig".to_owned()),
        Just("ice".to_owned()),
        Just("c".to_owned()),
        Just("candidates".to_owned()),
        Just("app".to_owned()),
        Just("clock".to_owned()),
        Just("resume".to_owned()),
        Just("want".to_owned()),
        "[a-z_.]{0,12}",
    ];
    let text = prop_oneof![
        Just("cmd".to_owned()),
        Just("hello".to_owned()),
        Just("prompt.send".to_owned()),
        Just("turn.stop".to_owned()),
        Just("attach.chunk".to_owned()),
        Just("event".to_owned()),
        Just("welcome".to_owned()),
        Just("claude:s1".to_owned()),
        "\\PC{0,24}",
        ".{0,8}",
    ];
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        any::<i64>().prop_map(Value::from),
        any::<u64>().prop_map(Value::from),
        any::<f64>().prop_map(Value::from),
        text.prop_map(Value::String),
    ];
    leaf.prop_recursive(4, 48, 8, move |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..6).prop_map(Value::Array),
            prop::collection::btree_map(key.clone(), inner, 0..8)
                .prop_map(|m| Value::Object(m.into_iter().collect())),
        ]
    })
}

/// A device channel and its host side, from a real handshake.
fn channel_pair() -> (Channel, Channel, [u8; 16]) {
    let host = SigningKey::random(&mut OsRng);
    let device = SigningKey::random(&mut OsRng);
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

/// A signed address, made and checked once.
fn address_fixture() -> &'static Signed {
    static ADDRESS: std::sync::OnceLock<Signed> = std::sync::OnceLock::new();
    ADDRESS.get_or_init(|| {
        let owner = SigningKey::random(&mut OsRng);
        let sender = SigningKey::random(&mut OsRng);
        let binding = Signed::seal(
            &owner,
            b"test",
            &BindingBody {
                v: 1,
                token: "00".into(),
                app: "ios".into(),
                env: "sandbox".into(),
                topic: "t".into(),
                owner: b64(&pub_bytes(owner.verifying_key())),
                issued: 1,
                expires: u64::MAX / 2,
            },
        )
        .unwrap();
        let address = Address::issue(
            &owner,
            binding,
            sender.verifying_key(),
            Purpose::Peer,
            1,
            u64::MAX / 2,
        )
        .unwrap();
        assert!(Address::open(&address).is_ok());
        address
    })
}

/// `bytes` with byte `at` (wrapped) xored with `with` (never 0).
fn changed(bytes: &[u8], at: usize, with: u8) -> Vec<u8> {
    let mut b = bytes.to_vec();
    let i = at % b.len();
    b[i] ^= with;
    b
}

proptest! {
    #![proptest_config(cases(512))]

    #[test]
    fn frame_headers(
        header in prop_oneof![
            any::<[u8; 4]>(),
            // About the limit.
            (0usize..16).prop_map(|d| ((local::MAX_FRAME + 8 - d) as u32).to_be_bytes()),
        ]
    ) {
        let len = u32::from_be_bytes(header) as usize;
        match local::frame_len(header) {
            Ok(n) => prop_assert!(n == len && n <= local::MAX_FRAME),
            Err(_) => prop_assert!(len > local::MAX_FRAME),
        }
        if len <= 1 << 16 {
            let frame = local::encode_frame(&vec![0u8; len]).unwrap();
            prop_assert_eq!(&frame[..4], &header[..]);
        }
    }

    #[test]
    fn frames_round_trip(payload in prop::collection::vec(any::<u8>(), 0..2048)) {
        let frame = local::encode_frame(&payload).unwrap();
        let len = local::frame_len(frame[..4].try_into().unwrap()).unwrap();
        prop_assert_eq!(len, payload.len());
        prop_assert_eq!(&frame[4..], &payload[..]);
    }

    #[test]
    fn data_channel_messages(
        msgs in prop::collection::vec(prop::collection::vec(any::<u8>(), 0..64), 0..12)
    ) {
        let mut r = Reassembler::default();
        let now = std::time::Instant::now();
        for m in msgs {
            if r.push(&m, now).is_err() {
                break;
            }
        }
    }

    /// A frame split into messages comes back whole; with one message changed or dropped,
    /// reassembly gives some frame, nothing yet, or an error, never a panic.
    #[test]
    fn data_channel_frames(
        len in prop_oneof![0usize..300, (rtc::MAX_MESSAGE - 4)..(3 * rtc::MAX_MESSAGE)],
        fill in any::<u8>(),
        pick in any::<usize>(),
        at in any::<usize>(),
        with in 1u8..,
        drop_one in any::<bool>(),
    ) {
        let frame: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_add(fill)).collect();
        let msgs = rtc::split(&frame);
        let now = std::time::Instant::now();
        let mut r = Reassembler::default();
        let mut out = None;
        for m in &msgs {
            out = r.push(m, now).unwrap();
        }
        prop_assert_eq!(out.as_ref(), Some(&frame));
        let i = pick % msgs.len();
        let mut changed_msgs = msgs.clone();
        if drop_one && msgs.len() > 1 {
            changed_msgs.remove(i);
        } else if !changed_msgs[i].is_empty() {
            changed_msgs[i] = changed(&changed_msgs[i], at, with);
        }
        let mut r = Reassembler::default();
        for m in &changed_msgs {
            if r.push(m, now).is_err() {
                break;
            }
        }
    }

    #[test]
    fn ids_and_keys(
        text in "\\PC{0,120}",
        bytes in prop::collection::vec(any::<u8>(), 0..80),
        at in any::<usize>(),
        with in 1u8..,
        c in any::<char>(),
    ) {
        let _ = unb64(&text);
        let _ = decode_id(&text);
        let _ = parse_pub(&bytes);
        let _ = Candidate::parse(&text);
        let _ = Ice::parse(text.as_bytes());
        let _ = Ice::parse(&bytes);
        // A real id with one character replaced, and a real key changed in one byte: an id
        // that decodes is 16 bytes; a key that parses is still an uncompressed point.
        let key = SigningKey::random(&mut OsRng);
        let id = encode_id(&id_of(key.verifying_key()));
        let mut chars: Vec<char> = id.chars().collect();
        let n = at % chars.len();
        chars[n] = c;
        let _ = decode_id(&chars.into_iter().collect::<String>());
        let pk = changed(&pub_bytes(key.verifying_key()), at, with);
        if let Ok(k) = parse_pub(&pk) {
            prop_assert_eq!(pk[0], 4);
            prop_assert_eq!(pub_bytes(&k).to_vec(), pk);
        }
    }

    /// A valid `ice` with one field replaced by arbitrary JSON: refused, or read back the
    /// same from its own encoding.
    #[test]
    fn ice_fields(
        field in prop::sample::select(vec!["u", "p", "fp", "c", "x"]),
        v in json(),
        candidate in "[0-9a-z: .]{0,60}",
    ) {
        let mut ice = serde_json::json!({
            "u": "aBcD1234",
            "p": "zYxW+/0987abcdefghijKLmn",
            "fp": b64(&[7; 32]),
            "c": ["1052453380 1 2130706431 8.8.8.8 50000 host"],
        });
        ice[field] = v;
        if let Ok(parsed) = Ice::from_value(&ice) {
            prop_assert_eq!(Ice::parse(parsed.to_json().as_bytes()).unwrap(), parsed);
        }
        ice["c"] = serde_json::json!([candidate]);
        let _ = Ice::from_value(&ice);
    }

    /// A signed address whose body has one field replaced by arbitrary JSON: the body is
    /// read to find the owner's key, then refused, since the signature no longer covers it.
    #[test]
    fn address_bodies(
        field in prop::sample::select(vec!["v", "binding", "sender", "purpose", "gen", "expires", "x"]),
        v in json(),
    ) {
        let address = address_fixture();
        let mut body: Value = address.decode().unwrap();
        body[field] = v;
        let changed = Signed {
            body: b64(&serde_json::to_vec(&body).unwrap()),
            sig: address.sig.clone(),
        };
        prop_assert!(Address::open(&changed).is_err());
    }

    #[test]
    fn signaling_and_application_json(v in json()) {
        let _ = Ice::from_value(&v);
        let text = v.to_string();
        let _ = serde_json::from_str::<ClientMessage>(&text);
        let _ = serde_json::from_str::<ServerMessage>(&text);
        let _ = serde_json::from_str::<PushBody>(&text);
        let _ = serde_json::from_str::<RequestBody>(&text);
        if let Ok(signed) = serde_json::from_value::<Signed>(v.clone()) {
            let _ = Address::open(&signed);
            let _ = signed.decode::<Value>();
        }
    }
}

proptest! {
    #![proptest_config(cases(64))]

    /// Records: arbitrary bytes, and a real record changed in one byte or cut short, are
    /// refused; the channel then still takes the real one.
    #[test]
    fn channel_records(
        junk in prop::collection::vec(any::<u8>(), 0..96),
        plaintext in prop::collection::vec(any::<u8>(), 0..64),
        at in any::<usize>(),
        with in 1u8..,
        cut in any::<usize>(),
    ) {
        let (mut device, mut host, _) = channel_pair();
        let _ = host.open(&junk);
        let record = device.seal(&plaintext).unwrap();
        prop_assert!(host.open(&changed(&record, at, with)).is_err());
        prop_assert!(host.open(&record[..cut % record.len()]).is_err());
        // A refused record changes nothing: the real one still opens.
        prop_assert_eq!(host.open(&record).unwrap(), Some(plaintext));
    }

}

proptest! {
    // Each case runs three handshakes, slow in a debug build.
    #![proptest_config(cases(16))]

    /// Handshake and resumption messages of any shape, and real ones changed in one byte.
    #[test]
    fn handshake_messages(
        junk in prop::collection::vec(any::<u8>(), 0..200),
        at in any::<usize>(),
        with in 1u8..,
    ) {
        let host = SigningKey::random(&mut OsRng);
        let device = SigningKey::random(&mut OsRng);
        let device_id = id_of(device.verifying_key());
        let _ = HostHandshake::peek(&junk);
        let _ = HostHandshake::respond(&host, &junk, Ephemeral::random(&mut OsRng));
        let (d, m1) = DeviceHandshake::start(
            Mode::Device, *host.verifying_key(), device_id, Ephemeral::random(&mut OsRng),
        );
        let _ = HostHandshake::respond(&host, &changed(&m1, at, with), Ephemeral::random(&mut OsRng));
        let (h, m2) = HostHandshake::respond(&host, &m1, Ephemeral::random(&mut OsRng)).unwrap();
        prop_assert!(d.finish(&changed(&m2, at, with), DeviceAuth::Key(&device)).is_err());
        let (d, _) = DeviceHandshake::start(
            Mode::Device, *host.verifying_key(), device_id, Ephemeral::random(&mut OsRng),
        );
        let _ = d.finish(&junk, DeviceAuth::Key(&device));
        let (d, m1) = DeviceHandshake::start(
            Mode::Device, *host.verifying_key(), device_id, Ephemeral::random(&mut OsRng),
        );
        let (h2, m2) = HostHandshake::respond(&host, &m1, Ephemeral::random(&mut OsRng)).unwrap();
        let _ = h.finish(&junk, HostCheck::Key(device.verifying_key()));
        let (m3, _) = d.finish(&m2, DeviceAuth::Key(&device)).unwrap();
        prop_assert!(h2.finish(&changed(&m3, at, with), HostCheck::Key(device.verifying_key())).is_err());

        let (dc, hc, device_id) = channel_pair();
        let _ = HostResume::peek(&junk);
        let _ = HostResume::respond(&hc, &junk, [1; 32]);
        let (r, r1) = DeviceResume::start(&dc, device_id, [2; 32]);
        let (hr, r2) = HostResume::respond(&hc, &r1, [3; 32]).unwrap();
        prop_assert!(r.finish(&dc, &changed(&r2, at, with)).is_err());
        let (r, _) = DeviceResume::start(&dc, device_id, [2; 32]);
        let _ = r.finish(&dc, &junk);
        let (r, r1) = DeviceResume::start(&dc, device_id, [2; 32]);
        let (_, r2) = HostResume::respond(&hc, &r1, [3; 32]).unwrap();
        let (r3, _, confirm) = r.finish(&dc, &r2).unwrap();
        prop_assert!(hr.finish(&hc, &changed(&r3, at, with)).is_err());
        let _ = confirm.check(&dc, &junk);
    }

    /// Sealed messages: arbitrary bytes, and a real one changed in one byte, are refused.
    #[test]
    fn sealed_messages(
        junk in prop::collection::vec(any::<u8>(), 0..300),
        payload in prop::collection::vec(any::<u8>(), 0..64),
        at in any::<usize>(),
        with in 1u8..,
    ) {
        let host = SigningKey::random(&mut OsRng);
        let device = SigningKey::random(&mut OsRng);
        let (host_id, device_id) = (id_of(host.verifying_key()), id_of(device.verifying_key()));
        let box_secret = SecretKey::random(&mut OsRng);
        let secret = box_secret.to_bytes();
        let open = |m: &[u8]| {
            sealed::open(Kind::Command, &host_id, &device_id, device.verifying_key(), &secret, m)
        };
        prop_assert!(open(&junk).is_err());
        let m = sealed::seal(
            Kind::Command, &host_id, &device_id, &device, &box_public(&box_secret), &payload,
            &mut OsRng,
        ).unwrap();
        prop_assert!(open(&changed(&m, at, with)).is_err());
        prop_assert_eq!(open(&m).unwrap(), payload);
    }
}
