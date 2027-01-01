//! What a device may say of its notifications, the sender's tries, and a hub's desk, against a
//! gateway made of a list of answers.

use std::collections::VecDeque;

use denrei_proto::notify::{
    ADDRESS_LIFETIME, CTX_ADDRESS, Environment, HubRef, ReplyKey, Service, open_content, seal_token,
};
use denrei_proto::sealed::box_public;
use p256::SecretKey;
use p256::elliptic_curve::Generate;
use tokio::net::TcpListener;

use super::*;
use crate::engine::tests::launched_as;
use crate::engine::{HookCall, HookReply, StopPoll};
use crate::relay::tests::{Device, Fixture};
use denrei_proto::Agent;
use serde_json::{Value, json};

/// A device's key for notifications.
pub(crate) struct Phone {
    pub d: Device,
    pub key: SecretKey,
}

impl Phone {
    pub(crate) fn new(d: Device) -> Self {
        let key = SecretKey::generate_from_rng(&mut OsRng);
        Self { d, key }
    }

    pub(crate) fn key(&self) -> String {
        b64(&box_public(&self.key))
    }

    pub(crate) fn address(&self, host: &[u8], enrollment: i64, hubs: Vec<HubRef>) -> Signed {
        self.expiring(host, enrollment, hubs, now_secs() + ADDRESS_LIFETIME)
    }

    fn expiring(&self, host: &[u8], enrollment: i64, hubs: Vec<HubRef>, expires: u64) -> Signed {
        let gateway = box_public(&SecretKey::generate_from_rng(&mut OsRng));
        let body = AddressBody {
            v: 1,
            device: b64(&self.d.rec.sign_key),
            host: b64(host),
            enrollment,
            service: Service::Apns,
            app: "app.example".into(),
            env: Some(Environment::Development),
            token: seal_token(&gateway, self.d.sign.verifying_key(), &[7; 32], &mut OsRng).unwrap(),
            hubs,
            expires,
        };
        Signed::seal(&self.d.sign, CTX_ADDRESS, &body).unwrap()
    }

    /// What it says to the Mac with key `host`, which it is paired with as its record says.
    pub(crate) fn wants(&self, host: &[u8], on: &[&str]) -> Settings {
        let address = self.address(host, self.d.rec.added_at, vec![]);
        read(on, &address, &self.key(), &[]).unwrap().unwrap()
    }
}

fn read(
    on: &[&str],
    address: &Signed,
    key: &str,
    hubs: &[NotifyHub],
) -> Result<Option<Settings>, &'static str> {
    let on: Vec<String> = on.iter().map(|&s| s.into()).collect();
    settings(&on, Some(address), Some(key), hubs)
}

#[test]
fn what_a_device_says_is_checked() {
    let fx = Fixture::new();
    let p = Phone::new(fx.pair("phone"));
    let host = fx.keys.public();
    let hub = SecretKey::generate_from_rng(&mut OsRng);
    let hub_key = b64(&box_public(&hub));
    let named = vec![HubRef {
        host: hub_key.clone(),
        enrollment: 5,
    }];
    let address = p.address(&host, 1, named);
    let entry = |addrs: &[&str]| NotifyHub {
        host: hub_key.clone(),
        box_key: hub_key.clone(),
        addrs: addrs.iter().map(|&a| a.into()).collect(),
    };
    let good = entry(&["192.168.1.20:63335", "[fd00::1]:63335"]);
    let key = p.key();

    let s = read(
        &["done", "later-kind", "done"],
        &address,
        &key,
        std::slice::from_ref(&good),
    )
    .unwrap()
    .unwrap();
    assert_eq!(s.on, [Group::Done], "a group it doesn't know is ignored");
    assert_eq!(s.hubs, std::slice::from_ref(&good));
    assert_eq!(s.address_for.host, b64(&host));
    assert_eq!(s.address_for.enrollment, 1);

    // Nothing on, or no address: nothing is wanted.
    assert_eq!(read(&[], &address, &key, &[]), Ok(None));
    assert_eq!(read(&["later-kind"], &address, &key, &[]), Ok(None));
    assert_eq!(
        settings(&["answer".into()], None, Some(&key), &[]),
        Ok(None)
    );

    // A hub that the address doesn't name couldn't pass anything on.
    let other = NotifyHub {
        host: key.clone(),
        ..good.clone()
    };
    let s = read(&["answer"], &address, &key, &[other])
        .unwrap()
        .unwrap();
    assert!(s.hubs.is_empty());

    let forged = Signed {
        sig: p.address(&host, 1, vec![]).sig,
        ..address.clone()
    };
    assert!(read(&["answer"], &forged, &key, &[]).is_err());
    let old = p.expiring(&host, 1, vec![], now_secs() - 1);
    assert!(read(&["answer"], &old, &key, &[]).is_err());
    let endless = p.expiring(&host, 1, vec![], now_secs() + 40 * 86_400);
    assert!(read(&["answer"], &endless, &key, &[]).is_err());
    assert!(read(&["answer"], &address, "AAAA", &[]).is_err());
    assert!(settings(&["answer".into()], Some(&address), None, &[]).is_err());
    for bad in [
        entry(&["mac.local:63335"]),
        entry(&["192.168.1.20"]),
        entry(&["10.0.0.1:1"; MAX_ADDRS + 1]),
        NotifyHub {
            box_key: "AAAA".into(),
            ..good.clone()
        },
    ] {
        assert!(read(&["answer"], &address, &key, &[bad]).is_err());
    }
    let many = vec![good; MAX_HUBS + 1];
    assert!(read(&["answer"], &address, &key, &many).is_err());
}

#[test]
fn the_gateways_statuses_say_what_to_do() {
    let of = |s| Answer::of_status(s, None).outcome;
    assert_eq!(of(200), Outcome::Sent);
    assert_eq!(of(410), Outcome::Gone);
    for s in [429, 502, 503, 504] {
        assert_eq!(of(s), Outcome::Later);
    }
    for s in [301, 400, 403, 413, 500] {
        assert_eq!(of(s), Outcome::Refused);
    }
    let wait = Answer::of_status(503, Some(60)).wait;
    assert_eq!(wait, Some(Duration::from_secs(60)));
}

/// The gateway's address, with one connection that gets `answer`: what was asked comes back.
async fn answers_once(answer: &'static str) -> (String, tokio::task::JoinHandle<String>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let asked = tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        let mut got = Vec::new();
        while !got.ends_with(b"{}") {
            assert!(s.read_buf(&mut got).await.unwrap() > 0);
        }
        s.write_all(answer.as_bytes()).await.unwrap();
        String::from_utf8(got).unwrap()
    });
    (url, asked)
}

#[tokio::test]
async fn the_gateway_is_asked_once_and_no_redirect_is_followed() {
    let (url, asked) = answers_once(
        "HTTP/1.1 503 Service Unavailable\r\nretry-after: 60\r\ncontent-length: 0\r\n\r\n",
    )
    .await;
    let answer = gateway(&url).notify(b"{}".to_vec()).await;
    assert_eq!(answer, Answer::of_status(503, Some(60)));
    let asked = asked.await.unwrap().to_ascii_lowercase();
    assert!(asked.starts_with("post /v1/notify http/1.1\r\n"), "{asked}");
    assert!(asked.contains("\r\ncontent-type: application/json\r\n"));
    assert!(asked.contains("\r\nuser-agent: denrei\r\n"));

    let (url, asked) = answers_once(
        "HTTP/1.1 307 Temporary Redirect\r\nlocation: http://127.0.0.1:9/\r\ncontent-length: 0\r\n\r\n",
    )
    .await;
    let answer = gateway(&url).notify(b"{}".to_vec()).await;
    assert_eq!(answer.outcome, Outcome::Refused);
    asked.await.unwrap();

    // Nobody listens.
    let answer = gateway("http://127.0.0.1:1").notify(b"{}".to_vec()).await;
    assert_eq!(answer.outcome, Outcome::Later);
}

#[test]
fn tls_has_its_provider_and_the_macs_roots() {
    let config = tls().unwrap();
    let ureq::tls::RootCerts::Specific(roots) = config.root_certs() else {
        panic!("not the Mac's");
    };
    assert!(!roots.is_empty());
}

/// A gateway that gives `answers` in order, then takes everything.
#[derive(Default)]
pub(crate) struct FakeGateway {
    answers: Mutex<VecDeque<Answer>>,
    got: Mutex<Vec<(Instant, NotifyBody)>>,
    /// It doesn't answer while someone holds this.
    busy: Arc<tokio::sync::Mutex<()>>,
}

impl FakeGateway {
    fn answering(answers: &[Answer]) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.iter().copied().collect()),
            ..Self::default()
        })
    }

    fn got(&self) -> Vec<(Instant, NotifyBody)> {
        self.got.lock().unwrap().clone()
    }
}

impl Gateway for FakeGateway {
    fn notify(&self, body: Vec<u8>) -> Asked {
        let body = serde_json::from_slice(&body).unwrap();
        self.got.lock().unwrap().push((Instant::now(), body));
        let answer = self.answers.lock().unwrap().pop_front();
        let busy = self.busy.clone();
        Box::pin(async move {
            let _free = busy.lock().await;
            answer.unwrap_or(Answer::of(Outcome::Sent))
        })
    }
}

/// A Mac whose sender runs, and a phone that wants everything.
struct Mac {
    fx: Fixture,
    phone: Phone,
    start: Instant,
}

impl Mac {
    fn new(way: Way) -> Self {
        let mac = Self::without_phone(way);
        mac.says(&["answer", "done"]);
        mac
    }

    fn without_phone(way: Way) -> Self {
        let fx = Fixture::new();
        let phone = Phone::new(fx.pair("phone"));
        let (tx, rx) = mpsc::unbounded_channel();
        fx.e().set_notices(tx, &fx.keys.public()).unwrap();
        let sender = Sender {
            engine: fx.engine.clone(),
            keys: fx.keys.clone(),
            way,
        };
        tokio::spawn(sender.run(rx));
        let start = Instant::now();
        Self { fx, phone, start }
    }

    fn says(&self, on: &[&str]) {
        let s = self.phone.wants(&self.fx.keys.public(), on);
        self.says_so(s);
    }

    fn says_so(&self, s: Settings) {
        let r = self.fx.e().notify_set(&self.phone.d.rec.id, "c1", Some(s));
        assert!(r.ok, "{r:?}");
    }

    /// Session `claude:<id>` runs a turn of the phone's, which ends.
    fn turn_ends(&self, id: &str) {
        let mut w = launched_as(&mut self.fx.e(), id);
        self.next_turn(id, &mut w);
        self.stop(id, json!({}));
    }

    fn next_turn(&self, id: &str, w: &mut crate::engine::StopWait) {
        let mut e = self.fx.e();
        let cmd = denrei_proto::Command {
            id: None,
            command_id: uuid::Uuid::now_v7().to_string(),
            sent_at: crate::util::now_ms(),
            op: denrei_proto::CommandOp::PromptSend {
                s: format!("claude:{id}"),
                text: "go".into(),
                attachments: vec![],
                epoch: None,
                after_seq: None,
                command: None,
            },
        };
        let d = &self.phone.d.rec;
        assert!(e.device_command(&d.name, &d.id, &cmd).ok);
        let StopPoll::Deliver(d) = e.stop_poll(&w.sid, w.waiter) else {
            panic!("expected a delivery")
        };
        assert!(e.confirm_delivery(&d));
        w.rx.close();
    }

    fn stop(&self, id: &str, extra: Value) -> HookReply {
        let mut input = json!({"session_id": id, "cwd": "/tmp", "permission_mode": "default",
            "last_assistant_message": "ok"});
        for (k, v) in extra.as_object().unwrap() {
            input[k] = v.clone();
        }
        self.fx.e().hook(HookCall {
            agent: Agent::Claude,
            event: "Stop".into(),
            input,
            diff: None,
            diff_token: None,
            transcript: None,
            turn_gen: None,
            base: None,
        })
    }

    /// When the gateway was asked, in seconds from the start, and what each said.
    fn told(&self, g: &FakeGateway) -> Vec<(u64, Content)> {
        g.got()
            .into_iter()
            .map(|(at, body)| (at.duration_since(self.start).as_secs(), self.open(&body)))
            .collect()
    }

    fn open(&self, body: &NotifyBody) -> Content {
        let (address, request) = body.check(now_secs()).unwrap();
        assert_eq!(address.host, b64(&self.fx.keys.public()));
        open_content(
            &self.fx.keys.id,
            &decode_id(&self.phone.d.rec.id).unwrap(),
            self.fx.keys.sign.verifying_key(),
            &self.phone.key.to_bytes(),
            &request.message,
        )
        .unwrap()
    }
}

fn later() -> Answer {
    Answer::of(Outcome::Later)
}

async fn secs(n: u64) {
    tokio::time::sleep(Duration::from_secs(n)).await;
}

#[tokio::test(start_paused = true)]
async fn a_finished_turn_is_told_after_it_held() {
    let g = FakeGateway::answering(&[]);
    let mac = Mac::new(Way::Gateway(g.clone()));
    mac.turn_ends("s1");
    secs(2).await;
    assert!(g.got().is_empty(), "not at once");
    secs(600).await;
    let told = mac.told(&g);
    assert_eq!(told.len(), 1, "once");
    let (at, c) = &told[0];
    assert_eq!(*at, 3);
    assert_eq!((c.s.as_str(), c.reason), ("claude:s1", Reason::Done));
    assert_eq!(c.enrollment, mac.phone.d.rec.added_at);
}

#[tokio::test(start_paused = true)]
async fn it_is_tried_again_for_five_minutes_and_says_the_same() {
    let g = FakeGateway::answering(&[later(); 20]);
    let mac = Mac::new(Way::Gateway(g.clone()));
    mac.turn_ends("s1");
    secs(900).await;
    let told = mac.told(&g);
    let at: Vec<u64> = told.iter().map(|(at, _)| *at).collect();
    assert_eq!(at, [3, 8, 23, 68, 158, 248]);
    assert!(told.iter().all(|(_, c)| *c == told[0].1));
    let mut ids: Vec<String> = g
        .got()
        .iter()
        .map(|(_, b)| b.check(now_secs()).unwrap().1.id)
        .collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 6, "each try is a request of its own");
}

#[tokio::test(start_paused = true)]
async fn the_gateways_wait_counts_and_a_refusal_ends_the_tries() {
    let wait = Answer::of_status(503, Some(60));
    let forever = Answer::of_status(503, Some(u64::MAX));
    let g = FakeGateway::answering(&[wait, Answer::of(Outcome::Refused), forever]);
    let mac = Mac::new(Way::Gateway(g.clone()));
    mac.turn_ends("s1");
    secs(900).await;
    let at: Vec<u64> = mac.told(&g).iter().map(|(at, _)| *at).collect();
    assert_eq!(at, [3, 63]);
    mac.turn_ends("s2");
    secs(900).await;
    assert_eq!(g.got().len(), 3, "a wait past the last try ends them");
}

#[tokio::test(start_paused = true)]
async fn what_no_longer_holds_isnt_told() {
    let g = FakeGateway::answering(&[later()]);
    let mac = Mac::new(Way::Gateway(g.clone()));
    let mut w = launched_as(&mut mac.fx.e(), "s1");
    mac.next_turn("s1", &mut w);
    let HookReply::StopWait(mut w) = mac.stop("s1", json!({})) else {
        panic!("expected a wait")
    };
    secs(1).await;
    // The next instruction came within the 3 seconds.
    mac.next_turn("s1", &mut w);
    secs(10).await;
    assert!(g.got().is_empty());
    let HookReply::StopWait(mut w) = mac.stop("s1", json!({})) else {
        panic!("expected a wait")
    };
    // And here between two tries.
    secs(4).await;
    assert_eq!(g.got().len(), 1);
    mac.next_turn("s1", &mut w);
    secs(600).await;
    assert_eq!(g.got().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn an_address_that_is_gone_is_dropped_unless_a_newer_one_came() {
    let gone = Answer::of(Outcome::Gone);
    let g = FakeGateway::answering(&[gone, gone]);
    let mac = Mac::new(Way::Gateway(g.clone()));
    // A newer address comes while the gateway answers about the earlier one.
    let busy = g.busy.clone().lock_owned().await;
    mac.turn_ends("s1");
    secs(4).await;
    assert_eq!(g.got().len(), 1);
    mac.says(&["answer", "done"]);
    drop(busy);
    secs(10).await;
    mac.turn_ends("s2");
    secs(10).await;
    assert_eq!(g.got().len(), 2, "the newer one is kept");
    mac.turn_ends("s3");
    secs(10).await;
    assert_eq!(g.got().len(), 2, "and dropped once it is gone too");
}

#[tokio::test(start_paused = true)]
async fn one_that_waited_too_long_behind_others_is_let_go() {
    let mac = Mac::new(Way::Hubs(loopback()));
    let mut told = listen(&mac.fx.engine);
    mac.turn_ends("s1");
    let n = told.try_recv().unwrap();
    let to = mac.fx.e().notice_devices(&n).remove(0);
    let g = FakeGateway::answering(&[]);
    let sender = Arc::new(Sender {
        engine: mac.fx.engine.clone(),
        keys: mac.fx.keys.clone(),
        way: Way::Gateway(g.clone()),
    });
    for (wait, tries) in [(299, 1), (301, 1)] {
        let turn = Arc::new(tokio::sync::Mutex::new(()));
        let others = turn.clone().lock_owned().await;
        let telling = sender
            .clone()
            .tell(n.clone(), to.clone(), Instant::now(), turn);
        let telling = tokio::spawn(telling);
        secs(wait).await;
        drop(others);
        telling.await.unwrap();
        assert_eq!(g.got().len(), tries);
    }
}

#[tokio::test(start_paused = true)]
async fn a_gateway_that_doesnt_answer_is_given_up_and_asked_again() {
    let g = FakeGateway::answering(&[]);
    let mac = Mac::new(Way::Gateway(g.clone()));
    let busy = g.busy.clone().lock_owned().await;
    mac.turn_ends("s1");
    secs(14).await;
    drop(busy);
    secs(600).await;
    let at: Vec<u64> = mac.told(&g).iter().map(|(at, _)| *at).collect();
    assert_eq!(at, [3, 18], "10 s, then the wait of 5 s");
}

// ---------------------------------------------------------------- hubs

/// A hub: its desk behind a listener on this computer.
struct Hub {
    fx: Fixture,
    desk: Arc<HubDesk>,
    gateway: Arc<FakeGateway>,
    /// The phone, as the hub has it paired.
    enrollment: i64,
}

impl Hub {
    fn new(phone: &Device, gateway: Arc<FakeGateway>) -> Self {
        let fx = Fixture::new();
        let mut rec = phone.rec.clone();
        rec.added_at += 77;
        let enrollment = rec.added_at;
        fx.e().add_device(rec).unwrap();
        let mut desk = HubDesk::new(fx.engine.clone(), fx.keys.clone(), gateway.clone());
        desk.since -= 3600;
        Self {
            fx,
            desk: Arc::new(desk),
            gateway,
            enrollment,
        }
    }

    /// The hub as an address names it.
    fn named(&self) -> HubRef {
        HubRef {
            host: b64(&self.fx.keys.public()),
            enrollment: self.enrollment,
        }
    }

    fn at(&self, addr: SocketAddr) -> NotifyHub {
        NotifyHub {
            host: b64(&self.fx.keys.public()),
            box_key: b64(&self.fx.keys.box_public()),
            addrs: vec![addr.to_string()],
        }
    }

    async fn listen(&self) -> SocketAddr {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let desk = self.desk.clone();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                let mut buf = Vec::new();
                let frame = loop {
                    if let Some(f) = take_frame(&mut buf).unwrap() {
                        break f;
                    }
                    if s.read_buf(&mut buf).await.unwrap() == 0 {
                        return;
                    }
                };
                if let Some(a) = desk.take(&frame).await {
                    s.write_all(&encode_frame(&a).unwrap()).await.unwrap();
                }
            }
        });
        addr
    }

    /// The hub's answer to `body`, handed in directly.
    async fn answer(&self, body: &NotifyBody) -> Outcome {
        let (frame, key) = self.seal(body);
        let answer = self.desk.take(&frame).await.expect("an answer");
        key.open(&answer).unwrap().outcome
    }

    fn seal(&self, body: &NotifyBody) -> (Vec<u8>, ReplyKey) {
        let keys = &self.fx.keys;
        seal_to_hub(&keys.id, &keys.box_public(), body, &mut OsRng).unwrap()
    }
}

fn loopback() -> hub::Check {
    Arc::new(|a: SocketAddr| a.ip().is_loopback())
}

/// Any request of a Mac with `fx`'s keys for `address`.
fn request(fx: &Fixture, address: Signed, id: u8, t: u64) -> NotifyBody {
    NotifyBody::new(&fx.keys.sign, address, [id; 16], t, &[0; 16], "AAAA".into()).unwrap()
}

#[tokio::test]
async fn a_hub_passes_on_only_what_its_own_device_allowed() {
    let mac = Fixture::new();
    let phone = Phone::new(mac.pair("phone"));
    let host = mac.keys.public();
    let hub = Hub::new(&phone.d, FakeGateway::answering(&[]));
    let good = phone.address(&host, 1, vec![hub.named()]);
    let now = now_secs();
    let body = request(&mac, good.clone(), 1, now);
    assert_eq!(hub.answer(&body).await, Outcome::Sent);
    assert_eq!(hub.gateway.got().len(), 1);
    assert_eq!(hub.gateway.got()[0].1, body, "unchanged");

    // The same request again, also in a frame of its own.
    assert_eq!(hub.answer(&body).await, Outcome::Refused);
    // One that is too old, and one signed by another Mac.
    let old = request(&mac, good.clone(), 2, now - 400);
    assert_eq!(hub.answer(&old).await, Outcome::Refused);
    let other = request(&hub.fx, good.clone(), 3, now);
    assert_eq!(hub.answer(&other).await, Outcome::Refused);
    // An address that names no hub, another pairing with it, or is by a device it doesn't have.
    let unnamed = phone.address(&host, 1, vec![]);
    let earlier = HubRef {
        enrollment: hub.enrollment - 1,
        ..hub.named()
    };
    let earlier = phone.address(&host, 1, vec![earlier]);
    let stranger = Phone::new(Device::new("stranger")).address(&host, 1, vec![hub.named()]);
    for (n, a) in [unnamed, earlier, stranger].into_iter().enumerate() {
        let body = request(&mac, a, 4 + n as u8, now);
        assert_eq!(hub.answer(&body).await, Outcome::Refused);
    }
    // A frame for another hub gets no answer.
    let elsewhere = Hub::new(&phone.d, FakeGateway::answering(&[]));
    let (frame, _) = elsewhere.seal(&request(&mac, good.clone(), 8, now));
    assert_eq!(hub.desk.take(&frame).await, None);
    assert_eq!(hub.gateway.got().len(), 1, "only the first went on");

    // The device is revoked at the hub.
    hub.fx.e().revoke_device("phone").unwrap();
    let body = request(&mac, good, 9, now);
    assert_eq!(hub.answer(&body).await, Outcome::Refused);
}

#[tokio::test]
async fn a_busy_hub_says_later_and_forgets_nothing_for_it() {
    let mac = Fixture::new();
    let phone = Phone::new(mac.pair("phone"));
    let hub = Hub::new(&phone.d, FakeGateway::answering(&[]));
    let address = phone.address(&mac.keys.public(), 1, vec![hub.named()]);
    let busy = hub.gateway.busy.clone().lock_owned().await;
    let mut passing = JoinSet::new();
    for n in 0..MAX_PASSING as u8 {
        let (frame, key) = hub.seal(&request(&mac, address.clone(), n, now_secs()));
        let desk = hub.desk.clone();
        passing.spawn(async move { key.open(&desk.take(&frame).await.unwrap()).unwrap().outcome });
    }
    while hub.gateway.got().len() < MAX_PASSING {
        tokio::task::yield_now().await;
    }
    let one_more = request(&mac, address, 200, now_secs());
    assert_eq!(hub.answer(&one_more).await, Outcome::Later);
    drop(busy);
    assert!(passing.join_all().await.iter().all(|o| *o == Outcome::Sent));
    assert_eq!(hub.answer(&one_more).await, Outcome::Sent);
}

#[tokio::test]
async fn a_local_only_mac_sends_through_the_next_hub_when_one_doesnt_take_it() {
    let mac = Mac::without_phone(Way::Hubs(loopback()));
    let away = Hub::new(&mac.phone.d, FakeGateway::answering(&[]));
    let refusing = Hub::new(
        &mac.phone.d,
        FakeGateway::answering(&[Answer::of(Outcome::Refused)]),
    );
    let hub = Hub::new(&mac.phone.d, FakeGateway::answering(&[]));
    // Nothing listens there any more.
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let nowhere = closed.local_addr().unwrap();
    drop(closed);
    let hubs = vec![
        away.at(nowhere),
        refusing.at(refusing.listen().await),
        hub.at(hub.listen().await),
    ];
    let named = vec![away.named(), refusing.named(), hub.named()];
    let host = mac.fx.keys.public();
    let address = mac.phone.address(&host, mac.phone.d.rec.added_at, named);
    let wanted = read(&["answer", "done"], &address, &mac.phone.key(), &hubs);
    mac.says_so(wanted.unwrap().unwrap());
    mac.turn_ends("s1");
    let by = Instant::now() + Duration::from_secs(20);
    while hub.gateway.got().is_empty() {
        assert!(Instant::now() < by, "nothing came");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(refusing.gateway.got().len(), 1);
    let content = mac.open(&hub.gateway.got()[0].1);
    assert_eq!(content.reason, Reason::Done);
    assert_eq!(content.s, "claude:s1");
}

#[tokio::test]
async fn a_hub_that_just_started_takes_nothing_it_may_have_taken_before() {
    let mac = Fixture::new();
    let phone = Phone::new(mac.pair("phone"));
    let mut hub = Hub::new(&phone.d, FakeGateway::answering(&[]));
    let address = phone.address(&mac.keys.public(), 1, vec![hub.named()]);
    let now = now_secs();
    let body = request(&mac, address, 1, now);
    let since = |hub: &mut Hub, s| Arc::get_mut(&mut hub.desk).unwrap().since = s;
    since(&mut hub, now - REQUEST_AHEAD);
    assert_eq!(hub.answer(&body).await, Outcome::Later);
    assert!(hub.gateway.got().is_empty());
    since(&mut hub, now - REQUEST_AHEAD - 1);
    assert_eq!(hub.answer(&body).await, Outcome::Sent);
}

#[tokio::test]
async fn the_gateways_wait_comes_through_a_hub() {
    let mac = Fixture::new();
    let phone = Phone::new(mac.pair("phone"));
    let busy = Answer::of_status(503, Some(60));
    let hub = Hub::new(&phone.d, FakeGateway::answering(&[busy]));
    let address = phone.address(&mac.keys.public(), 1, vec![hub.named()]);
    let at = hub.listen().await;
    let body = request(&mac, address, 1, now_secs());
    let answer = through(&hub.at(at), at, &loopback(), &body).await.unwrap();
    assert_eq!(answer, busy);
}

#[tokio::test]
async fn the_next_hub_isnt_asked_once_the_device_wants_nothing() {
    let mac = Mac::without_phone(Way::Hubs(loopback()));
    let first = Hub::new(&mac.phone.d, FakeGateway::answering(&[]));
    let next = Hub::new(&mac.phone.d, FakeGateway::answering(&[]));
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hubs = vec![
        first.at(silent.local_addr().unwrap()),
        next.at(next.listen().await),
    ];
    let named = vec![first.named(), next.named()];
    let host = mac.fx.keys.public();
    let address = mac.phone.address(&host, mac.phone.d.rec.added_at, named);
    let wanted = read(&["done"], &address, &mac.phone.key(), &hubs);
    mac.says_so(wanted.unwrap().unwrap());
    mac.turn_ends("s1");
    let (stream, _) = timeout(Duration::from_secs(20), silent.accept())
        .await
        .expect("the first hub is asked")
        .unwrap();
    // The user turns it off while the first hub keeps the Mac waiting.
    assert!(mac.fx.e().notify_set(&mac.phone.d.rec.id, "c2", None).ok);
    drop(stream);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(next.gateway.got().is_empty());
}

#[test]
fn only_private_addresses_are_hubs() {
    let private = |a: &str| is_private(a.parse().unwrap());
    for a in [
        "192.168.1.2",
        "10.1.2.3",
        "172.16.0.1",
        "fd12::1",
        "::ffff:10.0.0.1",
    ] {
        assert!(private(a), "{a}");
    }
    for a in [
        "203.0.113.5",
        "127.0.0.1",
        "169.254.1.1",
        "2001:db8::1",
        "fe80::1",
        "100.64.0.1",
    ] {
        assert!(!private(a), "{a}");
    }
}

// ---------------------------------------------------------------- for the drivers' tests

/// What the engine tells devices of from now on.
pub(crate) fn listen(engine: &SharedEngine) -> mpsc::UnboundedReceiver<Notice> {
    let (tx, rx) = mpsc::unbounded_channel();
    lock(engine).set_notices(tx, &[4; 65]).unwrap();
    rx
}

/// The reason of the next one.
pub(crate) async fn next(rx: &mut mpsc::UnboundedReceiver<Notice>) -> Reason {
    timeout(Duration::from_secs(30), rx.recv())
        .await
        .expect("nothing is told")
        .unwrap()
        .reason()
}

/// A desk for the Mac of `fx` as a hub, and a frame that `mac` hands it.
pub(crate) fn hub_and_frame(fx: &Fixture, mac: &Fixture) -> (Arc<HubDesk>, Vec<u8>) {
    let gateway = FakeGateway::answering(&[]);
    let mut desk = HubDesk::new(fx.engine.clone(), fx.keys.clone(), gateway);
    desk.since -= 3600;
    let phone = Phone::new(fx.pair("phone"));
    let hub = HubRef {
        host: b64(&fx.keys.public()),
        enrollment: phone.d.rec.added_at,
    };
    let address = phone.address(&mac.keys.public(), 1, vec![hub]);
    let body = request(mac, address, 1, now_secs());
    let (frame, _) = seal_to_hub(&fx.keys.id, &fx.keys.box_public(), &body, &mut OsRng).unwrap();
    (Arc::new(desk), frame)
}
