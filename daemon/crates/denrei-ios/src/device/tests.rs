//! The C ABI of the device: the header, ids and lifetimes, and what crosses either way.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use denrei_proto::ids::{Signer, b64, encode_id, id_of, pub_bytes};
use denrei_proto::rng::OsRng;
use p256::SecretKey;
use p256::ecdsa::{SigningKey, VerifyingKey, signature::Verifier};
use p256::elliptic_curve::Generate;
use serde_json::{Value, json};

use super::*;
use crate::denrei_app_free;

const HEADER: &str = include_str!("../../include/denrei_device.h");
const SOON: Duration = Duration::from_secs(20);

/// An app that says what it was asked.
struct Told {
    said: Mutex<Sender<Value>>,
    key: SigningKey,
    stores: bool,
}

/// SAFETY: for the functions below, which get what the header says.
unsafe fn text(at: Bytes, len: usize) -> String {
    String::from_utf8(unsafe { std::slice::from_raw_parts(at, len) }.to_vec()).unwrap()
}

/// SAFETY: as above: `context` is a `Told` until `release`.
unsafe fn told<'a>(context: *mut c_void) -> &'a Told {
    unsafe { &*context.cast_const().cast::<Told>() }
}

impl Told {
    fn say(&self, v: Value) {
        let _ = self.said.lock().unwrap().send(v);
    }
}

unsafe extern "C" fn event(
    context: *mut c_void,
    link: u64,
    host: Bytes,
    host_len: usize,
    kind: Bytes,
    kind_len: usize,
    json: Bytes,
    json_len: usize,
) {
    unsafe {
        let data: Value = serde_json::from_str(&text(json, json_len)).unwrap();
        told(context).say(json!({
            "event": text(kind, kind_len), "link": link, "host": text(host, host_len), "data": data,
        }));
    }
}

unsafe extern "C" fn store(context: *mut c_void, record: Bytes, len: usize) -> bool {
    unsafe {
        let record: Value = serde_json::from_str(&text(record, len)).unwrap();
        told(context).say(json!({"store": record}));
        told(context).stores
    }
}

unsafe extern "C" fn sign(context: *mut c_void, at: Bytes, len: usize, out: *mut u8) -> bool {
    unsafe {
        let message = std::slice::from_raw_parts(at, len);
        let signature = told(context).key.sign_message(message).unwrap();
        out.copy_from_nonoverlapping(signature.as_ptr(), 64);
    }
    true
}

unsafe extern "C" fn post(
    context: *mut c_void,
    url: Bytes,
    url_len: usize,
    body: Bytes,
    body_len: usize,
    reply: *mut DenreiDeviceReply,
) {
    unsafe {
        let body: Value = serde_json::from_str(&text(body, body_len)).unwrap();
        told(context).say(json!({"post": text(url, url_len), "body": body}));
        let answer = br#"{"status":503,"body":"{}"}"#;
        denrei_device_answer(reply, answer.as_ptr(), answer.len());
    }
}

unsafe extern "C" fn log(context: *mut c_void, line: Bytes, len: usize) {
    unsafe { told(context).say(json!({"log": text(line, len)})) }
}

unsafe extern "C" fn release(context: *mut c_void) {
    unsafe {
        let gone = Box::from_raw(context.cast::<Told>());
        gone.say(json!("released"));
    }
}

fn app(stores: bool) -> (DenreiDevicePlatform, Receiver<Value>, VerifyingKey) {
    let (said, hears) = channel();
    let key = SigningKey::generate_from_rng(&mut OsRng);
    let public = *key.verifying_key();
    let context = Box::into_raw(Box::new(Told {
        said: Mutex::new(said),
        key,
        stores,
    }));
    let platform = DenreiDevicePlatform {
        context: context.cast(),
        event: Some(event),
        store: Some(store),
        sign: Some(sign),
        post: Some(post),
        log: Some(log),
        release: Some(release),
    };
    (platform, hears, public)
}

fn setup(public: &VerifyingKey) -> Value {
    json!({
        "version": "1", "build": 7, "gateway": "https://gateway.example", "rtc": {"stun": []},
        "sign_key": b64(&pub_bytes(public)),
        "box_secret": b64(&SecretKey::generate_from_rng(&mut OsRng).to_bytes()), "hosts": [],
    })
}

fn open(platform: &DenreiDevicePlatform, setup: &Value) -> u64 {
    let setup = setup.to_string();
    // SAFETY: both are valid during the call, and `platform` is as `app` made it.
    unsafe { denrei_device_open(platform, setup.as_ptr(), setup.len()) }
}

fn call(device: u64, command: &str) -> Result<Value, i32> {
    let mut answer = DenreiAppAnswer::NONE;
    // SAFETY: both are valid during the call, and the answer is given back once.
    unsafe {
        let code = denrei_device_call(device, command.as_ptr(), command.len(), &raw mut answer);
        if code != DENREI_DEVICE_OK {
            assert!(answer.bytes.is_null());
            return Err(code);
        }
        let said = serde_json::from_slice(std::slice::from_raw_parts(answer.bytes, answer.len));
        denrei_app_free(answer);
        Ok(said.unwrap())
    }
}

fn mac(address: &str) -> Value {
    let key = SigningKey::generate_from_rng(&mut OsRng);
    let public = key.verifying_key();
    let sealed = SecretKey::generate_from_rng(&mut OsRng).public_key();
    json!({
        "id": encode_id(&id_of(public)), "key": b64(&pub_bytes(public)), "name": "Desk",
        "box_key": b64(&sealed.to_sec1_bytes()), "last_address": address,
    })
}

/// The next thing the app was asked that `pick` takes.
fn until(hears: &Receiver<Value>, pick: impl Fn(&Value) -> bool) -> Value {
    loop {
        let v = hears.recv_timeout(SOON).expect("something more");
        if pick(&v) {
            return v;
        }
    }
}

#[test]
fn header_matches_the_abi() {
    let defined: HashMap<&str, i32> = HEADER
        .lines()
        .filter_map(|l| l.strip_prefix("#define ")?.split_once(' '))
        .map(|(name, value)| (name, value.parse().unwrap()))
        .collect();
    let expected = HashMap::from([
        ("DENREI_DEVICE_OK", DENREI_DEVICE_OK),
        ("DENREI_DEVICE_CLOSED", DENREI_DEVICE_CLOSED),
        ("DENREI_DEVICE_INVALID", DENREI_DEVICE_INVALID),
        ("DENREI_DEVICE_PANICKED", DENREI_DEVICE_PANICKED),
    ]);
    assert_eq!(defined, expected);
    // `answered` gives those of `denrei_app.h`.
    assert_eq!(
        [
            DENREI_DEVICE_OK,
            DENREI_DEVICE_INVALID,
            DENREI_DEVICE_PANICKED
        ],
        [
            crate::DENREI_APP_OK,
            crate::DENREI_APP_INVALID,
            crate::DENREI_APP_PANICKED
        ]
    );

    // Every prototype and field, as text, next to the Rust type it must match.
    let _: unsafe extern "C" fn(*const DenreiDevicePlatform, *const u8, usize) -> u64 =
        denrei_device_open;
    let _: unsafe extern "C" fn(u64, *const u8, usize, *mut DenreiAppAnswer) -> i32 =
        denrei_device_call;
    let _: unsafe extern "C" fn(*mut DenreiDeviceReply, *const u8, usize) = denrei_device_answer;
    let _: extern "C" fn(u64) = denrei_device_close;
    let declared: Vec<&str> = HEADER
        .lines()
        .filter(|l| l.contains(" denrei_device_") && l.ends_with(");"))
        .filter(|l| !l.starts_with(' '))
        .collect();
    assert_eq!(
        declared,
        [
            "uint64_t denrei_device_open(const denrei_device_platform *platform, const uint8_t *setup, size_t len);",
            "int32_t denrei_device_call(uint64_t device, const uint8_t *command, size_t len, denrei_app_answer *answer);",
            "void denrei_device_answer(denrei_device_reply *reply, const uint8_t *answer, size_t len);",
            "void denrei_device_close(uint64_t device);",
        ]
    );
    let fields: Vec<&str> = HEADER
        .split("typedef struct denrei_device_platform {")
        .nth(1)
        .and_then(|s| s.split("\n}").next())
        .unwrap()
        .lines()
        .map(str::trim)
        .filter(|l| l.ends_with(';'))
        .collect();
    assert_eq!(
        fields,
        [
            "void *context;",
            "void (*event)(void *context, uint64_t link, const uint8_t *host, size_t host_len, const uint8_t *kind, size_t kind_len, const uint8_t *json, size_t json_len);",
            "bool (*store)(void *context, const uint8_t *record, size_t len);",
            "bool (*sign)(void *context, const uint8_t *message, size_t len, uint8_t *signature);",
            "void (*post)(void *context, const uint8_t *url, size_t url_len, const uint8_t *body, size_t body_len, denrei_device_reply *reply);",
            "void (*log)(void *context, const uint8_t *line, size_t len);",
            "void (*release)(void *context);",
        ]
    );
    use std::mem::offset_of;
    type P = DenreiDevicePlatform;
    assert_eq!(
        [
            offset_of!(P, context),
            offset_of!(P, event),
            offset_of!(P, store),
            offset_of!(P, sign),
            offset_of!(P, post),
            offset_of!(P, log),
            offset_of!(P, release),
            size_of::<P>(),
        ],
        [0, 8, 16, 24, 32, 40, 48, 56]
    );
}

#[test]
fn a_device_through_the_abi() {
    let (platform, hears, public) = app(true);
    let device = open(&platform, &setup(&public));
    assert_ne!(device, 0);
    // Nothing listens there.
    let mac = mac("127.0.0.1:1");
    let id = mac["id"].as_str().unwrap();
    let added = call(device, &json!({"do": "add", "record": mac}).to_string()).unwrap();
    assert_eq!(added["name"], "Desk");
    assert_eq!(until(&hears, |v| v["store"].is_object())["store"], added);
    let on = json!({"do": "notify", "host": id, "on": ["done"]}).to_string();
    assert_eq!(call(device, &on), Ok(json!(true)));
    assert_eq!(
        until(&hears, |v| v["store"].is_object())["store"]["notify_on"],
        json!(["done"])
    );
    assert_eq!(
        call(device, &json!({"do": "connect", "host": id}).to_string()),
        Ok(Value::Null)
    );
    let failed = until(&hears, |v| v["data"]["state"] == "failed");
    assert_eq!((&failed["host"], &failed["link"]), (&mac["id"], &json!(1)));
    assert_eq!(failed["data"]["error"]["code"], "network");
    denrei_device_close(device);
    until(&hears, |v| v == "released");
    assert_eq!(call(device, r#"{"do":"hosts"}"#), Err(DENREI_DEVICE_CLOSED));
    denrei_device_close(device);
}

#[test]
fn what_cannot_be_stored_or_read() {
    let (platform, hears, public) = app(false);
    let device = open(&platform, &setup(&public));
    let added = json!({"do": "add", "record": mac("127.0.0.1:1")}).to_string();
    assert_eq!(call(device, &added), Ok(Value::Null));
    assert_eq!(call(device, r#"{"do":"hosts"}"#), Ok(json!([])));
    for command in ["", "{", "[]", r#"{"do":"nonsense"}"#] {
        assert_eq!(call(device, command), Err(DENREI_DEVICE_INVALID));
    }
    denrei_device_close(device);
    until(&hears, |v| v == "released");
}

#[test]
fn no_device() {
    let (platform, hears, public) = app(true);
    let mut broken = setup(&public);
    broken["box_secret"] = json!("");
    assert_eq!(open(&platform, &broken), 0);
    let why = until(&hears, |v| v["log"].is_string());
    assert!(why["log"].as_str().unwrap().starts_with("no device: "));
    until(&hears, |v| v == "released");

    // One that misses a function isn't called at all.
    let (mut platform, hears, public) = app(true);
    platform.post = None;
    assert_eq!(open(&platform, &setup(&public)), 0);
    assert!(hears.try_recv().is_err());
    // SAFETY: a null pointer is refused, and `context` is released once.
    unsafe {
        assert_eq!(denrei_device_open(std::ptr::null(), std::ptr::null(), 0), 0);
        release(platform.context);
    }
}

#[test]
fn what_the_app_does_for_the_device() {
    let (platform, hears, public) = app(true);
    let app = App::new(&platform).unwrap();
    let signature = app.sign(b"hello").unwrap();
    assert!(public.verify(b"hello", &signature).is_ok());
    let answer = app.post("https://gateway.example/v1/relay", b"{}").unwrap();
    assert_eq!((answer.status, answer.body), (503, b"{}".to_vec()));
    let asked = json!({"post": "https://gateway.example/v1/relay", "body": {}});
    assert_eq!(hears.recv().unwrap(), asked);
    drop(app);
    assert_eq!(hears.recv().unwrap(), "released");
}
