//! The relay against devices: sealed messages opened and answered, the checks on the sender
//! and the enrollment, unpairing, the results kept for channels, and the connection to a
//! stand-in for the gateway. The internet path's tests use the same fixture.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use denrei_proto::ids::{id_of, pub_bytes, verify};
use denrei_proto::relay::{host_auth_message, open_grant, relay_message};
use denrei_proto::{Command, CommandOp, ServerMessage};
use futures_util::{SinkExt, StreamExt};
use p256::SecretKey;
use p256::ecdsa::SigningKey;
use p256::elliptic_curve::Generate;
use tokio::net::TcpListener;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

use super::*;
use crate::config::Config;
use crate::store::Store;

const WAIT: Duration = Duration::from_secs(5);

pub(crate) struct Device {
    pub rec: DeviceRec,
    pub sign: SigningKey,
    pub boxk: SecretKey,
}

impl Device {
    pub(crate) fn new(name: &str) -> Self {
        let sign = SigningKey::generate_from_rng(&mut OsRng);
        let boxk = SecretKey::generate_from_rng(&mut OsRng);
        let rec = DeviceRec {
            id: encode_id(&id_of(sign.verifying_key())),
            name: name.into(),
            model: "iPhone".into(),
            sign_key: pub_bytes(sign.verifying_key()).to_vec(),
            box_key: sealed::box_public(&boxk).to_vec(),
            added_at: now_ms(),
            revoked_at: None,
            last_seen_at: None,
        };
        Self { rec, sign, boxk }
    }

    /// The `sender` the gateway forwards for this device's grant.
    pub(crate) fn sender(&self) -> String {
        b64(&self.rec.sign_key)
    }

    /// A relay request's `message` carrying `msg` sealed to the host. Made for this
    /// enrollment, unless the message names one itself.
    pub(crate) fn message(&self, host: &HostKeys, msg: &Value) -> String {
        let mut msg = msg.clone();
        if let Some(o) = msg.as_object_mut() {
            o.entry("enrollment").or_insert(json!(self.rec.added_at));
        }
        let sealed = sealed::seal(
            Kind::Command,
            &host.id,
            &id_of(self.sign.verifying_key()),
            &self.sign,
            &host.box_public(),
            msg.to_string().as_bytes(),
            &mut OsRng,
        )
        .unwrap();
        relay_message(&id_of(self.sign.verifying_key()), &sealed)
    }

    /// Opens a reply the host sent to this device.
    pub(crate) fn open(&self, host: &HostKeys, reply: &str) -> Value {
        let msg = sealed::open(
            Kind::Push,
            &host.id,
            &id_of(self.sign.verifying_key()),
            host.sign.verifying_key(),
            &self.boxk.to_bytes(),
            &unb64(reply).unwrap(),
        )
        .unwrap();
        serde_json::from_slice(&msg).unwrap()
    }
}

pub(crate) struct Fixture {
    pub relay: RelayService,
    pub engine: SharedEngine,
    pub keys: Arc<HostKeys>,
    pub pairing: Pairing,
    clock: Arc<AtomicU64>,
    _dir: tempfile::TempDir,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let keys = Arc::new(HostKeys::create(dir.path()).unwrap());
        let mut engine = Engine::new(Config::default(), Store::open_in_memory().unwrap()).unwrap();
        engine.set_relay_keys(keys.clone());
        let engine: SharedEngine = Arc::new(Mutex::new(engine));
        let clock = Arc::new(AtomicU64::new(now_secs()));
        let c = clock.clone();
        let pairing = Pairing::default();
        let relay = RelayService::with_clock(
            engine.clone(),
            keys.clone(),
            pairing.clone(),
            Arc::new(move || c.load(Ordering::SeqCst)),
        );
        Self {
            relay,
            engine,
            keys,
            pairing,
            clock,
            _dir: dir,
        }
    }

    pub(crate) fn e(&self) -> MutexGuard<'_, Engine> {
        self.engine.lock().unwrap()
    }

    pub(crate) fn now(&self) -> u64 {
        self.clock.load(Ordering::SeqCst)
    }

    pub(crate) fn advance(&self, secs: u64) {
        self.clock.fetch_add(secs, Ordering::SeqCst);
    }

    pub(crate) fn pair(&self, name: &str) -> Device {
        let d = Device::new(name);
        self.e().add_device(d.rec.clone()).unwrap();
        d
    }

    /// Sends `msg` from `d` under its own grant; the reply, opened.
    async fn send(&self, d: &Device, msg: &Value) -> Option<Value> {
        self.send_as(d, &d.sender(), msg).await
    }

    /// Sends `msg` from `d` under the grant of `sender`; the reply, opened.
    async fn send_as(&self, d: &Device, sender: &str, msg: &Value) -> Option<Value> {
        let reply = self
            .relay
            .handle("peer", sender, &d.message(&self.keys, msg))
            .await?;
        assert!(reply.len() <= MAX_REPLY);
        Some(d.open(&self.keys, &reply))
    }
}

pub(crate) fn signal(t: &str, expires: u64, extra: Value) -> Value {
    let mut id = [0u8; 16];
    OsRng.fill_bytes(&mut id);
    let mut m = json!({"t": t, "id": b64(&id), "expires": expires});
    for (k, v) in extra.as_object().unwrap() {
        m[k] = v.clone();
    }
    m
}

fn command(op: Value) -> Value {
    let mut m =
        json!({"t": "cmd", "command_id": uuid::Uuid::now_v7().to_string(), "sent_at": now_ms()});
    for (k, v) in op.as_object().unwrap() {
        m[k] = v.clone();
    }
    m
}

fn stored(fx: &Fixture, msg: &Value) -> Option<CommandResult> {
    let id = msg["command_id"].as_str().unwrap();
    fx.e().stored_result(id)
}

fn stop() -> Value {
    command(json!({"op": "turn.stop", "s": "claude:none", "gen": 3}))
}

fn pair_again(fx: &Fixture, rec: &mut DeviceRec) {
    let mut e = fx.e();
    e.enroll_device(rec).unwrap();
    e.confirm_enrollment(rec);
}

#[tokio::test]
async fn sealed_commands_run_and_their_results_go_back() {
    let fx = Fixture::new();
    let d = fx.pair("phone");
    // The same path and de-duplication as channel commands.
    let stop = stop();
    let reply = fx.send(&d, &stop).await.unwrap();
    assert_eq!(reply["t"], "result");
    assert_eq!(reply["command_id"], stop["command_id"]);
    assert_eq!(reply["code"], "no_session");
    assert_eq!(
        stored(&fx, &stop).unwrap().code.as_deref(),
        Some("no_session")
    );
    let again: Command = match serde_json::from_value(stop.clone()).unwrap() {
        ClientMessage::Cmd(c) => c,
        _ => panic!(),
    };
    let r = fx.e().device_command("phone", &d.rec.id, &again);
    assert_eq!(r.code.as_deref(), Some("no_session"), "the stored result");
    let cases = [
        (json!({"op": "turn.stop", "s": "claude:x"}), "bad_request"),
        (
            json!({"op": "prompt.send", "s": "claude:x", "text": "hi"}),
            "bad_request",
        ),
        (
            json!({"op": "prompt.send", "s": "claude:x", "text": "hi", "epoch": 1, "after_seq": 2}),
            "no_session",
        ),
        (
            json!({"op": "approval.decide", "s": "claude:x", "n": 1, "decision": "allow"}),
            "bad_request",
        ),
        (
            json!({"op": "approval.decide", "s": "claude:x", "n": 1, "decision": "allow", "digest": "x"}),
            "no_session",
        ),
        (
            json!({"op": "session.rc_off", "s": "claude:x"}),
            "not_allowed",
        ),
        (
            json!({"op": "launch.start", "agent": "claude"}),
            "not_allowed",
        ),
        // A newer app's command, and ones written in revisions this daemon doesn't speak.
        (json!({"op": "brand.new", "s": "claude:x"}), "unsupported"),
        (
            json!({"op": "turn.stop", "s": "claude:x", "gen": 1, "rev": 0}),
            "outdated",
        ),
        (
            json!({"op": "turn.stop", "s": "claude:x", "gen": 1, "rev": 1}),
            "no_session",
        ),
        // A revision that isn't one, and a command without an `op`, are malformed.
        (
            json!({"op": "turn.stop", "s": "claude:x", "gen": 1, "rev": -1}),
            "bad_request",
        ),
        (
            json!({"op": "turn.stop", "s": "claude:x", "gen": 1, "rev": "2"}),
            "bad_request",
        ),
        (
            json!({"op": "turn.stop", "s": "claude:x", "gen": 1, "rev": 4294967296u64}),
            "bad_request",
        ),
        (json!({"s": "claude:x"}), "bad_request"),
        (json!({"s": "claude:x", "rev": 2}), "bad_request"),
    ];
    for (op, code) in cases {
        let m = command(op.clone());
        let reply = fx.send(&d, &m).await.unwrap();
        assert_eq!(reply["code"], code, "{op}");
        assert_eq!(
            stored(&fx, &m).and_then(|r| r.code).as_deref(),
            Some(code),
            "{op}"
        );
    }
    assert_eq!(
        fx.e().outdated_devices(),
        vec![("phone".to_owned(), crate::engine::TooOld::Device)]
    );
    let newer = command(json!({"op": "turn.stop", "s": "claude:x", "gen": 1, "rev": 2}));
    let reply = fx.send(&d, &newer).await.unwrap();
    assert_eq!(reply["code"], "outdated");
    assert_eq!(reply["detail"], json!({"code": "mac_too_old"}));
    assert_eq!(
        fx.e().outdated_devices(),
        vec![("phone".to_owned(), crate::engine::TooOld::Mac)]
    );
    for extreme in [i64::MIN, i64::MAX] {
        let mut m = command(json!({"op": "turn.stop", "s": "claude:x", "gen": 1}));
        m["sent_at"] = json!(extreme);
        assert_eq!(fx.send(&d, &m).await.unwrap()["code"], "stale");
    }
    let mut old = command(json!({"op": "turn.stop", "s": "claude:x", "gen": 1}));
    old["sent_at"] = json!(now_ms() - 11 * 60 * 1000);
    assert_eq!(fx.send(&d, &old).await.unwrap()["code"], "stale");
    // A command without an id is dropped.
    let mut no_id = self::stop();
    no_id["command_id"] = json!("");
    assert_eq!(fx.send(&d, &no_id).await, None);
}

#[tokio::test]
async fn malformed_and_misdirected_messages_are_dropped() {
    let fx = Fixture::new();
    let d = fx.pair("phone");
    let now = fx.now();
    // Without the internet path, offers get nothing; nor do unknown types.
    assert_eq!(
        fx.send(&d, &signal("rtc.offer", now + 60, json!({}))).await,
        None
    );
    assert_eq!(fx.send(&d, &json!({"t": "other"})).await, None);
    assert_eq!(fx.send(&d, &json!([1, 2])).await, None);
    // A pairing offer under a device's grant.
    assert_eq!(
        fx.send(&d, &signal("pair.offer", now + 60, json!({})))
            .await,
        None
    );
    let good = d.message(&fx.keys, &stop());
    let id = id_of(d.sign.verifying_key());
    for (purpose, sender, message) in [
        ("peer", "!!".to_owned(), good.clone()),
        ("peer", d.sender(), "!!".to_owned()),
        ("peer", d.sender(), b64(&[0; 16])),
        ("peer", d.sender(), relay_message(&id, &[0; 200])),
        (
            "peer",
            d.sender(),
            "A".repeat(denrei_proto::relay::MAX_MESSAGE + 1),
        ),
        ("other", d.sender(), good.clone()),
        // Pairing over the internet needs the internet path.
        ("pair", d.sender(), good.clone()),
    ] {
        assert_eq!(fx.relay.handle(purpose, &sender, &message).await, None);
    }
    // Sealed by the device, but to another host.
    let elsewhere = tempfile::tempdir().unwrap();
    let other_host = HostKeys::create(elsewhere.path()).unwrap();
    let stop = stop();
    let misdirected = d.message(&other_host, &stop);
    assert_eq!(
        fx.relay.handle("peer", &d.sender(), &misdirected).await,
        None
    );
    // Under another device id than the sealer's.
    let sealed = unb64(&good).unwrap();
    let wrong_id = relay_message(&[7; 16], &sealed[16..]);
    assert_eq!(fx.relay.handle("peer", &d.sender(), &wrong_id).await, None);
    assert!(stored(&fx, &stop).is_none());
}

#[tokio::test]
async fn only_the_devices_own_grant_carries_its_messages() {
    let fx = Fixture::new();
    let d = fx.pair("phone");
    let other = fx.pair("tablet");
    let stop = stop();
    assert_eq!(fx.send_as(&d, &other.sender(), &stop).await, None);
    assert!(stored(&fx, &stop).is_none(), "nothing ran");
    assert!(fx.send(&d, &stop).await.is_some());
}

#[tokio::test]
async fn strangers_and_staged_devices_are_ignored() {
    let fx = Fixture::new();
    let stranger = Device::new("stranger");
    let stop = stop();
    assert_eq!(fx.send(&stranger, &stop).await, None);
    assert!(stored(&fx, &stop).is_none());
}

#[tokio::test]
async fn a_message_made_for_another_enrollment_is_ignored() {
    let fx = Fixture::new();
    let d = fx.pair("phone");
    // Made before the device paired again with the same key, or naming none.
    let mut rec = d.rec.clone();
    rec.added_at += 1000;
    pair_again(&fx, &mut rec);
    let old = stop();
    assert_eq!(fx.send(&d, &old).await, None);
    assert!(stored(&fx, &old).is_none());
    let mut none = stop();
    none["enrollment"] = Value::Null;
    assert_eq!(fx.send(&d, &none).await, None);
    // Made for the enrollment that stands.
    let mut current = stop();
    current["enrollment"] = json!(rec.added_at);
    assert_eq!(fx.send(&d, &current).await.unwrap()["code"], "no_session");
}

#[tokio::test]
async fn a_device_unpairing_itself_is_revoked_and_acknowledged() {
    let fx = Fixture::new();
    let d = fx.pair("phone");
    let now = fx.now();
    let unpaired = signal("unpaired", now + 60, json!({}));
    let ack = fx.send(&d, &unpaired).await.unwrap();
    assert!(fx.e().device_revoked(&d.rec.id));
    assert_eq!(ack["t"], "unpaired.ack");
    assert_eq!(ack["enrollment"], json!(d.rec.added_at));
    assert!(ack["expires"].as_u64().unwrap() > now);

    // A replay is not answered; a fresh one is (the first answer may have been lost).
    assert_eq!(fx.send(&d, &unpaired).await, None);
    let again = signal("unpaired", now + 60, json!({}));
    let ack2 = fx.send(&d, &again).await.unwrap();
    assert_eq!(ack2["t"], "unpaired.ack");
    assert_ne!(ack2["id"], ack["id"]);
}

#[tokio::test]
async fn expired_and_idless_signals_are_dropped() {
    let fx = Fixture::new();
    let d = fx.pair("phone");
    let now = fx.now();
    for msg in [
        signal("unpaired", now, json!({})),
        signal("unpaired", now + 3600, json!({})),
        json!({"t": "unpaired", "expires": now + 60}),
        json!({"t": "unpaired", "id": b64(&[1; 15]), "expires": now + 60}),
    ] {
        assert_eq!(fx.send(&d, &msg).await, None, "{msg}");
    }
    assert!(fx.e().active_device(&d.rec.id).is_some());
}

#[tokio::test]
async fn an_unpairing_for_another_enrollment_is_ignored() {
    let fx = Fixture::new();
    let d = fx.pair("phone");
    let old = d.rec.added_at;
    let mut rec = d.rec.clone();
    rec.added_at += 1000;
    pair_again(&fx, &mut rec);
    let now = fx.now();
    let mut unpaired = signal("unpaired", now + 60, json!({}));
    unpaired["enrollment"] = json!(old);
    assert_eq!(fx.send(&d, &unpaired).await, None);
    assert!(
        !fx.e().device_revoked(&d.rec.id),
        "the newer pairing stands"
    );
    // Nor one naming no enrollment.
    let mut none = signal("unpaired", now + 60, json!({}));
    none["enrollment"] = Value::Null;
    assert_eq!(fx.send(&d, &none).await, None);
    assert!(fx.e().active_device(&d.rec.id).is_some());
}

#[tokio::test]
async fn a_revoked_device_is_told_of_its_removal() {
    let fx = Fixture::new();
    let d = fx.pair("phone");
    fx.e().revoke_device("phone").unwrap();
    let now = fx.now();

    // A command, or an offer: nothing runs, and the reply says it was removed.
    let stop = stop();
    for msg in [stop.clone(), signal("rtc.offer", now + 60, json!({}))] {
        let told = fx.send(&d, &msg).await.unwrap();
        assert_eq!(told["t"], "unpaired");
        assert_eq!(told["enrollment"], json!(d.rec.added_at));
    }
    assert!(stored(&fx, &stop).is_none(), "nothing ran");
    // Its own unpairing is acknowledged; the end of the exchange gets nothing.
    let ack = fx
        .send(&d, &signal("unpaired", now + 60, json!({})))
        .await
        .unwrap();
    assert_eq!(ack["t"], "unpaired.ack");
    assert_eq!(
        fx.send(&d, &signal("unpaired.ack", now + 60, json!({})))
            .await,
        None
    );
    // Made for another enrollment: not taken.
    let mut other = stop.clone();
    other["enrollment"] = json!(d.rec.added_at + 1);
    assert_eq!(fx.send(&d, &other).await, None);

    // Paired again: the earlier enrollment's messages get nothing.
    let mut rec = d.rec.clone();
    rec.added_at += 1000;
    pair_again(&fx, &mut rec);
    assert_eq!(fx.send(&d, &self::stop()).await, None);
}

#[tokio::test]
async fn a_reply_that_doesnt_fit_is_not_sent() {
    let fx = Fixture::new();
    let d = fx.pair("phone");
    let id = id_of(d.sign.verifying_key());
    // The length a reply takes is known ahead.
    for n in [0usize, 1, 2, 3, 100, 1000] {
        let msg = json!({"x": "a".repeat(n)});
        let len = serde_json::to_vec(&msg).unwrap().len();
        let sealed = fx.relay.seal_for(&id, &d.rec.box_key, &msg).unwrap();
        assert_eq!(sealed.len(), reply_len(len), "{n}");
        assert_eq!(d.open(&fx.keys, &sealed), msg);
    }
    let big = json!({"x": "a".repeat(MAX_REPLY)});
    assert_eq!(fx.relay.seal_for(&id, &d.rec.box_key, &big), None);
}

// ------------------------------------------------------------ channels

/// A channel as the application protocol sees it.
struct TestIo {
    rx: tokio::sync::mpsc::Receiver<String>,
    tx: tokio::sync::mpsc::Sender<ServerMessage>,
    /// Tracked command results are never written.
    lose_tracked: bool,
}

impl crate::control::ClientIo for TestIo {
    async fn recv(&mut self) -> anyhow::Result<Option<String>> {
        Ok(self.rx.recv().await)
    }

    async fn send(&mut self, msg: &ServerMessage) -> anyhow::Result<()> {
        self.tx
            .send(msg.clone())
            .await
            .map_err(|_| anyhow::anyhow!("gone"))
    }

    async fn send_then(
        &mut self,
        msg: &ServerMessage,
        then: Box<dyn FnOnce() + Send>,
    ) -> anyhow::Result<()> {
        self.send(msg).await?;
        if self.lose_tracked && matches!(msg, ServerMessage::Result(_)) {
            // As a connection that ends before the frame is written.
            drop(then);
            anyhow::bail!("the connection closed");
        }
        then();
        Ok(())
    }
}

/// Opens a channel for `d` and reads up to `caught_up`; returns the input, the output and
/// the welcome.
async fn open_channel(
    fx: &Fixture,
    d: &Device,
    lose_tracked: bool,
) -> (
    tokio::sync::mpsc::Sender<String>,
    tokio::sync::mpsc::Receiver<ServerMessage>,
    denrei_proto::Welcome,
) {
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let (out_tx, mut out) = tokio::sync::mpsc::channel(64);
    let client = crate::control::Client::device("phone".into(), d.rec.id.clone(), d.rec.added_at);
    tokio::spawn(crate::control::serve_client(
        fx.engine.clone(),
        client,
        TestIo {
            rx: in_rx,
            tx: out_tx,
            lose_tracked,
        },
    ));
    in_tx
        .send(json!({"t": "hello", "app": {"version": "test"}, "clock": now_ms()}).to_string())
        .await
        .unwrap();
    let Some(ServerMessage::Welcome(w)) = out.recv().await else {
        panic!("expected welcome")
    };
    assert!(matches!(out.recv().await, Some(ServerMessage::CaughtUp)));
    (in_tx, out, w)
}

#[tokio::test]
async fn a_welcome_carries_a_fresh_grant_for_the_device() {
    let fx = Fixture::new();
    let d = fx.pair("phone");
    let (_in, _out, w) = open_channel(&fx, &d, false).await;
    let grant = open_grant(&w.host.grant.unwrap()).unwrap();
    assert_eq!(grant.purpose, Purpose::Peer);
    assert_eq!(grant.sender, d.sender());
    assert_eq!(grant.host, b64(&fx.keys.public()));
    let now = now_secs();
    assert!(grant.expires >= now + GRANT_LIFETIME - 5 && grant.expires <= now + GRANT_LIFETIME);
}

#[tokio::test]
async fn results_of_sealed_commands_reach_the_next_channel() {
    let fx = Fixture::new();
    let d = fx.pair("phone");
    let stop = stop();
    fx.send(&d, &stop).await.unwrap();
    let command_id = stop["command_id"].as_str().unwrap().to_owned();

    // A channel that loses it before it is written: kept.
    let (_in, mut out, _) = open_channel(&fx, &d, true).await;
    let Some(ServerMessage::Result(r)) = out.recv().await else {
        panic!("expected the result")
    };
    assert_eq!(r.command_id, command_id);
    assert_eq!(fx.e().sealed_results(&d.rec.id).len(), 1, "not written");

    let (_in, mut out, _) = open_channel(&fx, &d, false).await;
    let Some(ServerMessage::Result(r)) = out.recv().await else {
        panic!("expected the result")
    };
    assert_eq!(r.command_id, command_id);
    assert_eq!(r.code.as_deref(), Some("no_session"));
    assert!(fx.e().sealed_results(&d.rec.id).is_empty(), "sent once");
}

#[tokio::test]
async fn sealed_results_beyond_a_page_follow_as_the_device_takes_them() {
    let fx = Fixture::new();
    let d = fx.pair("phone");
    let mut ids = Vec::new();
    for _ in 0..101 {
        let msg = stop();
        ids.push(msg["command_id"].as_str().unwrap().to_owned());
        let Ok(ClientMessage::Cmd(cmd)) = serde_json::from_value(msg) else {
            panic!("a command")
        };
        fx.e().sealed_command(&d.rec, &cmd, now_ms());
    }
    let (_in, mut out, _) = open_channel(&fx, &d, false).await;
    let mut got = Vec::new();
    while got.len() < ids.len() {
        let Some(ServerMessage::Result(r)) = out.recv().await else {
            panic!("expected a result")
        };
        got.push(r.command_id);
    }
    got.sort();
    ids.sort();
    assert_eq!(got, ids);
    assert!(fx.e().sealed_results(&d.rec.id).is_empty());
}

/// `launch.models` over a device's channel: Codex's catalog as last read (an empty list
/// without one), Claude Code's list. A sealed one is refused.
#[tokio::test]
async fn a_channel_gets_codexs_models() {
    use denrei_proto::{AgentModel, LaunchModels};
    let fx = Fixture::new();
    let d = fx.pair("phone");
    let (input, mut out, _) = open_channel(&fx, &d, false).await;
    let mut ask = async |n: u32, agent: &str| {
        let cmd = json!({"t": "cmd", "command_id": format!("m{n}"), "sent_at": now_ms(),
            "op": "launch.models", "agent": agent});
        input.send(cmd.to_string()).await.unwrap();
        loop {
            match out.recv().await {
                Some(ServerMessage::Result(r)) => {
                    assert!(r.ok, "{r:?}");
                    return serde_json::from_value::<LaunchModels>(r.data.unwrap()).unwrap();
                }
                Some(_) => {}
                None => panic!("the channel ended"),
            }
        }
    };
    let none = ask(1, "codex").await;
    assert!(none.models.is_empty());
    assert_eq!(none.permission_modes, ["manual", "plan", "auto"]);
    let model = AgentModel {
        model: "gpt-a".into(),
        name: "GPT-A".into(),
        default_effort: Some("low".into()),
        efforts: vec!["low".into(), "persistent".into()],
        default: false,
        older: false,
    };
    fx.e()
        .set_codex_models(Arc::new(crate::launch::models::Catalog::with_models(vec![
            model.clone(),
        ])));
    assert_eq!(ask(2, "codex").await.models, std::slice::from_ref(&model));
    let claude = ask(3, "claude").await;
    assert_eq!(
        claude.permission_modes,
        ["manual", "acceptEdits", "plan", "auto", "dontAsk"]
    );
    let claude = claude.models;
    assert_eq!(claude, crate::launch::models::claude_builtin());
    assert_eq!(claude[0].model, "claude-opus-5-5");
    assert_eq!(claude[0].name, "Opus 5.5");
    // Not kept: asked again with the same id, it is answered from the catalog as it is now.
    let other = AgentModel {
        model: "gpt-b".into(),
        ..model.clone()
    };
    fx.e()
        .set_codex_models(Arc::new(crate::launch::models::Catalog::with_models(vec![
            other.clone(),
        ])));
    assert_eq!(ask(2, "codex").await.models, [other]);
    let sealed = Command {
        id: None,
        command_id: "m4".into(),
        sent_at: now_ms(),
        op: CommandOp::LaunchModels {
            agent: denrei_proto::Agent::Codex,
        },
    };
    let r = fx.e().sealed_command(&d.rec, &sealed, now_ms());
    assert_eq!(r.code.as_deref(), Some("not_allowed"), "{r:?}");
}

// ------------------------------------------------------------ the connection

#[test]
fn the_socket_url_and_origin_follow_the_gateway() {
    let key = [4u8; 65];
    let k = b64(&key);
    for (gateway, url, origin) in [
        (
            "https://gw.example.com",
            format!("wss://gw.example.com/v1/host?key={k}"),
            "gw.example.com",
        ),
        (
            "https://gw.example.com:8443/base/",
            format!("wss://gw.example.com:8443/base/v1/host?key={k}"),
            "gw.example.com:8443",
        ),
        (
            "http://127.0.0.1:8787",
            format!("ws://127.0.0.1:8787/v1/host?key={k}"),
            "127.0.0.1:8787",
        ),
    ] {
        let (u, o) = socket::socket_url(&url::Url::parse(gateway).unwrap(), &key).unwrap();
        assert_eq!(
            (u.as_str(), o.as_str()),
            (url.as_str(), origin),
            "{gateway}"
        );
    }
    assert!(socket::socket_url(&url::Url::parse("ftp://x.example").unwrap(), &key).is_none());
}

type Server = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

/// The gateway's side of one connection, up to `ready`: checks the host's proof.
async fn accept(listener: &TcpListener, fx: &Fixture) -> Server {
    let (tcp, _) = timeout(WAIT, listener.accept()).await.unwrap().unwrap();
    let origin = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
    let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
    let mut nonce = [0u8; 32];
    OsRng.fill_bytes(&mut nonce);
    ws.send(Message::text(
        json!({"t": "challenge", "nonce": b64(&nonce)}).to_string(),
    ))
    .await
    .unwrap();
    let auth: Value = match timeout(WAIT, ws.next()).await.unwrap() {
        Some(Ok(Message::Text(t))) => serde_json::from_str(t.as_str()).unwrap(),
        other => panic!("{other:?}"),
    };
    assert_eq!(auth["t"], "auth");
    let sig = unb64(auth["sig"].as_str().unwrap()).unwrap();
    verify(
        fx.keys.sign.verifying_key(),
        &host_auth_message(&origin, &nonce).unwrap(),
        &sig,
    )
    .expect("the host's proof");
    ws.send(Message::text(json!({"t": "ready"}).to_string()))
        .await
        .unwrap();
    ws
}

async fn until_status(fx: &Fixture, f: impl Fn(&RelayStatus) -> bool) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while !f(&fx.relay.status()) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "status {:?}",
            fx.relay.status()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn the_connection_proves_the_host_and_answers_relayed_messages() {
    let fx = Fixture::new();
    let d = fx.pair("phone");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway = url::Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let task = tokio::spawn(socket::run(fx.relay.clone(), gateway));
    let mut ws = accept(&listener, &fx).await;
    until_status(&fx, |s| matches!(s, RelayStatus::Connected { .. })).await;

    // A command: its result comes back as the reply to its id.
    let stop = stop();
    let forward = |id: &str, sender: String, message: String| {
        Message::text(
            json!({"t": "message", "id": id, "purpose": "peer", "sender": sender, "message": message})
                .to_string(),
        )
    };
    ws.send(forward("r1", d.sender(), d.message(&fx.keys, &stop)))
        .await
        .unwrap();
    // A stranger's: the reply says nothing.
    let stranger = Device::new("stranger");
    ws.send(forward(
        "r2",
        stranger.sender(),
        stranger.message(&fx.keys, &stop),
    ))
    .await
    .unwrap();
    // Not a message: ignored.
    ws.send(Message::text("{\"t\":\"other\"}")).await.unwrap();
    let mut replies = std::collections::HashMap::new();
    while replies.len() < 2 {
        match timeout(WAIT, ws.next()).await.unwrap() {
            Some(Ok(Message::Text(t))) => {
                let m: Value = serde_json::from_str(t.as_str()).unwrap();
                assert_eq!(m["t"], "reply");
                replies.insert(m["id"].as_str().unwrap().to_owned(), m["message"].clone());
            }
            other => panic!("{other:?}"),
        }
    }
    let result = d.open(&fx.keys, replies["r1"].as_str().unwrap());
    assert_eq!(result["command_id"], stop["command_id"]);
    assert_eq!(replies["r2"], Value::Null);

    // Replaced by another connection of the host: it waits before connecting again.
    ws.close(Some(CloseFrame {
        code: CloseCode::Library(4001),
        reason: "replaced".into(),
    }))
    .await
    .unwrap();
    until_status(&fx, |s| {
        matches!(s, RelayStatus::Connecting { reason: Some(r) } if r.contains("another daemon"))
    })
    .await;
    assert!(
        timeout(Duration::from_millis(1500), listener.accept())
            .await
            .is_err()
    );
    task.abort();
}

#[tokio::test]
async fn a_proof_that_isnt_taken_ends_the_connection_and_it_tries_again() {
    let fx = Fixture::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway = url::Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let task = tokio::spawn(socket::run(fx.relay.clone(), gateway));
    let (tcp, _) = timeout(WAIT, listener.accept()).await.unwrap().unwrap();
    let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
    ws.send(Message::text(
        json!({"t": "challenge", "nonce": b64(&[0; 32])}).to_string(),
    ))
    .await
    .unwrap();
    let _auth = timeout(WAIT, ws.next()).await.unwrap();
    ws.close(Some(CloseFrame {
        code: CloseCode::Library(4003),
        reason: "not proved".into(),
    }))
    .await
    .unwrap();
    until_status(
        &fx,
        |s| matches!(s, RelayStatus::Connecting { reason: Some(r) } if r.contains("4003")),
    )
    .await;
    // After a backoff of about a second, it connects again.
    let _again = accept(&listener, &fx).await;
    until_status(&fx, |s| matches!(s, RelayStatus::Connected { .. })).await;
    task.abort();
}

#[test]
#[allow(deprecated)]
fn tls_has_its_crypto_provider() {
    // Built as tungstenite builds it for a `wss` gateway, from the provider of rustls's
    // features; without one, this panics.
    let _ = rustls::ClientConfig::builder();
}
