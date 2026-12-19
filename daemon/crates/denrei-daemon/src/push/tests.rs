//! The push side against a fake gateway: a small HTTP server in the test that records each
//! request and answers as the test says. The internet path's tests use the same fixture.

use std::sync::atomic::{AtomicU64, Ordering};

use denrei_proto::ids::{encode_id, id_of, pub_bytes, sha256, verify};
use denrei_proto::push::{
    Address, BINDING_LIFETIME, BindingBody, DEVICE_ADDRESS_LIFETIME, Purpose,
};
use denrei_proto::{Command, CommandOp};
use p256::SecretKey;
use p256::ecdsa::SigningKey;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::*;
use crate::config::Config;
use crate::engine::{ADDRESS_WARNING, HOST_ADDRESS_LIFETIME};
use crate::store::Store;

pub(crate) const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const TOPIC: &str = "com.example.denrei.mac";

/// What the fake gateway answers: status, `Retry-After`, JSON body.
pub(crate) type Answer = (u16, Option<u64>, Value);
type Responder = Arc<dyn Fn(&str, &Value) -> Option<Answer> + Send + Sync>;

#[derive(Clone)]
pub(crate) struct FakeGateway {
    pub url: String,
    requests: Arc<Mutex<Vec<(String, Value)>>>,
    /// Answers that override the default ones, while set.
    respond: Arc<Mutex<Option<Responder>>>,
}

/// A binding as the gateway would sign it (its signature isn't checked by the daemon, but
/// differs per body).
pub(crate) fn binding(token: &str, app: &str, owner: &str, issued: u64) -> Signed {
    let body = BindingBody {
        v: 1,
        token: token.into(),
        app: app.into(),
        env: "sandbox".into(),
        topic: TOPIC.into(),
        owner: owner.into(),
        issued,
        expires: issued + BINDING_LIFETIME,
    };
    let body = b64(&serde_json::to_vec(&body).unwrap());
    let digest = sha256(&[body.as_bytes()]);
    Signed {
        sig: b64(&[digest, digest].concat()),
        body,
    }
}

fn default_answer(path: &str, req: &Value) -> Answer {
    match path {
        "/v1/bind" => (202, None, json!({"ok": true})),
        "/v1/bind/confirm" => {
            let b = binding(
                req["token"].as_str().unwrap_or_default(),
                req["app"].as_str().unwrap_or_default(),
                req["owner"].as_str().unwrap_or_default(),
                req["t"].as_u64().unwrap_or_default(),
            );
            (200, None, json!({"binding": b}))
        }
        _ => (200, None, json!({"ok": true})),
    }
}

impl FakeGateway {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gw = Self {
            url: format!("http://{}", listener.local_addr().unwrap()),
            requests: Arc::default(),
            respond: Arc::default(),
        };
        let server = gw.clone();
        tokio::spawn(async move {
            while let Ok((conn, _)) = listener.accept().await {
                let server = server.clone();
                tokio::spawn(async move { server.serve(conn).await });
            }
        });
        gw
    }

    async fn serve(&self, mut conn: TcpStream) {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let head_end = loop {
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break i + 4;
            }
            match conn.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
        let path = head
            .split_whitespace()
            .nth(1)
            .unwrap_or_default()
            .to_owned();
        let len: usize = head
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse().ok())?
            })
            .unwrap_or(0);
        while buf.len() < head_end + len {
            match conn.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
        let req: Value = serde_json::from_slice(&buf[head_end..head_end + len]).unwrap_or_default();
        self.requests
            .lock()
            .unwrap()
            .push((path.clone(), req.clone()));
        let custom = self.respond.lock().unwrap().clone();
        let (status, retry_after, body) = custom
            .and_then(|r| r(&path, &req))
            .unwrap_or_else(|| default_answer(&path, &req));
        let body = body.to_string();
        let mut resp = format!(
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        );
        if let Some(r) = retry_after {
            resp.push_str(&format!("Retry-After: {r}\r\n"));
        }
        resp.push_str("\r\n");
        resp.push_str(&body);
        let _ = conn.write_all(resp.as_bytes()).await;
        let _ = conn.shutdown().await;
    }

    /// Requests to `path` received so far, and forgets them.
    pub(crate) fn take(&self, path: &str) -> Vec<Value> {
        let mut all = self.requests.lock().unwrap();
        let (hit, rest): (Vec<_>, Vec<_>) = all.drain(..).partition(|(p, _)| p == path);
        *all = rest;
        hit.into_iter().map(|(_, v)| v).collect()
    }

    pub(crate) fn answer(
        &self,
        f: impl Fn(&str, &Value) -> Option<Answer> + Send + Sync + 'static,
    ) {
        *self.respond.lock().unwrap() = Some(Arc::new(f));
    }

    /// Back to the default answers.
    pub(crate) fn answer_normally(&self) {
        *self.respond.lock().unwrap() = None;
    }
}

pub(crate) struct Device {
    pub rec: DeviceRec,
    pub sign: SigningKey,
    pub boxk: SecretKey,
}

impl Device {
    pub(crate) fn new(name: &str) -> Self {
        let sign = SigningKey::random(&mut OsRng);
        let boxk = SecretKey::random(&mut OsRng);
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

    /// One of the device's addresses for the host.
    pub(crate) fn address(&self, host: &HostKeys, slot: &str, generation: u64, now: u64) -> Signed {
        let owner = b64(&pub_bytes(self.sign.verifying_key()));
        Address::issue(
            &self.sign,
            binding(TOKEN, slot, &owner, now),
            host.sign.verifying_key(),
            Purpose::Peer,
            generation,
            now + DEVICE_ADDRESS_LIFETIME,
        )
        .unwrap()
    }

    /// A push carrying `msg` sealed to the host, as the Mac app would hand it over.
    pub(crate) fn push(&self, host: &HostKeys, msg: &Value) -> Value {
        // Made for this enrollment, unless the message names one itself.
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
        json!({"aps": {"alert": "x"}, "denrei": {"v": 1, "f": self.rec.id, "s": b64(&sealed)}})
    }

    /// Opens a push request the host sent to this device: the request and the message.
    pub(crate) fn open(&self, host: &HostKeys, push: &Value) -> (RequestBody, Value) {
        let body: PushBody = serde_json::from_value(push.clone()).unwrap();
        let req: RequestBody = body
            .request
            .open(host.sign.verifying_key(), denrei_proto::push::CTX_REQUEST)
            .unwrap();
        assert_eq!(req.address_sig, body.address.sig);
        let sealed = unb64(req.payload.as_ref().unwrap().as_str().unwrap()).unwrap();
        let msg = sealed::open(
            Kind::Push,
            &host.id,
            &id_of(self.sign.verifying_key()),
            host.sign.verifying_key(),
            &self.boxk.to_bytes(),
            &sealed,
        )
        .unwrap();
        (req, serde_json::from_slice(&msg).unwrap())
    }
}

pub(crate) struct Fixture {
    pub push: PushService,
    pub engine: SharedEngine,
    pub keys: Arc<HostKeys>,
    pub pairing: Pairing,
    clock: Arc<AtomicU64>,
    pub gw: FakeGateway,
    _dir: tempfile::TempDir,
}

impl Fixture {
    pub(crate) async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let keys = Arc::new(HostKeys::create(dir.path()).unwrap());
        let gw = FakeGateway::start().await;
        // A local gateway comes only from the config.
        let mut cfg = Config::default();
        cfg.push.gateway = Some(gw.url.clone());
        let mut engine = Engine::new(cfg, Store::open_in_memory().unwrap()).unwrap();
        engine.set_host_keys(keys.clone());
        let engine: SharedEngine = Arc::new(Mutex::new(engine));
        let clock = Arc::new(AtomicU64::new(now_secs()));
        let c = clock.clone();
        let pairing = Pairing::default();
        let push = PushService::with_clock(
            engine.clone(),
            Some(keys.clone()),
            pairing.clone(),
            Arc::new(move || c.load(Ordering::SeqCst)),
        )
        .unwrap();
        Self {
            push,
            engine,
            keys,
            pairing,
            clock,
            gw,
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

    fn register(&self) {
        self.push
            .set_token(
                &json!({"token": TOKEN, "env": "sandbox", "topic": TOPIC, "gateway": self.gw.url, "not_after": now_ms() + 5_000}),
                ReadOrder::next(),
            )
            .unwrap();
    }

    fn challenge(&self) -> [u8; 32] {
        let mut c = [0u8; 32];
        OsRng.fill_bytes(&mut c);
        c
    }

    async fn send_challenge(&self, c: &[u8; 32]) {
        self.push
            .dispatch(json!({"aps": {"content-available": 1}, "denrei": {"v": 1, "bind": {"c": b64(c), "t": self.now()}}}))
            .await;
    }

    /// Registers and completes a binding.
    pub(crate) async fn bound(self) -> Self {
        self.register();
        self.push.tick().await;
        assert_eq!(self.gw.take("/v1/bind").len(), 1);
        self.send_challenge(&self.challenge()).await;
        self.push.tick().await;
        assert_eq!(self.gw.take("/v1/bind/confirm").len(), 1);
        assert!(matches!(self.push.status(), PushStatus::Bound { .. }));
        self
    }

    pub(crate) fn pair(&self, name: &str) -> Device {
        let d = Device::new(name);
        self.e().add_device(d.rec.clone()).unwrap();
        d
    }

    pub(crate) fn give_address(&self, d: &Device, generation: u64) -> Signed {
        let a = d.address(&self.keys, "ios", generation, self.now());
        let acks = self.e().accept_device_addresses(
            &d.rec.id,
            &BTreeMap::from([("ios".to_owned(), serde_json::to_value(&a).unwrap())]),
            self.now(),
        );
        assert_eq!(acks, vec![("ios".to_owned(), generation)]);
        a
    }

    fn host_address(&self, d: &Device) -> Address {
        let now = self.now();
        let signed = self.e().host_address_for(&d.rec.id, now).unwrap();
        Address::open(&signed).unwrap()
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

#[tokio::test]
async fn binds_the_token_and_renews_the_binding() {
    let fx = Fixture::new().await;
    assert_eq!(fx.push.status(), PushStatus::None);
    fx.register();
    assert_eq!(fx.push.status(), PushStatus::Binding);

    fx.push.tick().await;
    let bind = fx.gw.take("/v1/bind");
    assert_eq!(bind.len(), 1);
    let owner = b64(&fx.keys.public());
    assert_eq!(
        bind[0],
        json!({"token": TOKEN, "app": "mac", "owner": owner})
    );
    // Waiting for the challenge: no second request.
    fx.push.tick().await;
    assert!(fx.gw.take("/v1/bind").is_empty());

    let c = fx.challenge();
    fx.send_challenge(&c).await;
    fx.push.tick().await;
    let confirm = fx.gw.take("/v1/bind/confirm");
    assert_eq!(confirm.len(), 1);
    let req = &confirm[0];
    assert_eq!(req["token"], TOKEN);
    assert_eq!(req["owner"], owner);
    assert_eq!(req["c"], b64(&c));
    let sig = unb64(req["sig"].as_str().unwrap()).unwrap();
    verify(fx.keys.sign.verifying_key(), &confirm_message(&c), &sig).unwrap();
    let PushStatus::Bound { expires } = fx.push.status() else {
        panic!("{:?}", fx.push.status())
    };
    assert_eq!(expires, fx.now() + BINDING_LIFETIME);
    fx.push.tick().await;
    assert!(
        fx.gw.take("/v1/bind").is_empty(),
        "a fresh binding needs nothing"
    );

    // Fewer than 30 days left: a renewal, signed with the current binding.
    fx.advance(BINDING_LIFETIME - 29 * 86_400);
    let old = fx.e().stored_binding().unwrap().binding;
    fx.push.tick().await;
    let renew = fx.gw.take("/v1/bind");
    assert_eq!(renew.len(), 1);
    let r = &renew[0]["renew"];
    assert_eq!(
        serde_json::from_value::<Signed>(r["binding"].clone()).unwrap(),
        old
    );
    assert_eq!(r["t"], fx.now());
    let sig = unb64(r["sig"].as_str().unwrap()).unwrap();
    verify(
        fx.keys.sign.verifying_key(),
        &renew_message(&old.sig, fx.now()).unwrap(),
        &sig,
    )
    .unwrap();
    assert!(
        matches!(fx.push.status(), PushStatus::Bound { .. }),
        "still bound while renewing"
    );
    fx.send_challenge(&fx.challenge()).await;
    fx.push.tick().await;
    let PushStatus::Bound { expires: renewed } = fx.push.status() else {
        panic!()
    };
    assert_eq!(renewed, fx.now() + BINDING_LIFETIME);

    // A new token needs a new binding.
    fx.push
        .set_token(&json!({"token": "ab".repeat(32), "env": "sandbox", "topic": TOPIC, "gateway": fx.gw.url, "not_after": now_ms() + 5_000}), ReadOrder::next())
        .unwrap();
    assert_eq!(fx.push.status(), PushStatus::Binding);
    fx.push.tick().await;
    let bind = fx.gw.take("/v1/bind");
    assert_eq!(bind.len(), 1);
    assert!(bind[0].get("renew").is_none());
}

#[tokio::test]
async fn failed_binds_back_off() {
    let fx = Fixture::new().await;
    fx.gw
        .answer(|path, _| (path == "/v1/bind").then(|| (500, None, json!({"error": "down"}))));
    fx.register();
    fx.push.tick().await;
    assert_eq!(fx.gw.take("/v1/bind").len(), 1);
    let PushStatus::Failed { reason } = fx.push.status() else {
        panic!()
    };
    assert!(
        reason.contains("500") && reason.contains("down"),
        "{reason}"
    );
    fx.push.tick().await;
    assert!(fx.gw.take("/v1/bind").is_empty(), "backing off");
    fx.advance(bind_backoff(1));
    fx.push.tick().await;
    assert_eq!(fx.gw.take("/v1/bind").len(), 1);

    fx.gw
        .answer(|path, _| (path == "/v1/bind").then(|| (429, Some(2000), json!({}))));
    fx.advance(bind_backoff(2));
    fx.push.tick().await;
    assert_eq!(fx.gw.take("/v1/bind").len(), 1);
    fx.advance(1999);
    fx.push.tick().await;
    assert!(fx.gw.take("/v1/bind").is_empty(), "Retry-After is honored");
    fx.advance(1);
    fx.push.tick().await;
    assert_eq!(fx.gw.take("/v1/bind").len(), 1);
}

#[tokio::test]
async fn host_addresses_are_issued_renewed_and_acknowledged() {
    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    fx.push.tick().await;
    let a = fx.host_address(&d);
    assert_eq!(a.sender_key().unwrap(), *d.sign.verifying_key());
    assert_eq!(a.body.purpose, Purpose::Peer);
    assert_eq!(a.binding.owner, b64(&fx.keys.public()));
    assert_eq!(a.body.expires, fx.now() + HOST_ADDRESS_LIFETIME);
    let first = a.body.r#gen;
    assert_eq!(fx.host_address(&d).body.r#gen, first, "kept while current");
    assert_eq!(fx.e().host_address_state(&d.rec.id), Some((0, first)));

    // No address for the device yet: nothing is pushed.
    fx.advance(RESEND_FIRST);
    fx.push.tick().await;
    assert!(fx.gw.take("/v1/push").is_empty());

    let ios = fx.give_address(&d, 1);
    fx.push.tick().await;
    let pushes = fx.gw.take("/v1/push");
    assert_eq!(pushes.len(), 1);
    let (req, msg) = d.open(&fx.keys, &pushes[0]);
    assert_eq!(pushes[0]["address"], serde_json::to_value(&ios).unwrap());
    assert_eq!(req.kind, "sealed");
    assert_eq!(req.urgent, Some(false));
    assert_eq!(req.from.as_deref(), Some(fx.keys.id_text().as_str()));
    assert!(req.expires > fx.now() && req.expires <= fx.now() + 600);
    assert_eq!(msg["t"], "host.address");
    assert_eq!(
        Address::open(&serde_json::from_value(msg["push"].clone()).unwrap())
            .unwrap()
            .body
            .r#gen,
        first
    );
    assert_eq!(msg["discovery_key"], b64(&fx.e().discovery_key().unwrap()));
    assert_eq!(msg["discovery_epoch"], fx.e().discovery().unwrap().1);
    assert!(msg["id"].is_string() && msg["expires"].as_u64().unwrap() > fx.now());

    // Sent again with backoff, until acknowledged.
    fx.push.tick().await;
    assert!(fx.gw.take("/v1/push").is_empty());
    fx.advance(resend_backoff(1));
    fx.push.tick().await;
    assert_eq!(fx.gw.take("/v1/push").len(), 1);
    let ack = Command {
        id: None,
        command_id: "ack-1".into(),
        sent_at: now_ms(),
        op: CommandOp::AddressAck {
            slot: "mac".into(),
            generation: first + 5,
        },
    };
    let r = fx.e().device_command("phone", &d.rec.id, &ack);
    assert_eq!(r.code.as_deref(), Some("bad_request"), "never issued");
    assert_eq!(fx.e().host_address_state(&d.rec.id), Some((0, first)));
    let ack = Command {
        command_id: "ack-2".into(),
        op: CommandOp::AddressAck {
            slot: "mac".into(),
            generation: first,
        },
        ..ack
    };
    let r = fx.e().device_command("phone", &d.rec.id, &ack);
    assert!(r.ok, "{r:?}");
    assert_eq!(fx.e().host_address_state(&d.rec.id), Some((first, first)));
    fx.advance(RESEND_MAX);
    fx.push.tick().await;
    assert!(fx.gw.take("/v1/push").is_empty(), "acknowledged");

    // Less than a third of its lifetime left: a new generation, pending again.
    fx.advance(HOST_ADDRESS_LIFETIME - HOST_ADDRESS_LIFETIME / 3 - RESEND_MAX + 60);
    fx.push.tick().await;
    let renewed = fx.host_address(&d);
    assert!(renewed.body.r#gen > first);
    assert_eq!(renewed.body.expires, fx.now() + HOST_ADDRESS_LIFETIME);
    assert_eq!(fx.e().pending_host_addresses(fx.now()).len(), 1);

    // A new binding: a new address.
    let owner = b64(&fx.keys.public());
    let now = fx.now();
    fx.e()
        .set_binding(&StoredBinding {
            gateway: fx.gw.url.clone(),
            binding: binding(TOKEN, "mac", &owner, now),
        })
        .unwrap();
    fx.push.tick().await;
    assert!(fx.host_address(&d).body.r#gen > renewed.body.r#gen);

    // Revoking another device replaces the discovery key: a new address carries it.
    let other = fx.pair("pad");
    fx.push.tick().await;
    let before = fx.host_address(&d).body.r#gen;
    fx.e().revoke_device("pad").unwrap();
    assert_eq!(fx.e().host_address_state(&other.rec.id), None, "dropped");
    fx.push.tick().await;
    assert!(fx.host_address(&d).body.r#gen > before);
}

#[tokio::test]
async fn status_warns_of_a_device_address_that_isnt_renewed() {
    let fx = Fixture::new().await;
    let phone = fx.pair("phone");
    let pad = fx.pair("pad");
    let _without = fx.pair("no push");
    fx.give_address(&phone, 1);
    fx.give_address(&pad, 1);
    let start = fx.now();
    let ends = start + DEVICE_ADDRESS_LIFETIME;
    assert!(fx.e().address_warnings(fx.now()).is_empty());

    // The device renews with a third of its 30 days left: nothing to say until 5 days remain.
    fx.advance(DEVICE_ADDRESS_LIFETIME - ADDRESS_WARNING - 1);
    assert!(fx.e().address_warnings(fx.now()).is_empty());
    fx.advance(1);
    let mut warnings = fx.e().address_warnings(fx.now());
    warnings.sort_by(|a, b| b.name.cmp(&a.name));
    let names: Vec<_> = warnings.iter().map(|w| w.name.as_str()).collect();
    assert_eq!(names, ["phone", "pad"]);
    assert_eq!(warnings[0].expires, ends);
    assert_eq!(
        warnings[0].describe(fx.now()),
        "push to phone stops in 5d: the device hasn't renewed its push address \
         (it does when the denrei app runs there)"
    );
    assert!(warnings[0].describe(ends - 3600).contains("stops in 1h"));

    // A newer one from the pad ends its warning; a revoked device has none.
    fx.give_address(&pad, 2);
    fx.e().revoke_device("phone").unwrap();
    assert!(fx.e().address_warnings(fx.now()).is_empty());
    let tablet = fx.pair("tablet");
    fx.give_address(&tablet, 1);

    // Past its end it can't be used, and status says so.
    fx.advance(DEVICE_ADDRESS_LIFETIME);
    let now = fx.now();
    assert_eq!(fx.e().device_address(&tablet.rec.id, "ios", now), None);
    let mut warnings = fx.e().address_warnings(now);
    warnings.sort_by(|a, b| a.name.cmp(&b.name));
    let names: Vec<_> = warnings.iter().map(|w| w.name.as_str()).collect();
    assert_eq!(names, ["pad", "tablet"]);
    assert!(
        warnings[1]
            .describe(now)
            .starts_with("push to tablet stopped today:")
    );
    let later = warnings[0].expires + 2 * 86_400;
    assert!(
        warnings[0]
            .describe(later)
            .starts_with("push to pad stopped 2d ago:")
    );

    // One marked unusable (here a 410 from the gateway) is named at once, whatever its expiry.
    let laptop = fx.pair("laptop");
    let a = fx.give_address(&laptop, 1);
    fx.e().device_address_gone(&laptop.rec.id, "ios", &a.sig);
    let warnings = fx.e().address_warnings(fx.now());
    let refused = warnings.iter().find(|w| w.name == "laptop").unwrap();
    assert!(refused.gone);
    assert!(
        refused
            .describe(fx.now())
            .starts_with("push to laptop stopped: its push address can't be used")
    );
    fx.give_address(&laptop, 2);
    assert!(
        !fx.e()
            .address_warnings(fx.now())
            .iter()
            .any(|w| w.name == "laptop")
    );
}

#[tokio::test]
async fn device_addresses_keep_the_highest_generation() {
    let fx = Fixture::new().await;
    let d = fx.pair("phone");
    let now = fx.now();
    let accept = |a: &Signed, slot: &str| {
        fx.e().accept_device_addresses(
            &d.rec.id,
            &BTreeMap::from([(slot.to_owned(), serde_json::to_value(a).unwrap())]),
            now,
        )
    };
    let ios = |g| d.address(&fx.keys, "ios", g, now);
    assert_eq!(accept(&ios(2), "ios"), vec![("ios".into(), 2)]);
    assert!(accept(&ios(1), "ios").is_empty(), "an older one is ignored");
    let held = fx.e().device_address(&d.rec.id, "ios", now).unwrap();
    assert_eq!(Address::open(&held).unwrap().body.r#gen, 2);
    assert_eq!(
        accept(&ios(2), "ios"),
        vec![("ios".into(), 2)],
        "the same one is acknowledged again"
    );
    assert_eq!(accept(&ios(3), "ios"), vec![("ios".into(), 3)]);

    // Not the device's own for this host: ignored.
    let other = Device::new("other");
    assert!(accept(&other.address(&fx.keys, "ios", 9, now), "ios").is_empty());
    let owner = b64(&pub_bytes(d.sign.verifying_key()));
    let stranger = SigningKey::random(&mut OsRng);
    let for_other = Address::issue(
        &d.sign,
        binding(TOKEN, "ios", &owner, now),
        stranger.verifying_key(),
        Purpose::Peer,
        9,
        now + 100,
    )
    .unwrap();
    assert!(accept(&for_other, "ios").is_empty(), "for another sender");
    let pairing = Address::issue(
        &d.sign,
        binding(TOKEN, "ios", &owner, now),
        fx.keys.sign.verifying_key(),
        Purpose::Pair,
        9,
        now + 100,
    )
    .unwrap();
    assert!(accept(&pairing, "ios").is_empty(), "a pairing address");
    assert!(
        accept(&d.address(&fx.keys, "ios-start", 9, now), "ios").is_empty(),
        "another slot's"
    );
    let expired = Address::issue(
        &d.sign,
        binding(TOKEN, "ios", &owner, now - 10),
        fx.keys.sign.verifying_key(),
        Purpose::Peer,
        9,
        now - 1,
    )
    .unwrap();
    assert!(accept(&expired, "ios").is_empty(), "expired");
    assert!(
        accept(&ios(9), "ios-liveactivity").is_empty(),
        "an unknown slot"
    );
    let mut forged = ios(9);
    forged.sig = b64(&[1; 64]);
    assert!(accept(&forged, "ios").is_empty(), "a bad signature");
    assert_eq!(
        Address::open(&fx.e().device_address(&d.rec.id, "ios", now).unwrap())
            .unwrap()
            .body
            .r#gen,
        3
    );

    // Over a channel, acknowledged in the result.
    let start = d.address(&fx.keys, "ios-start", 1, now);
    let cmd = Command {
        id: None,
        command_id: "addr-1".into(),
        sent_at: now_ms(),
        op: CommandOp::PushAddresses {
            addresses: BTreeMap::from([
                ("ios".into(), serde_json::to_value(ios(4)).unwrap()),
                ("ios-start".into(), serde_json::to_value(&start).unwrap()),
            ]),
        },
    };
    let r = fx.e().device_command("phone", &d.rec.id, &cmd);
    assert!(r.ok, "{r:?}");
    assert_eq!(
        r.data.unwrap(),
        json!({"acks": [{"slot": "ios", "gen": 4}, {"slot": "ios-start", "gen": 1}]})
    );
    // Not from a local client.
    let r = fx.e().command(
        "dev",
        &Command {
            command_id: "addr-2".into(),
            ..cmd
        },
    );
    assert_eq!(r.code.as_deref(), Some("not_paired"));
}

/// Pairs `d` again, as a confirmed pairing does, and takes `addresses` from it as its first
/// channel does.
fn pair_again(fx: &Fixture, rec: &mut DeviceRec, addresses: &[(&str, &Signed)]) {
    let push: BTreeMap<String, Value> = addresses
        .iter()
        .map(|(slot, a)| ((*slot).to_owned(), serde_json::to_value(a).unwrap()))
        .collect();
    let mut e = fx.e();
    e.enroll_device(rec).unwrap();
    e.confirm_enrollment(rec, fx.now());
    // The device gives its addresses once it has the answer.
    e.accept_device_addresses(&rec.id, &push, fx.now());
}

#[tokio::test]
async fn pairing_again_keeps_the_generations_and_drop_marks() {
    let fx = Fixture::new().await;
    let d = fx.pair("phone");
    let mut rec = d.rec.clone();
    let now = fx.now();
    let ios = |g| d.address(&fx.keys, "ios", g, now);
    let start = d.address(&fx.keys, "ios-start", 2, now);
    let accept = |a: &Signed| {
        fx.e().accept_device_addresses(
            &d.rec.id,
            &BTreeMap::from([("ios".to_owned(), serde_json::to_value(a).unwrap())]),
            now,
        )
    };
    let (ios4, ios5, ios6) = (ios(4), ios(5), ios(6));
    accept(&ios4);
    fx.e().accept_device_addresses(
        &d.rec.id,
        &BTreeMap::from([(
            "ios-start".to_owned(),
            serde_json::to_value(&start).unwrap(),
        )]),
        now,
    );
    // 410 for the app's address.
    fx.e().device_address_gone(&d.rec.id, "ios", &ios4.sig);

    // A pairing can't bring back an older address, nor the dropped one.
    let old = ios(3);
    pair_again(&fx, &mut rec, &[("ios", &old)]);
    assert_eq!(fx.e().device_address(&d.rec.id, "ios", now), None);
    pair_again(&fx, &mut rec, &[("ios", &ios4)]);
    assert_eq!(
        fx.e().device_address(&d.rec.id, "ios", now),
        None,
        "still dropped"
    );
    // A slot the pairing doesn't renew can't be used any more.
    assert_eq!(fx.e().device_address(&d.rec.id, "ios-start", now), None);
    // Nor afterwards by a delayed update.
    assert!(
        fx.e()
            .accept_device_addresses(
                &d.rec.id,
                &BTreeMap::from([("ios".to_owned(), serde_json::to_value(&old).unwrap())]),
                now,
            )
            .is_empty()
    );
    // A newer one is taken, by the pairing or after it.
    pair_again(&fx, &mut rec, &[("ios", &ios5)]);
    assert_eq!(fx.e().device_address(&d.rec.id, "ios", now), Some(ios5));
    // Pairing again without a token keeps the generation and marks the address.
    pair_again(&fx, &mut rec, &[]);
    assert_eq!(fx.e().device_address(&d.rec.id, "ios", now), None);
    assert_eq!(accept(&ios6), vec![("ios".to_owned(), 6)]);
    assert_eq!(fx.e().device_address(&d.rec.id, "ios", now), Some(ios6));

    // So does a revocation, and pairing after it.
    fx.e().revoke_device("phone").unwrap();
    let ios6 = ios(6);
    pair_again(&fx, &mut rec, &[("ios", &ios6)]);
    assert_eq!(fx.e().device_address(&d.rec.id, "ios", now), None);
    let ios7 = ios(7);
    pair_again(&fx, &mut rec, &[("ios", &ios7)]);
    assert_eq!(fx.e().device_address(&d.rec.id, "ios", now), Some(ios7));
}

#[tokio::test]
async fn sealed_pushes_are_opened_and_dispatched() {
    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    fx.push.tick().await;
    let now = fx.now();

    // push.addresses: kept, and acknowledged by push to the new address.
    let ios = d.address(&fx.keys, "ios", 5, now);
    let msg = signal(
        "push.addresses",
        now + 60,
        json!({"addresses": {"ios": ios}}),
    );
    fx.push.dispatch(d.push(&fx.keys, &msg)).await;
    assert_eq!(
        fx.e().device_address(&d.rec.id, "ios", now),
        Some(ios.clone())
    );
    let pushes = fx.gw.take("/v1/push");
    assert_eq!(pushes.len(), 1);
    assert_eq!(pushes[0]["address"], serde_json::to_value(&ios).unwrap());
    let (_, ack) = d.open(&fx.keys, &pushes[0]);
    assert_eq!(
        (ack["t"].as_str(), ack["slot"].as_str(), ack["gen"].as_u64()),
        (Some("address.ack"), Some("ios"), Some(5))
    );

    // address.ack for the host's address.
    let generation = fx.host_address(&d).body.r#gen;
    let msg = signal(
        "address.ack",
        now + 60,
        json!({"slot": "mac", "gen": generation}),
    );
    fx.push.dispatch(d.push(&fx.keys, &msg)).await;
    assert_eq!(
        fx.e().host_address_state(&d.rec.id),
        Some((generation, generation))
    );

    // Commands: the same path and de-duplication as channel commands.
    let stop = command(json!({"op": "turn.stop", "s": "claude:none", "gen": 3}));
    fx.push.dispatch(d.push(&fx.keys, &stop)).await;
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
            json!({"op": "liveactivity.token", "activity": "a", "s": "claude:x"}),
            "bad_request",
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
        fx.push.dispatch(d.push(&fx.keys, &m)).await;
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
    fx.push.dispatch(d.push(&fx.keys, &newer)).await;
    let r = stored(&fx, &newer).unwrap();
    assert_eq!(r.code.as_deref(), Some("outdated"));
    assert_eq!(r.detail, Some(json!({"code": "mac_too_old"})));
    assert_eq!(
        fx.e().outdated_devices(),
        vec![("phone".to_owned(), crate::engine::TooOld::Mac)]
    );
    for extreme in [i64::MIN, i64::MAX] {
        let mut m = command(json!({"op": "turn.stop", "s": "claude:x", "gen": 1}));
        m["sent_at"] = json!(extreme);
        fx.push.dispatch(d.push(&fx.keys, &m)).await;
        assert_eq!(
            stored(&fx, &m).and_then(|r| r.code).as_deref(),
            Some("stale")
        );
    }
    let mut old = command(json!({"op": "turn.stop", "s": "claude:x", "gen": 1}));
    old["sent_at"] = json!(now_ms() - 11 * 60 * 1000);
    fx.push.dispatch(d.push(&fx.keys, &old)).await;
    assert_eq!(
        stored(&fx, &old).and_then(|r| r.code).as_deref(),
        Some("stale")
    );

    // M6 offers and unknown types are ignored; so is anything malformed.
    fx.push
        .dispatch(d.push(&fx.keys, &signal("rtc.offer", now + 60, json!({}))))
        .await;
    fx.push
        .dispatch(d.push(&fx.keys, &json!({"t": "other"})))
        .await;
    fx.push.dispatch(d.push(&fx.keys, &json!([1, 2]))).await;
    for junk in [
        json!({}),
        json!({"denrei": "x"}),
        json!({"denrei": {"v": 2, "f": d.rec.id, "s": "AA"}}),
        json!({"denrei": {"v": 1, "f": d.rec.id, "s": "!!"}}),
        json!({"denrei": {"v": 1, "f": d.rec.id, "s": b64(&[0; 200])}}),
        json!({"denrei": {"v": 1, "f": "not an id", "s": "AA"}}),
        json!({"denrei": {"v": 1, "f": 5, "s": []}}),
        json!({"denrei": {"v": 1, "bind": {"c": "short", "t": "x"}}}),
        json!({"denrei": {"v": 1, "f": d.rec.id, "s": "A".repeat(MAX_SEALED_TEXT + 1)}}),
    ] {
        fx.push.dispatch(junk).await;
    }
    // Sealed by the device, but to another host.
    let elsewhere = tempfile::tempdir().unwrap();
    let other_host = HostKeys::create(elsewhere.path()).unwrap();
    let misdirected = d.push(
        &other_host,
        &signal(
            "push.addresses",
            now + 60,
            json!({"addresses": {"ios": d.address(&fx.keys, "ios", 50, now)}}),
        ),
    );
    fx.push.dispatch(misdirected).await;
    assert_eq!(
        Address::open(&fx.e().device_address(&d.rec.id, "ios", now).unwrap())
            .unwrap()
            .body
            .r#gen,
        5
    );
    assert!(fx.gw.take("/v1/push").is_empty());
}

#[tokio::test]
async fn replayed_and_expired_signals_are_dropped() {
    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    let now = fx.now();
    fx.give_address(&d, 1);
    let msg = signal(
        "push.addresses",
        now + 60,
        json!({"addresses": {"ios": d.address(&fx.keys, "ios", 2, now)}}),
    );
    let push = d.push(&fx.keys, &msg);
    fx.push.dispatch(push.clone()).await;
    assert_eq!(fx.gw.take("/v1/push").len(), 1, "acknowledged");
    fx.push.dispatch(push.clone()).await;
    assert!(fx.gw.take("/v1/push").is_empty(), "a replay is dropped");
    // The same message sealed anew is still a replay: the id is inside.
    fx.push.dispatch(d.push(&fx.keys, &msg)).await;
    assert!(fx.gw.take("/v1/push").is_empty());

    let late = signal(
        "push.addresses",
        now,
        json!({"addresses": {"ios": d.address(&fx.keys, "ios", 3, now)}}),
    );
    fx.push.dispatch(d.push(&fx.keys, &late)).await;
    let far = signal(
        "push.addresses",
        now + 3600,
        json!({"addresses": {"ios": d.address(&fx.keys, "ios", 3, now)}}),
    );
    fx.push.dispatch(d.push(&fx.keys, &far)).await;
    let bare =
        json!({"t": "push.addresses", "addresses": {"ios": d.address(&fx.keys, "ios", 3, now)}});
    fx.push.dispatch(d.push(&fx.keys, &bare)).await;
    assert!(fx.gw.take("/v1/push").is_empty());
    assert_eq!(
        Address::open(&fx.e().device_address(&d.rec.id, "ios", now).unwrap())
            .unwrap()
            .body
            .r#gen,
        2
    );
}

#[tokio::test]
async fn revoked_devices_are_ignored() {
    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    fx.give_address(&d, 1);
    fx.push.tick().await;
    assert!(fx.e().host_address_state(&d.rec.id).is_some());
    fx.e().revoke_device("phone").unwrap();
    let now = fx.now();
    assert_eq!(fx.e().host_address_state(&d.rec.id), None);
    assert_eq!(fx.e().device_address(&d.rec.id, "ios", now), None);

    let addresses = signal(
        "push.addresses",
        now + 60,
        json!({"addresses": {"ios": d.address(&fx.keys, "ios", 2, now)}}),
    );
    fx.push.dispatch(d.push(&fx.keys, &addresses)).await;
    let stop = command(json!({"op": "turn.stop", "s": "claude:x", "gen": 1}));
    fx.push.dispatch(d.push(&fx.keys, &stop)).await;
    assert!(stored(&fx, &stop).is_none(), "nothing ran");
    assert_eq!(fx.e().device_address(&d.rec.id, "ios", now), None);
    fx.advance(RESEND_MAX);
    fx.push.tick().await;
    // Only the notice that it was removed, at the address it had.
    let pushes = fx.gw.take("/v1/push");
    assert_eq!(pushes.len(), 1);
    let (_, m) = d.open(&fx.keys, &pushes[0]);
    assert_eq!(m["t"], "unpaired");
    assert_eq!(m["enrollment"], json!(d.rec.added_at));

    // A device that was never paired.
    let stranger = Device::new("stranger");
    fx.push.dispatch(stranger.push(&fx.keys, &stop)).await;
    assert!(stored(&fx, &stop).is_none());
}

#[tokio::test]
async fn a_push_prepared_before_a_revocation_is_not_sent() {
    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    fx.give_address(&d, 1);
    fx.push.tick().await;
    let msg = json!({"t": "address.ack", "slot": "ios", "gen": 1});

    // Revoked after the push was prepared: checked again right before sending.
    let stale = d.rec.clone();
    fx.e().revoke_device("phone").unwrap();
    assert!(matches!(
        fx.push.send_to_device(&stale, &msg).await,
        Err(SendFailure::NotPaired)
    ));
    // Paired anew meanwhile: the earlier enrollment gets nothing either.
    let mut rec = d.rec.clone();
    fx.e().enroll_device(&mut rec).unwrap();
    fx.e().confirm_enrollment(&rec, fx.now());
    fx.e().accept_device_addresses(
        &rec.id,
        &BTreeMap::from([(
            "ios".to_owned(),
            serde_json::to_value(d.address(&fx.keys, "ios", 2, fx.now())).unwrap(),
        )]),
        fx.now(),
    );
    assert!(matches!(
        fx.push.send_to_device(&stale, &msg).await,
        Err(SendFailure::NotPaired)
    ));
    assert!(fx.gw.take("/v1/push").is_empty());
    assert!(fx.push.send_to_device(&rec, &msg).await.is_ok());
    assert_eq!(fx.gw.take("/v1/push").len(), 1);
}

#[tokio::test]
async fn a_resend_carries_the_key_its_address_was_issued_with() {
    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    let other = fx.pair("pad");
    fx.give_address(&d, 1);
    fx.give_address(&other, 1);
    fx.push.tick().await;
    let before = b64(&fx.e().discovery_key().unwrap());
    // Revoking `pad` replaces the key, and drops pad's address with the revocation.
    fx.e().revoke_device("pad").unwrap();
    let after = b64(&fx.e().discovery_key().unwrap());
    assert_ne!(before, after);
    // d gets a new address with the new key; pushed once its channel had a minute. pad is
    // told it was removed.
    fx.push.tick().await;
    let pushes = fx.gw.take("/v1/push");
    assert_eq!(pushes.len(), 1);
    assert_eq!(other.open(&fx.keys, &pushes[0]).1["t"], "unpaired");
    fx.advance(RESEND_FIRST);
    fx.push.tick().await;
    let pushes = fx.gw.take("/v1/push");
    assert_eq!(pushes.len(), 1, "only to the device still paired");
    let (_, m) = d.open(&fx.keys, &pushes[0]);
    assert_eq!(m["t"], "host.address");
    assert_eq!(m["discovery_key"], json!(after));
    let epoch = fx.e().discovery().unwrap().1;
    assert_eq!(m["discovery_epoch"], epoch, "the new key's epoch");
    let a = Address::open(&serde_json::from_value(m["push"].clone()).unwrap()).unwrap();
    assert_eq!(
        fx.e().host_address_state(&d.rec.id),
        Some((0, a.body.r#gen))
    );
}

#[tokio::test]
async fn addresses_outside_the_gateway_range_are_refused() {
    let fx = Fixture::new().await;
    let d = fx.pair("phone");
    let now = fx.now();
    let owner = b64(&pub_bytes(d.sign.verifying_key()));
    let body = |v: u32, generation: u64, expires: u64| {
        Signed::seal(
            &d.sign,
            denrei_proto::push::CTX_ADDRESS,
            &denrei_proto::push::AddressBody {
                v,
                binding: binding(TOKEN, "ios", &owner, now),
                sender: b64(&pub_bytes(fx.keys.sign.verifying_key())),
                purpose: Purpose::Peer,
                r#gen: generation,
                expires,
            },
        )
        .unwrap()
    };
    let accept = |a: &Signed| {
        fx.e().accept_device_addresses(
            &d.rec.id,
            &BTreeMap::from([("ios".to_owned(), serde_json::to_value(a).unwrap())]),
            now,
        )
    };
    let limit = crate::engine::MAX_SAFE_INTEGER;
    assert!(accept(&body(2, 1, now + 100)).is_empty(), "another version");
    assert!(
        accept(&body(1, limit + 1, now + 100)).is_empty(),
        "gen too large"
    );
    assert!(
        accept(&body(1, u64::MAX, now + 100)).is_empty(),
        "gen too large"
    );
    assert!(
        accept(&body(1, 1, limit + 1)).is_empty(),
        "expires too large"
    );
    assert!(accept(&body(1, 1, now)).is_empty(), "expired");
    // None of them moved the slot's generation.
    assert_eq!(accept(&body(1, 1, now + 100)), vec![("ios".to_owned(), 1)]);
    assert_eq!(
        accept(&body(1, limit, now + 100)),
        vec![("ios".to_owned(), limit)]
    );
}

#[tokio::test]
async fn a_gone_address_is_dropped_and_a_newer_one_used() {
    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    fx.push.tick().await;
    let first = fx.give_address(&d, 1);
    fx.gw.answer(|path, _| {
        (path == "/v1/push").then(|| (410, None, json!({"error": "Unregistered"})))
    });
    fx.advance(RESEND_FIRST);
    fx.push.tick().await;
    assert_eq!(fx.gw.take("/v1/push").len(), 1);
    let now = fx.now();
    assert_eq!(
        fx.e().device_address(&d.rec.id, "ios", now),
        None,
        "not used again"
    );
    fx.advance(RESEND_MAX);
    fx.push.tick().await;
    assert!(fx.gw.take("/v1/push").is_empty());
    // The same generation again doesn't revive it.
    let acks = fx.e().accept_device_addresses(
        &d.rec.id,
        &BTreeMap::from([("ios".to_owned(), serde_json::to_value(&first).unwrap())]),
        fx.now(),
    );
    assert_eq!(acks, vec![("ios".to_owned(), 1)]);
    assert_eq!(fx.e().device_address(&d.rec.id, "ios", fx.now()), None);

    *fx.gw.respond.lock().unwrap() = None;
    let second = fx.give_address(&d, 2);
    fx.push.tick().await;
    let pushes = fx.gw.take("/v1/push");
    assert_eq!(pushes.len(), 1);
    assert_eq!(pushes[0]["address"], serde_json::to_value(&second).unwrap());
}

#[tokio::test]
async fn a_rate_limited_push_waits() {
    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    fx.push.tick().await;
    fx.give_address(&d, 1);
    fx.gw
        .answer(|path, _| (path == "/v1/push").then(|| (429, Some(900), json!({}))));
    fx.advance(RESEND_FIRST);
    fx.push.tick().await;
    assert_eq!(fx.gw.take("/v1/push").len(), 1);
    fx.advance(899);
    fx.push.tick().await;
    assert!(fx.gw.take("/v1/push").is_empty());
    fx.advance(1);
    fx.push.tick().await;
    assert_eq!(fx.gw.take("/v1/push").len(), 1);
    assert!(
        fx.e().device_address(&d.rec.id, "ios", fx.now()).is_some(),
        "kept"
    );
}

#[tokio::test]
async fn pushes_over_budget_are_not_sent() {
    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    fx.give_address(&d, 1);
    let big = json!({"t": "host.address", "pad": "x".repeat(4000)});
    assert!(matches!(
        fx.push.send_to_device(&d.rec, &big).await,
        Err(SendFailure::TooLarge)
    ));
    assert!(fx.gw.take("/v1/push").is_empty());
    let small = json!({"t": "host.address", "pad": "x"});
    fx.push.send_to_device(&d.rec, &small).await.unwrap();
    let pushes = fx.gw.take("/v1/push");
    assert!(serde_json::to_vec(&pushes[0]).unwrap().len() <= MAX_REQUEST);
}

#[tokio::test]
async fn a_pairing_address_needs_a_binding() {
    let fx = Fixture::new().await;
    let ticket = [3u8; 32];
    assert!(
        fx.push
            .pairing_address(&ticket, Duration::from_secs(300))
            .is_none()
    );
    let fx = fx.bound().await;
    let signed = fx
        .push
        .pairing_address(&ticket, Duration::from_secs(300))
        .unwrap();
    let a = Address::open(&signed).unwrap();
    assert_eq!(a.body.purpose, Purpose::Pair);
    assert_eq!(
        a.sender_key().unwrap(),
        *pair_push_key(&ticket).verifying_key()
    );
    assert_eq!(a.body.expires, fx.now() + 300);
    let next = Address::open(
        &fx.push
            .pairing_address(&ticket, Duration::from_secs(300))
            .unwrap(),
    )
    .unwrap();
    assert!(
        next.body.r#gen > a.body.r#gen,
        "one counter for every address"
    );
}

#[tokio::test]
async fn push_token_needs_a_not_after_a_few_seconds_ahead() {
    let fx = Fixture::new().await;
    let services = crate::control::Services {
        local: None,
        keys: Some(fx.keys.clone()),
        pairing: Pairing::default(),
        push: Some(fx.push.clone()),
        internet: None,
        channels: Default::default(),
        peers: Default::default(),
    };
    let ask = |not_after: Option<i64>| {
        let mut args = json!({"token": TOKEN, "env": "sandbox", "topic": TOPIC});
        if let Some(t) = not_after {
            args["not_after"] = json!(t);
        }
        let reply = crate::control::app(
            &fx.engine,
            &services,
            "push_token",
            &args,
            ReadOrder::next(),
        );
        serde_json::to_value(reply).unwrap()["output"].clone()
    };
    assert!(
        ask(None)["error"]
            .as_str()
            .unwrap()
            .starts_with("not_after:")
    );
    // Past: expired, and nothing is kept.
    assert_eq!(
        ask(Some(now_ms() - 1)),
        json!({"ok": false, "code": "expired"})
    );
    assert!(fx.e().push_token().is_none());
    // Too far ahead: invalid.
    assert!(
        ask(Some(now_ms() + MAX_TOKEN_WINDOW_MS + 5_000))["error"]
            .as_str()
            .unwrap()
            .starts_with("not_after:")
    );
    assert!(fx.e().push_token().is_none());
    assert_eq!(ask(Some(now_ms() + 5_000)), json!({"ok": true}));
    assert_eq!(fx.e().push_token().unwrap().token.as_deref(), Some(TOKEN));
}

#[tokio::test]
async fn a_push_token_read_before_one_kept_is_superseded() {
    let fx = Fixture::new().await;
    let args = |token: &str| json!({"token": token, "env": "sandbox", "topic": TOPIC, "gateway": fx.gw.url, "not_after": now_ms() + 5_000});
    let older = "a1".repeat(32);
    let newer = "b2".repeat(32);
    // Read in the order A, B; B is committed first.
    let a = ReadOrder::next();
    let b = ReadOrder::next();
    assert_eq!(
        fx.push.set_token(&args(&newer), b).unwrap(),
        TokenApplied::Applied { changed: true }
    );
    // A's commit comes after B's: refused, and B's token stays.
    assert_eq!(
        fx.push.set_token(&args(&older), a).unwrap(),
        TokenApplied::Superseded
    );
    assert_eq!(fx.e().push_token().unwrap().token, Some(newer.clone()));
    // A request read after B is kept as before.
    assert_eq!(
        fx.push.set_token(&args(&older), ReadOrder::next()).unwrap(),
        TokenApplied::Applied { changed: true }
    );
    assert_eq!(fx.e().push_token().unwrap().token, Some(older));
}

#[tokio::test]
async fn a_superseded_push_token_is_reported() {
    let fx = Fixture::new().await;
    let services = crate::control::Services {
        local: None,
        keys: Some(fx.keys.clone()),
        pairing: Pairing::default(),
        push: Some(fx.push.clone()),
        internet: None,
        channels: Default::default(),
        peers: Default::default(),
    };
    let args =
        json!({"token": TOKEN, "env": "sandbox", "topic": TOPIC, "not_after": now_ms() + 5_000});
    let (a, b) = (ReadOrder::next(), ReadOrder::next());
    let reply = |read| {
        let reply = crate::control::app(&fx.engine, &services, "push_token", &args, read);
        serde_json::to_value(reply).unwrap()["output"].clone()
    };
    assert_eq!(reply(b), json!({"ok": true}));
    assert_eq!(reply(a), json!({"ok": false, "code": "superseded"}));
}

#[test]
fn token_arguments_are_checked() {
    let ok = parse_token(&json!({"token": TOKEN, "env": "production", "topic": TOPIC, "gateway": "https://gw.example/"}), false).unwrap();
    assert_eq!(ok.gateway.as_deref(), Some("https://gw.example"));
    let none = parse_token(&json!({"env": "sandbox", "topic": TOPIC}), false).unwrap();
    assert!(none.token.is_none() && none.gateway.is_none());
    for bad in [
        json!({"token": TOKEN.to_uppercase(), "env": "sandbox", "topic": TOPIC}),
        json!({"token": "abc", "env": "sandbox", "topic": TOPIC}),
        json!({"token": 5, "env": "sandbox", "topic": TOPIC}),
        json!({"token": TOKEN, "env": "staging", "topic": TOPIC}),
        json!({"token": TOKEN, "env": "sandbox", "topic": "a b"}),
        json!({"token": TOKEN, "env": "sandbox", "topic": TOPIC, "gateway": "http://gw.example"}),
        json!({"token": TOKEN, "env": "sandbox", "topic": TOPIC, "gateway": "http://127.0.0.1:8787"}),
        json!({"token": TOKEN, "env": "sandbox", "topic": TOPIC, "gateway": "https://10.1.2.3"}),
        json!({"token": TOKEN, "env": "sandbox", "topic": TOPIC, "gateway": "https://mac.local"}),
    ] {
        assert!(parse_token(&bad, false).is_err(), "{bad}");
    }
    // With push.gateway in the config, the app's gateway isn't used: one that isn't public
    // is ignored rather than refused.
    let local = json!({"token": TOKEN, "env": "sandbox", "topic": TOPIC, "gateway": "http://127.0.0.1:8787"});
    assert_eq!(parse_token(&local, true).unwrap().gateway, None);
    let empty = json!({"token": TOKEN, "env": "sandbox", "topic": TOPIC, "gateway": ""});
    assert_eq!(parse_token(&empty, false).unwrap().gateway, None);
}

/// A channel as the application protocol sees it.
struct TestIo {
    rx: tokio::sync::mpsc::Receiver<String>,
    tx: tokio::sync::mpsc::Sender<denrei_proto::ServerMessage>,
    /// Tracked command results are never written.
    lose_tracked: bool,
}

impl crate::control::ClientIo for TestIo {
    async fn recv(&mut self) -> anyhow::Result<Option<String>> {
        Ok(self.rx.recv().await)
    }

    async fn send(&mut self, msg: &denrei_proto::ServerMessage) -> anyhow::Result<()> {
        self.tx
            .send(msg.clone())
            .await
            .map_err(|_| anyhow::anyhow!("gone"))
    }

    async fn send_then(
        &mut self,
        msg: &denrei_proto::ServerMessage,
        then: Box<dyn FnOnce() + Send>,
    ) -> anyhow::Result<()> {
        self.send(msg).await?;
        if self.lose_tracked && matches!(msg, denrei_proto::ServerMessage::Result(_)) {
            // As a connection that ends before the frame is written.
            drop(then);
            anyhow::bail!("the connection closed");
        }
        then();
        Ok(())
    }
}

#[tokio::test]
async fn a_channel_carries_the_host_address_until_acknowledged() {
    use denrei_proto::ServerMessage;
    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let (out_tx, mut out) = tokio::sync::mpsc::channel(64);
    let client = crate::control::Client::device("phone".into(), d.rec.id.clone(), d.rec.added_at);
    tokio::spawn(crate::control::serve_client(
        fx.engine.clone(),
        client,
        TestIo {
            rx: in_rx,
            tx: out_tx,
            lose_tracked: false,
        },
    ));
    in_tx
        .send(json!({"t": "hello", "app": {"version": "test"}, "clock": now_ms()}).to_string())
        .await
        .unwrap();
    let Some(ServerMessage::Welcome(w)) = out.recv().await else {
        panic!("expected welcome")
    };
    let a = Address::open(&w.host.push.expect("host.push")).unwrap();
    assert_eq!(a.sender_key().unwrap(), *d.sign.verifying_key());
    assert!(w.host.discovery_key.is_some());
    assert_eq!(w.host.discovery_epoch, Some(fx.e().discovery().unwrap().1));
    assert!(matches!(out.recv().await, Some(ServerMessage::CaughtUp)));

    let ack = json!({"t": "cmd", "command_id": "a1", "sent_at": now_ms(), "op": "address.ack", "slot": "mac", "gen": a.body.r#gen});
    in_tx.send(ack.to_string()).await.unwrap();
    let Some(ServerMessage::Result(r)) = out.recv().await else {
        panic!()
    };
    assert!(r.ok, "{r:?}");
    assert_eq!(
        fx.e().host_address_state(&d.rec.id),
        Some((a.body.r#gen, a.body.r#gen))
    );

    // A new binding: the open channel gets the new address, with its key.
    let owner = b64(&fx.keys.public());
    let now = fx.now();
    fx.e()
        .set_binding(&StoredBinding {
            gateway: fx.gw.url.clone(),
            binding: binding(TOKEN, "mac", &owner, now + 1),
        })
        .unwrap();
    fx.push.tick().await;
    let Some(ServerMessage::Host(update)) = out.recv().await else {
        panic!("expected a host update")
    };
    let key = b64(&fx.e().discovery_key().unwrap());
    assert_eq!(
        update.discovery_key.as_deref(),
        Some(key.as_str()),
        "the same key"
    );
    assert_eq!(update.discovery_epoch, Some(fx.e().discovery().unwrap().1));
    let next = Address::open(&update.push.unwrap()).unwrap();
    assert!(next.body.r#gen > a.body.r#gen);
}

/// Opens a channel for `d` and reads up to `caught_up`; returns the input, the output and
/// the welcome.
async fn open_channel(
    fx: &Fixture,
    d: &Device,
    lose_tracked: bool,
) -> (
    tokio::sync::mpsc::Sender<String>,
    tokio::sync::mpsc::Receiver<denrei_proto::ServerMessage>,
    denrei_proto::Welcome,
) {
    use denrei_proto::ServerMessage;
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

/// `launch.models` over a device's channel: Codex's catalog as last read (an empty list
/// without one), Claude Code's list. A sealed one is refused.
#[tokio::test]
async fn a_channel_gets_codexs_models() {
    use denrei_proto::{AgentModel, LaunchModels, ServerMessage};
    let fx = Fixture::new().await.bound().await;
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
    assert_eq!(ask(1, "codex").await, LaunchModels::default());
    let model = AgentModel {
        model: "gpt-a".into(),
        name: "GPT-A".into(),
        default_effort: Some("low".into()),
        efforts: vec!["low".into(), "persistent".into()],
    };
    fx.e()
        .set_codex_models(Arc::new(crate::launch::models::Catalog::with_models(vec![
            model.clone(),
        ])));
    assert_eq!(ask(2, "codex").await.models, std::slice::from_ref(&model));
    let claude = ask(3, "claude").await.models;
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

#[tokio::test]
async fn an_unacknowledged_address_is_offered_again_with_its_key() {
    use denrei_proto::ServerMessage;
    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    tokio::time::pause();
    let (_in, mut out, w) = open_channel(&fx, &d, false).await;
    let first = w.host.push.unwrap();
    // The key the address was issued with, which welcome carries too.
    let key = b64(&fx.e().discovery_key().unwrap());
    assert_eq!(w.host.discovery_key.as_deref(), Some(key.as_str()));

    tokio::time::advance(crate::control::ADDRESS_OFFER_AGAIN + Duration::from_secs(1)).await;
    let Some(ServerMessage::Host(update)) = out.recv().await else {
        panic!("expected the address again")
    };
    assert_eq!(update.push.as_ref(), Some(&first));
    assert_eq!(update.discovery_key.as_deref(), Some(key.as_str()));
    assert_eq!(update.discovery_epoch, Some(fx.e().discovery().unwrap().1));

    // Acknowledged: no more offers.
    let generation = Address::open(&first).unwrap().body.r#gen;
    fx.e()
        .host_address_acked(&d.rec.id, "mac", generation)
        .unwrap();
    tokio::time::advance(crate::control::ADDRESS_OFFER_AGAIN + Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert!(out.try_recv().is_err());
}

#[tokio::test]
async fn outdated_or_odd_challenges_are_not_confirmed() {
    let fx = Fixture::new().await;
    fx.register();
    fx.push.tick().await;
    fx.gw.take("/v1/bind");
    let c = b64(&fx.challenge());
    for t in [u64::MAX, 0, fx.now() - CHALLENGE_MAX_AGE, fx.now() + 3600] {
        fx.push
            .dispatch(json!({"denrei": {"v": 1, "bind": {"c": c, "t": t}}}))
            .await;
        fx.push.tick().await;
    }
    assert!(fx.gw.take("/v1/bind/confirm").is_empty());
    assert_eq!(fx.push.status(), PushStatus::Binding);
}

#[tokio::test]
async fn results_of_sealed_commands_reach_the_next_channel() {
    use denrei_proto::ServerMessage;
    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    fx.push.tick().await;
    let stop = command(json!({"op": "turn.stop", "s": "claude:none", "gen": 3}));
    fx.push.dispatch(d.push(&fx.keys, &stop)).await;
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
    use denrei_proto::{ClientMessage, ServerMessage};
    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    let mut ids = Vec::new();
    for _ in 0..101 {
        let msg = command(json!({"op": "turn.stop", "s": "claude:none", "gen": 3}));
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

#[tokio::test]
async fn the_push_request_is_bounded() {
    let fx = Fixture::new().await;
    let services = crate::control::Services {
        local: None,
        keys: Some(fx.keys.clone()),
        pairing: Pairing::default(),
        push: Some(fx.push.clone()),
        internet: None,
        channels: Default::default(),
        peers: Default::default(),
    };
    let ask = |payload: Value| {
        let reply = crate::control::app(
            &fx.engine,
            &services,
            "push",
            &json!({"payload": payload}),
            ReadOrder::next(),
        );
        serde_json::to_value(reply).unwrap()["output"].clone()
    };
    assert_eq!(ask(json!({"aps": {}})), json!({"ok": true}));
    let big = json!({"denrei": {"v": 1, "s": "x".repeat(MAX_PUSH_PAYLOAD)}});
    assert!(ask(big)["error"].as_str().unwrap().contains("too large"));

    // At most a few at once: then the Mac app hears that the daemon is busy.
    let mut held = Vec::new();
    for _ in 0..MAX_IN_FLIGHT {
        held.push(fx.push.0.in_flight.clone().acquire_owned().await.unwrap());
    }
    assert_eq!(ask(json!({"aps": {}})), json!({"error": "busy"}));
    drop(held);
    assert_eq!(ask(json!({"aps": {}})), json!({"ok": true}));
}

/// The gateway's payloads for the sealed pushes the daemon sends to the iOS app, as
/// gateway/test/payloads.test.ts fixes them.
#[test]
fn the_apns_payload_matches_the_gateways_bytes() {
    const FROM: &str = "ykbjkeoztnf3kcbggijz4qhgjm";
    const URGENT: &str = concat!(
        r#"{"aps":{"alert":{"title":"denrei","loc-key":"Your Mac answered"},"#,
        r#""content-available":1,"mutable-content":1},"#,
        r#""denrei":{"v":1,"f":"ykbjkeoztnf3kcbggijz4qhgjm","s":"c2VhbGVk"}}"#
    );
    const BACKGROUND: &str = concat!(
        r#"{"aps":{"content-available":1},"#,
        r#""denrei":{"v":1,"f":"ykbjkeoztnf3kcbggijz4qhgjm","s":"c2VhbGVk"}}"#
    );
    assert_eq!(apns_payload(FROM, "c2VhbGVk", true), URGENT);
    assert_eq!(apns_payload(FROM, "c2VhbGVk", false), BACKGROUND);
    assert_eq!(apns_payload_len(FROM, "c2VhbGVk", true), URGENT.len());
    assert_eq!(apns_payload_len(FROM, "c2VhbGVk", false), BACKGROUND.len());
}

#[tokio::test]
async fn a_4xx_refuses_a_push_and_a_5xx_may_have_sent_it() {
    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    fx.give_address(&d, 1);
    let msg = json!({"t": "host.address"});
    fx.gw.answer(|path, _| {
        (path == "/v1/push").then(|| (400, None, json!({"error": "BadDeviceToken"})))
    });
    assert!(matches!(
        fx.push.send_to_device(&d.rec, &msg).await,
        Err(SendFailure::Refused(_))
    ));
    fx.gw.answer(|path, _| {
        (path == "/v1/push").then(|| (502, None, json!({"error": "unreachable"})))
    });
    assert!(matches!(
        fx.push.send_to_device(&d.rec, &msg).await,
        Err(SendFailure::Failed(_))
    ));
    // APNs's own answer, passed on: not delivered. A passing one may go again.
    for (reason, unreachable) in [
        ("BadTopic", false),
        ("ServiceUnavailable", true),
        ("ExpiredProviderToken", true),
        ("", true),
        ("unreachable", false),
    ] {
        fx.gw.answer(move |path, _| {
            (path == "/v1/push").then(|| (502, None, json!({"error": "APNs", "reason": reason})))
        });
        let r = fx.push.send_to_device(&d.rec, &msg).await;
        match (reason, unreachable) {
            ("unreachable", _) => assert!(matches!(r, Err(SendFailure::Failed(_))), "{r:?}"),
            (_, true) => assert!(matches!(r, Err(SendFailure::Unreachable(_))), "{r:?}"),
            (_, false) => assert!(matches!(r, Err(SendFailure::Refused(_))), "{r:?}"),
        }
    }
    // A gateway that can't send yet sent nothing.
    fx.gw.answer(|path, _| {
        (path == "/v1/push").then(|| (500, None, json!({"error": "misconfigured"})))
    });
    assert!(matches!(
        fx.push.send_to_device(&d.rec, &msg).await,
        Err(SendFailure::Unreachable(_))
    ));
}

/// Pushes of any shape, and sealed messages from a paired device with bodies of any shape:
/// handled without a panic (docs/spec/06-security.md#fuzzing). Well-formed, fresh commands
/// with arbitrary fields each get a stored result. Commands are kept to those that act on
/// sessions, of which there are none: nothing is launched or written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn any_push_is_handled() {
    use proptest::prelude::*;
    use proptest::test_runner::{Config as Runner, TestRunner};

    fn text() -> impl Strategy<Value = String> {
        prop_oneof![
            prop::sample::select(vec![
                "cmd",
                "push.addresses",
                "address.ack",
                "rtc.offer",
                "pair.offer",
                "prompt.send",
                "approval.decide",
                "turn.stop",
                "session.rc_off",
                "session.rename",
                "session.end",
                "claude:s1",
                "allow",
                "deny",
                "",
            ])
            .prop_map(str::to_owned),
            "\\PC{0,24}",
        ]
    }
    fn json() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::Bool),
            any::<i64>().prop_map(Value::from),
            any::<u64>().prop_map(Value::from),
            text().prop_map(Value::String),
        ];
        leaf.prop_recursive(3, 24, 6, |inner| {
            let key = prop_oneof![
                prop::sample::select(vec![
                    "t",
                    "op",
                    "s",
                    "v",
                    "f",
                    "denrei",
                    "bind",
                    "c",
                    "command_id",
                    "sent_at",
                    "gen",
                    "text",
                    "decision",
                    "label",
                    "addresses",
                    "gen",
                    "ice",
                    "aps",
                ])
                .prop_map(str::to_owned),
                "[a-z_]{1,8}",
            ];
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
                prop::collection::btree_map(key, inner, 0..6)
                    .prop_map(|m| Value::Object(m.into_iter().collect())),
            ]
        })
    }
    /// A message a device could seal: mostly well-formed at the top, anything below.
    fn body() -> impl Strategy<Value = Value> {
        (
            text(),
            prop::option::of(text()),
            prop::option::of("[0-9a-f-]{0,40}"),
            prop::option::of(any::<i64>()),
            prop::collection::btree_map("[a-z_]{1,8}", json(), 0..4),
        )
            .prop_map(|(t, op, id, sent, rest)| {
                let mut m: serde_json::Map<String, Value> = rest.into_iter().collect();
                m.insert("t".into(), json!(t));
                if let Some(op) = op {
                    // Never a launch or an upload.
                    let safe = !op.starts_with("launch") && !op.starts_with("attach");
                    m.insert(
                        "op".into(),
                        json!(if safe { op } else { "turn.stop".into() }),
                    );
                }
                if let Some(id) = id {
                    m.insert("command_id".into(), json!(id));
                }
                if let Some(sent) = sent {
                    m.insert("sent_at".into(), json!(sent));
                }
                Value::Object(m)
            })
    }

    /// A fresh command for this enrollment, of an allowed kind or another, with arbitrary
    /// values in its fields.
    fn fresh_command() -> impl Strategy<Value = Value> {
        (
            prop::sample::select(vec![
                "prompt.send",
                "approval.decide",
                "turn.stop",
                "liveactivity.token",
                "liveactivity.end",
                "session.rename",
                "vocab.get",
                "x",
            ]),
            prop::collection::btree_map(
                prop::sample::select(vec![
                    "s",
                    "gen",
                    "text",
                    "epoch",
                    "after_seq",
                    "n",
                    "decision",
                    "digest",
                    "token",
                    "ref",
                    "activity",
                    "label",
                    "x",
                ])
                .prop_map(str::to_owned),
                prop_oneof![
                    json(),
                    any::<u64>().prop_map(|n| json!(n % 8)),
                    prop::sample::select(vec!["claude:s1", "claude:none", "allow"])
                        .prop_map(|t| json!(t)),
                ],
                0..5,
            ),
            // Within the 10 minutes a command stays fresh.
            0i64..9 * 60_000,
        )
            .prop_map(|(op, fields, ago)| {
                let mut m = command(json!({"op": op}));
                for (k, v) in fields {
                    m[k] = v;
                }
                m["sent_at"] = json!(now_ms() - ago);
                m
            })
    }

    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    let handle = tokio::runtime::Handle::current();
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(32);
    let mut runner = TestRunner::new(Runner {
        cases,
        failure_persistence: None,
        ..Runner::default()
    });
    runner
        .run(
            &(0u8..3, body(), json(), fresh_command()),
            |(kind, body, outer, cmd)| {
                let payload = match kind {
                    0 => d.push(&fx.keys, &body),
                    1 => outer,
                    _ => d.push(&fx.keys, &cmd),
                };
                // A push too large to be sealed text is dropped before it is opened.
                let fits = payload["denrei"]["s"]
                    .as_str()
                    .is_some_and(|s| s.len() <= MAX_SEALED_TEXT);
                tokio::task::block_in_place(|| handle.block_on(fx.push.dispatch(payload)));
                if kind == 2 && fits {
                    prop_assert!(stored(&fx, &cmd).is_some(), "{cmd}");
                }
                Ok(())
            },
        )
        .unwrap();
    // Still working.
    let stop = command(json!({"op": "turn.stop", "s": "claude:none", "gen": 3}));
    fx.push.dispatch(d.push(&fx.keys, &stop)).await;
    assert!(stored(&fx, &stop).is_some());
}

#[tokio::test]
async fn a_sealed_push_made_for_another_enrollment_is_ignored() {
    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    fx.push.tick().await;
    let stop = || command(json!({"op": "turn.stop", "s": "claude:none", "gen": 3}));
    // Made before the device paired again with the same key, or naming none.
    let mut rec = d.rec.clone();
    rec.added_at += 1000;
    pair_again(&fx, &mut rec, &[]);
    let old = stop();
    fx.push.dispatch(d.push(&fx.keys, &old)).await;
    assert!(stored(&fx, &old).is_none());
    let mut none = stop();
    none["enrollment"] = Value::Null;
    fx.push.dispatch(d.push(&fx.keys, &none)).await;
    assert!(stored(&fx, &none).is_none());
    // Made for the enrollment that stands.
    let mut current = stop();
    current["enrollment"] = json!(rec.added_at);
    fx.push.dispatch(d.push(&fx.keys, &current)).await;
    assert_eq!(
        stored(&fx, &current).unwrap().code.as_deref(),
        Some("no_session")
    );
}

#[tokio::test]
async fn a_device_unpairing_itself_by_push_is_revoked_and_acknowledged() {
    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    fx.give_address(&d, 1);
    fx.push.tick().await;
    fx.gw.take("/v1/push");
    let now = fx.now();
    let reply = d.address(&fx.keys, "ios", 2, now);
    let unpaired = signal("unpaired", now + 60, json!({"reply": reply}));
    fx.push.dispatch(d.push(&fx.keys, &unpaired)).await;
    assert!(fx.e().device_revoked(&d.rec.id));
    let pushes = fx.gw.take("/v1/push");
    assert_eq!(pushes.len(), 1);
    assert_eq!(pushes[0]["address"], serde_json::to_value(&reply).unwrap());
    let (_, m) = d.open(&fx.keys, &pushes[0]);
    assert_eq!(m["t"], "unpaired.ack");
    assert_eq!(m["enrollment"], json!(d.rec.added_at));

    // A replay is not answered; a fresh one is (the first answer may have been lost).
    fx.push.dispatch(d.push(&fx.keys, &unpaired)).await;
    assert!(fx.gw.take("/v1/push").is_empty());
    let again = signal("unpaired", now + 60, json!({"reply": reply}));
    fx.push.dispatch(d.push(&fx.keys, &again)).await;
    let pushes = fx.gw.take("/v1/push");
    assert_eq!(pushes.len(), 1);
    assert_eq!(d.open(&fx.keys, &pushes[0]).1["t"], "unpaired.ack");

    // The device asked for it: nothing tells it again.
    assert!(fx.e().unpair_notices().is_empty());
    fx.advance(RESEND_MAX);
    fx.push.tick().await;
    assert!(fx.gw.take("/v1/push").is_empty());
}

#[tokio::test]
async fn an_unpairing_without_a_reply_is_acknowledged_at_the_address_held() {
    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    let held = fx.give_address(&d, 1);
    fx.push.tick().await;
    fx.gw.take("/v1/push");
    let now = fx.now();
    // A reply that isn't one of this device's addresses for this host is not used.
    let stranger = Device::new("stranger");
    let bad = stranger.address(&fx.keys, "ios", 1, now);
    fx.push
        .dispatch(d.push(
            &fx.keys,
            &signal("unpaired", now + 60, json!({"reply": bad})),
        ))
        .await;
    assert!(fx.e().device_revoked(&d.rec.id));
    let pushes = fx.gw.take("/v1/push");
    assert_eq!(pushes.len(), 1);
    assert_eq!(pushes[0]["address"], serde_json::to_value(&held).unwrap());
}

#[tokio::test]
async fn an_unpairing_for_another_enrollment_is_ignored() {
    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    fx.push.tick().await;
    let old = d.rec.added_at;
    let mut rec = d.rec.clone();
    rec.added_at += 1000;
    pair_again(&fx, &mut rec, &[]);
    let now = fx.now();
    let mut unpaired = signal("unpaired", now + 60, json!({}));
    unpaired["enrollment"] = json!(old);
    fx.push.dispatch(d.push(&fx.keys, &unpaired)).await;
    assert!(
        !fx.e().device_revoked(&d.rec.id),
        "the newer pairing stands"
    );
    assert!(fx.e().active_device(&d.rec.id).is_some());
    // Nor one naming no enrollment.
    let mut none = signal("unpaired", now + 60, json!({}));
    none["enrollment"] = Value::Null;
    fx.push.dispatch(d.push(&fx.keys, &none)).await;
    assert!(fx.e().active_device(&d.rec.id).is_some());
}

#[tokio::test]
async fn a_revoked_device_is_told_until_it_acknowledges() {
    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    fx.give_address(&d, 1);
    fx.push.tick().await;
    fx.gw.take("/v1/push");
    fx.e().revoke_device("phone").unwrap();
    fx.push.tick().await;
    let first = fx.gw.take("/v1/push");
    assert_eq!(first.len(), 1);
    let (_, m) = d.open(&fx.keys, &first[0]);
    assert_eq!(m["t"], "unpaired");
    assert_eq!(m["enrollment"], json!(d.rec.added_at));
    // Again with backoff.
    fx.advance(RESEND_FIRST);
    fx.push.tick().await;
    assert!(fx.gw.take("/v1/push").is_empty());
    fx.advance(RESEND_FIRST);
    fx.push.tick().await;
    let again = fx.gw.take("/v1/push");
    assert_eq!(again.len(), 1);
    assert_ne!(d.open(&fx.keys, &again[0]).1["id"], m["id"]);

    // An offer to connect from the revoked device has it told again soon: a minute after
    // the last try, not at once, however many come.
    for _ in 0..2 {
        let now = fx.now();
        fx.push
            .dispatch(d.push(&fx.keys, &signal("rtc.offer", now + 60, json!({}))))
            .await;
        fx.push.tick().await;
        assert!(fx.gw.take("/v1/push").is_empty());
    }
    fx.advance(RESEND_FIRST);
    fx.push.tick().await;
    assert_eq!(fx.gw.take("/v1/push").len(), 1);

    // Acknowledged for another enrollment: still told.
    let now = fx.now();
    let mut wrong = signal("unpaired.ack", now + 60, json!({}));
    wrong["enrollment"] = json!(d.rec.added_at + 1);
    fx.push.dispatch(d.push(&fx.keys, &wrong)).await;
    assert_eq!(fx.e().unpair_notices().len(), 1);
    // Acknowledged: no more.
    fx.push
        .dispatch(d.push(&fx.keys, &signal("unpaired.ack", now + 60, json!({}))))
        .await;
    assert!(fx.e().unpair_notices().is_empty());
    fx.advance(RESEND_MAX);
    fx.push.tick().await;
    assert!(fx.gw.take("/v1/push").is_empty());
}

#[tokio::test]
async fn telling_a_revoked_device_ends_with_its_address() {
    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    fx.give_address(&d, 1);
    fx.push.tick().await;
    fx.gw.take("/v1/push");
    fx.e().revoke_device("phone").unwrap();
    // Gone: dropped after one try.
    fx.gw.answer(|path, _| {
        (path == "/v1/push").then(|| (410, None, json!({"error": "Unregistered"})))
    });
    fx.push.tick().await;
    assert_eq!(fx.gw.take("/v1/push").len(), 1);
    assert!(fx.e().unpair_notices().is_empty());
    fx.gw.answer_normally();

    // Expired: dropped without a try.
    let p = fx.pair("pad");
    fx.give_address(&p, 1);
    fx.push.tick().await;
    fx.gw.take("/v1/push");
    fx.e().revoke_device("pad").unwrap();
    fx.advance(DEVICE_ADDRESS_LIFETIME + 1);
    fx.push.tick().await;
    assert!(fx.gw.take("/v1/push").is_empty());
    assert!(fx.e().unpair_notices().is_empty());
}

#[tokio::test]
async fn pairing_again_ends_telling_the_device() {
    let fx = Fixture::new().await.bound().await;
    let d = fx.pair("phone");
    fx.give_address(&d, 1);
    fx.push.tick().await;
    fx.gw.take("/v1/push");
    fx.e().revoke_device("phone").unwrap();
    assert_eq!(fx.e().unpair_notices().len(), 1);
    // A pairing taken back before its answer was written leaves the notice.
    let mut taken_back = d.rec.clone();
    let previous = fx.e().enroll_device(&mut taken_back).unwrap();
    fx.e().abandon_enrollment(&taken_back, previous);
    assert!(fx.e().device_revoked(&d.rec.id));
    assert_eq!(fx.e().unpair_notices().len(), 1);
    let mut rec = d.rec.clone();
    rec.added_at += 1000;
    pair_again(&fx, &mut rec, &[]);
    fx.push.tick().await;
    assert!(fx.gw.take("/v1/push").is_empty());
    assert!(fx.e().unpair_notices().is_empty());
}
