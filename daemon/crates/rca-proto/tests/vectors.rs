//! Shared test vectors in `protocol/vectors/rca-1.json`.
//!
//! The vectors are built from fixed keys and nonces and compared with the checked-in file.
//! `RCA_UPDATE_VECTORS=1 cargo test -p rca-proto --test vectors` rewrites the file. Every other
//! implementation (the iOS app) checks itself against the same file.

use data_encoding::HEXLOWER;
use p256::SecretKey;
use p256::ecdsa::SigningKey;
use rand_core::{CryptoRng, RngCore};
use rca_proto::fingerprint;
use rca_proto::handshake::{
    Channel, DeviceAuth, DeviceHandshake, Ephemeral, HostCheck, HostHandshake, Mode, derive_keys,
    pairing_proof, verify_pairing_proof,
};
use rca_proto::ids::{b64, encode_id, id_of, pub_bytes, sha256, sign, unb64, verify};
use rca_proto::local;
use rca_proto::push::{
    self, Address, BindingBody, CTX_ADDRESS, CTX_BINDING, CTX_REQUEST, Purpose, PushBody,
    RequestBody, Signed,
};
use rca_proto::sealed::{self, Kind, box_public};
use serde_json::{Value, json};

const PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../protocol/vectors/rca-1.json"
);

fn hex(b: &[u8]) -> String {
    HEXLOWER.encode(b)
}

/// A scalar from a label, so every key in the file can be re-derived by hand.
fn secret(label: &str) -> SecretKey {
    SecretKey::from_slice(&sha256(&[b"rca-test-vector/", label.as_bytes()])).expect("valid scalar")
}

fn signing(label: &str) -> SigningKey {
    SigningKey::from(secret(label))
}

fn bytes32(label: &str) -> [u8; 32] {
    sha256(&[b"rca-test-vector/", label.as_bytes()])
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

impl RngCore for TestRng {
    fn next_u32(&mut self) -> u32 {
        let mut b = [0u8; 4];
        self.fill_bytes(&mut b);
        u32::from_be_bytes(b)
    }
    fn next_u64(&mut self) -> u64 {
        let mut b = [0u8; 8];
        self.fill_bytes(&mut b);
        u64::from_be_bytes(b)
    }
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        for d in dest.iter_mut() {
            if self.buf.is_empty() {
                self.buf = sha256(&[&self.seed, &self.counter.to_be_bytes()]).to_vec();
                self.counter += 1;
            }
            *d = self.buf.remove(0);
        }
    }
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
        self.fill_bytes(dest);
        Ok(())
    }
}

impl CryptoRng for TestRng {}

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
        b"rca-hs/1",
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
    let th3 = sha256(&[&th2, sig_h]);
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
    if mode == Mode::Pairing {
        v["ticket"] = json!(hex(&ticket));
        v["pairing_tag"] = json!(local::pairing_tag(&ticket));
        let proof = pairing_proof(&device, &th3);
        verify_pairing_proof(&device_id, device.verifying_key(), &th3, &proof).unwrap();
        v["pairing_proof"] = json!(hex(&proof));
    }
    v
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

/// Gateway objects (docs/spec/04-transport.md#canonical-forms). The binding's Ed25519
/// signature is deterministic; the P-256 ones are checked with verify.
fn push_vectors() -> Value {
    use ed25519_dalek::Signer as _;
    let host = signing("host");
    let device = signing("device");
    let seed = bytes32("gateway");
    let gateway = ed25519_dalek::SigningKey::from_bytes(&seed);
    let k_bind = push::bind_key(&seed);
    let token = hex(&bytes32("apns-token"));
    let host_pub = b64(&pub_bytes(host.verifying_key()));
    let t = 1_765_700_000u64;

    let input =
        push::challenge_input("sandbox", "example.rca.mac", &token, "mac", &host_pub, t).unwrap();
    let c = push::challenge(&k_bind, &input);
    let confirm = push::confirm_message(&c);
    let confirm_sig = sign(&host, &confirm);

    let binding_body = BindingBody {
        v: 1,
        token: token.clone(),
        app: "mac".into(),
        env: "sandbox".into(),
        topic: "example.rca.mac".into(),
        owner: host_pub.clone(),
        issued: t,
        expires: t + push::BINDING_LIFETIME,
    };
    let body = b64(&serde_json::to_vec(&binding_body).unwrap());
    let binding = Signed {
        sig: b64(&gateway
            .sign(&[CTX_BINDING, body.as_bytes()].concat())
            .to_bytes()),
        body,
    };
    let renew = push::renew_message(&binding.sig, t + 60).unwrap();
    let renew_sig = sign(&host, &renew);

    let address = Address::issue(
        &host,
        binding.clone(),
        device.verifying_key(),
        Purpose::Peer,
        7,
        t + 30 * 86_400,
    )
    .unwrap();
    let ticket = bytes32("ticket");
    let pair_key = push::pair_push_key(&ticket);
    let pair_address = Address::issue(
        &host,
        binding.clone(),
        pair_key.verifying_key(),
        Purpose::Pair,
        8,
        t + 300,
    )
    .unwrap();
    let request = RequestBody {
        address_sig: String::new(),
        id: b64(&bytes32("request-id")[..16]),
        kind: "sealed".into(),
        urgent: Some(true),
        from: Some(encode_id(&id_of(device.verifying_key()))),
        expires: t + 600,
        collapse: None,
        alert: None,
        payload: Some(Value::String(b64(b"sealed message"))),
    };
    let push_body = PushBody::new(&device, &address, request).unwrap();

    // Checked as a reader would.
    let opened = Address::open(&address).unwrap();
    assert_eq!(opened.sender_key().unwrap(), *device.verifying_key());
    let r: RequestBody = push_body
        .request
        .open(device.verifying_key(), CTX_REQUEST)
        .unwrap();
    assert_eq!(r.address_sig, address.sig);
    let _: push::AddressBody = address.open(host.verifying_key(), CTX_ADDRESS).unwrap();

    json!({
        "gateway_seed": hex(&seed),
        "gateway_public": hex(gateway.verifying_key().as_bytes()),
        "k_bind": hex(&k_bind),
        "challenge": {
            "env": "sandbox", "topic": "example.rca.mac", "token": token, "app": "mac",
            "owner": host_pub, "t": t,
            "input": hex(&input), "c": hex(&c),
            "confirm_message": hex(&confirm), "confirm_sig": b64(&confirm_sig),
        },
        "binding": serde_json::to_value(&binding).unwrap(),
        "binding_json": String::from_utf8(unb64(&binding.body).unwrap()).unwrap(),
        "renew": {"t": t + 60, "message": hex(&renew), "sig": b64(&renew_sig)},
        "address": serde_json::to_value(&address).unwrap(),
        "address_json": String::from_utf8(unb64(&address.body).unwrap()).unwrap(),
        "pair_push": {
            "ticket": hex(&ticket),
            "secret": hex(&pair_key.to_bytes()),
            "public": hex(&pub_bytes(pair_key.verifying_key())),
        },
        "pair_address": serde_json::to_value(&pair_address).unwrap(),
        "push": serde_json::to_value(&push_body).unwrap(),
        "request_json": String::from_utf8(unb64(&push_body.request.body).unwrap()).unwrap(),
    })
}

fn build() -> Value {
    json!({
        "about": "rca/1 test vectors. Keys: secret = SHA-256(\"rca-test-vector/\" || label). ECDSA signatures here are deterministic (RFC 6979), but implementations may sign with random k: check them with verify, not by comparison. HPKE encapsulation is randomized: open the sealed vectors, don't recreate them.",
        "keys": [key_json("host"), key_json("device")],
        "handshakes": [handshake(Mode::Device), handshake(Mode::Pairing)],
        "sealed": sealed_vectors(),
        "local": local_vectors(),
        "push": push_vectors(),
    })
}

#[test]
fn vectors_match_the_checked_in_file() {
    let built = build();
    let text = serde_json::to_string_pretty(&built).unwrap() + "\n";
    if std::env::var("RCA_UPDATE_VECTORS").as_deref() == Ok("1") {
        std::fs::create_dir_all(std::path::Path::new(PATH).parent().unwrap()).unwrap();
        std::fs::write(PATH, &text).unwrap();
        return;
    }
    let on_disk =
        std::fs::read_to_string(PATH).expect("run with RCA_UPDATE_VECTORS=1 to create the vectors");
    let on_disk: Value = serde_json::from_str(&on_disk).unwrap();
    check_invalid_headers(&on_disk);
    assert!(
        on_disk == built,
        "protocol/vectors/rca-1.json is out of date; rerun with RCA_UPDATE_VECTORS=1 and review the diff"
    );
}

#[test]
fn checked_in_sealed_vectors_open() {
    // Opens what is on disk, as a client that can't recreate HPKE output would.
    let text = std::fs::read_to_string(PATH).expect("protocol/vectors/rca-1.json");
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
