//! Notifications on the device (docs/spec/04-transport.md#notifications): what each Mac is to be
//! told of them, and what one says. The app has the system's part: the permission, the push
//! token, and showing them.

use std::sync::RwLock;

use denrei_proto::ids::{b64, id_of, pub_bytes};
use denrei_proto::notify::{
    ADDRESS_LIFETIME, AddressBody, CTX_ADDRESS, Content, Environment, HubRef, MAX_HUBS, Service,
    open_payload, seal_token,
};
use denrei_proto::rng::OsRng;
use denrei_proto::signed::Signed;
use denrei_proto::{ClientMessage, Command, CommandOp, NotifyHub, ProtoError};
use p256::SecretKey;
use serde_json::{Value, json};

use crate::{Keys, PairedHost, now_ms, now_secs, random16};

/// The groups the user turns on and off, in the order a Mac is told them.
const GROUPS: [&str; 2] = ["answer", "done"];
/// How old an event may be, in seconds: the service keeps a notification for a day.
const OLDEST: u64 = 2 * 86_400;

/// What a build of the app has for notifications.
pub struct Setup {
    /// The gateway's notification key, SEC1: tokens are sealed to it.
    pub gateway: Vec<u8>,
    pub service: Service,
    /// With APNs, and only there.
    pub env: Option<Environment>,
    /// The bundle identifier or the package name.
    pub app: String,
    /// Opens what a notification says.
    pub secret: SecretKey,
}

/// What the system lets the app do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Allowed {
    /// Whether it may show notifications; `None` before the app looked.
    pub shows: Option<bool>,
    /// The push token.
    pub token: Option<String>,
}

pub(crate) struct Notices {
    setup: Setup,
    pub allowed: RwLock<Allowed>,
}

/// What a Mac is to be told, but for when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    pub on: Vec<String>,
    token: String,
    enrollment: i64,
    hubs: Vec<(NotifyHub, i64)>,
}

impl Plan {
    /// No notifications: the Mac forgets the address.
    fn off() -> Self {
        Self {
            on: Vec::new(),
            token: String::new(),
            enrollment: 0,
            hubs: Vec::new(),
        }
    }
}

/// The groups the user wants of `host`: all, until they turned one off.
fn chosen(host: &PairedHost) -> Vec<String> {
    let on = |g: &&str| {
        host.notify_on
            .as_ref()
            .is_none_or(|on| on.iter().any(|o| o == g))
    };
    GROUPS
        .iter()
        .filter(|g| on(g))
        .map(ToString::to_string)
        .collect()
}

/// The hubs that may pass on `host`'s notifications: those it could be reached through that
/// said they do. None for a Mac that sends its own.
pub(crate) fn hubs<'a>(host: &PairedHost, all: &'a [PairedHost]) -> Vec<&'a PairedHost> {
    let passes = |h: &&PairedHost| h.hub_notify && h.enrollment.is_some() && host.goes_through(h);
    all.iter().filter(passes).take(MAX_HUBS).collect()
}

/// A hub as the Mac is told of it, and the pairing it is in.
fn named(hub: &PairedHost) -> Option<(NotifyHub, i64)> {
    let told = NotifyHub {
        host: hub.key.clone(),
        box_key: hub.box_key.clone(),
        addrs: hub.forwardable(),
    };
    Some((told, hub.enrollment?))
}

impl Notices {
    pub fn new(setup: Setup) -> Self {
        Self {
            setup,
            allowed: RwLock::default(),
        }
    }

    /// What the Mac `id` is to be told. `None`: nothing yet, as it doesn't take addresses, or
    /// there is no telling yet where they would go.
    pub fn plan(&self, id: &str, all: &[PairedHost]) -> Option<Plan> {
        let host = all.iter().find(|h| h.id == id)?;
        let allowed = self.allowed.read().unwrap();
        if host.notify != Some(true) {
            return None;
        }
        let on = chosen(host);
        if !allowed.shows? || on.is_empty() {
            return Some(Plan::off());
        }
        Some(Plan {
            on,
            token: allowed.token.clone()?,
            enrollment: host.enrollment?,
            hubs: hubs(host, all).into_iter().filter_map(named).collect(),
        })
    }

    /// `notify.set` as `plan` has it, with an address made now.
    pub fn command(
        &self,
        id: &str,
        host: &str,
        plan: &Plan,
        keys: &Keys,
    ) -> Result<Vec<u8>, ProtoError> {
        let (address, key) = if plan.on.is_empty() {
            (None, None)
        } else {
            let device = keys.signer.public();
            let token = plan.token.as_bytes();
            let address = AddressBody {
                v: 1,
                device: b64(&pub_bytes(&device)),
                host: host.into(),
                enrollment: plan.enrollment,
                service: self.setup.service,
                app: self.setup.app.clone(),
                env: self.setup.env,
                token: seal_token(&self.setup.gateway, &device, token, &mut OsRng)?,
                hubs: plan
                    .hubs
                    .iter()
                    .map(|(hub, enrollment)| HubRef {
                        host: hub.host.clone(),
                        enrollment: *enrollment,
                    })
                    .collect(),
                expires: now_secs() + ADDRESS_LIFETIME,
            };
            let key = b64(&pub_bytes(&self.setup.secret.public_key().into()));
            (
                Some(Signed::seal(&*keys.signer, CTX_ADDRESS, &address)?),
                Some(key),
            )
        };
        let command = ClientMessage::Cmd(Command {
            id: Some(id.into()),
            command_id: uuid(),
            sent_at: now_ms(),
            op: CommandOp::NotifySet {
                on: plan.on.clone(),
                address,
                key,
                hubs: plan.hubs.iter().map(|(hub, _)| hub.clone()).collect(),
            },
        });
        serde_json::to_vec(&command).map_err(|_| ProtoError::Malformed("command"))
    }

    /// What a notification says, as the Mac `host` made it for this device: `s`, its session,
    /// and what to show of it. `null` unless a paired Mac made it in its current enrollment.
    /// `reason` is `null` when only the fixed text fits (one this version doesn't know, or too
    /// old), and `quiet` tells of one that the user turned off, which the Mac doesn't know yet.
    pub fn read(&self, host: &PairedHost, device: &Keys, message: &str, now: u64) -> Value {
        let opened = host.verifying_key().and_then(|key| {
            let secret = self.setup.secret.to_bytes();
            let json = open_payload(&id_of(&key), &device.id(), &key, &secret, message).ok()?;
            serde_json::from_slice::<Value>(&json).ok()
        });
        let Some(says) = opened
            .filter(|o| o["enrollment"].as_i64() == host.enrollment && o["enrollment"].is_i64())
        else {
            return Value::Null;
        };
        let t = says["t"].as_u64().unwrap_or(0);
        let known = serde_json::from_value::<Content>(says.clone()).is_ok();
        let known = known && now.saturating_sub(t) < OLDEST;
        let group = if says["reason"] == "done" {
            "done"
        } else {
            "answer"
        };
        let on = chosen(host).iter().any(|g| g == group);
        json!({
            "s": says["s"],
            "event": says["event"],
            "t": t,
            "reason": if known && on { says["reason"].clone() } else { Value::Null },
            "title": says["title"].as_str().filter(|t| !t.is_empty()),
            "group": group,
            "quiet": known && !on,
        })
    }
}

/// A random UUID, for a command's id.
fn uuid() -> String {
    let mut b = random16();
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
    [
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..],
    ]
    .join("-")
}

/// Telling one Mac: one command at a time, so that the last one says what holds.
#[derive(Default)]
pub(crate) struct Telling {
    /// The channel caught up: before that the Mac isn't told.
    pub caught_up: bool,
    /// What it took on this channel.
    told: Option<Plan>,
    /// What it didn't take: the same waits for the next channel.
    refused: Option<Plan>,
    /// On its way, with the command's id.
    now: Option<(String, Plan)>,
    /// It never answered what it was told last: it may have taken it or not.
    unsure: bool,
}

impl Telling {
    /// The id of a command of the core's own, which the app hears nothing of.
    pub fn is_own(id: &str) -> bool {
        id.starts_with("core:")
    }

    /// `plan`, with the id to tell it under, if the Mac doesn't know it.
    pub fn next(&mut self, plan: Option<Plan>) -> Option<(String, Plan)> {
        let plan = plan.filter(|_| self.caught_up && self.now.is_none())?;
        if self.told.as_ref() == Some(&plan) || self.refused.as_ref() == Some(&plan) {
            return None;
        }
        let id = format!("core:{}", b64(&random16()));
        self.now = Some((id.clone(), plan.clone()));
        Some((id, plan))
    }

    /// The answer to the command `id`: what the Mac took.
    pub fn answered(&mut self, id: &str, ok: bool) -> Option<Plan> {
        let (_, plan) = self.now.take_if(|(now, _)| now == id)?;
        self.unsure = !ok;
        (self.told, self.refused) = if ok {
            (Some(plan.clone()), None)
        } else {
            (None, Some(plan.clone()))
        };
        ok.then_some(plan)
    }

    /// The command never went out: the Mac knows what it knew.
    pub fn unsent(&mut self) {
        self.now = None;
    }

    /// The command couldn't be made.
    pub fn failed(&mut self) {
        if let Some((_, plan)) = self.now.take() {
            self.told = None;
            self.refused = Some(plan);
            self.unsure = true;
        }
    }

    /// The transport went, or the channel with it.
    pub fn lost(&mut self) {
        self.unsure |= self.now.is_some();
    }

    /// Another channel: it is told anew.
    pub fn anew(&mut self) {
        *self = Self {
            unsure: self.unsure || self.now.is_some(),
            ..Self::default()
        };
    }

    pub fn unsure(&self) -> bool {
        self.unsure
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use denrei_proto::ids::unb64;
    use denrei_proto::notify::{Reason, open_address, open_token, seal_content};
    use p256::ecdsa::SigningKey;

    use super::*;
    use p256::elliptic_curve::Generate;

    struct World {
        notices: Notices,
        keys: Keys,
        gateway: SecretKey,
        mac: SigningKey,
        hosts: Vec<PairedHost>,
    }

    fn paired(key: &SigningKey, more: Value) -> PairedHost {
        let mut record = json!({
            "id": denrei_proto::ids::encode_id(&id_of(key.verifying_key())),
            "key": b64(&pub_bytes(key.verifying_key())),
            "name": "Desk", "box_key": "box", "enrollment": 5, "notify": true,
        });
        record
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        serde_json::from_value(record).unwrap()
    }

    fn world() -> World {
        let gateway = SecretKey::generate_from_rng(&mut OsRng);
        let mac = SigningKey::generate_from_rng(&mut OsRng);
        World {
            notices: Notices::new(Setup {
                gateway: pub_bytes(&gateway.public_key().into()).to_vec(),
                service: Service::Fcm,
                env: None,
                app: "app.example".into(),
                secret: SecretKey::generate_from_rng(&mut OsRng),
            }),
            keys: Keys {
                signer: Arc::new(SigningKey::generate_from_rng(&mut OsRng)),
                box_secret: SecretKey::generate_from_rng(&mut OsRng),
            },
            hosts: vec![paired(&mac, json!({}))],
            gateway,
            mac,
        }
    }

    impl World {
        fn allow(&self, shows: Option<bool>, token: Option<&str>) {
            *self.notices.allowed.write().unwrap() = Allowed {
                shows,
                token: token.map(Into::into),
            };
        }

        fn plan(&self) -> Option<Plan> {
            self.notices.plan(&self.hosts[0].id, &self.hosts)
        }
    }

    #[test]
    fn a_mac_is_told_what_the_user_wants_once_there_is_where_to_send() {
        let mut w = world();
        assert_eq!(w.plan(), None, "before the app looked");
        w.allow(Some(false), Some("fid"));
        assert_eq!(w.plan(), Some(Plan::off()));
        w.allow(Some(true), None);
        assert_eq!(w.plan(), None, "no token yet");
        w.allow(Some(true), Some("fid"));
        assert_eq!(
            w.plan().unwrap().on,
            ["answer", "done"],
            "all until turned off"
        );
        w.hosts[0].notify_on = Some(vec!["done".into(), "later".into()]);
        assert_eq!(w.plan().unwrap().on, ["done"]);
        w.hosts[0].notify_on = Some(vec![]);
        assert_eq!(w.plan(), Some(Plan::off()));
        w.hosts[0].notify = Some(false);
        assert_eq!(w.plan(), None, "a Mac that takes no address");
    }

    #[test]
    fn the_address_is_for_the_mac_and_only_the_gateway_reads_the_token() {
        let w = world();
        w.allow(Some(true), Some("fid"));
        let plan = w.plan().unwrap();
        let json = w
            .notices
            .command("7", &w.hosts[0].key, &plan, &w.keys)
            .unwrap();
        let ClientMessage::Cmd(command) = serde_json::from_slice(&json).unwrap() else {
            panic!("no command");
        };
        let CommandOp::NotifySet {
            on,
            address,
            key,
            hubs,
        } = command.op
        else {
            panic!("another command");
        };
        assert_eq!((on.len(), hubs.len()), (2, 0));
        assert_eq!(command.command_id.len(), 36);
        let address = open_address(&address.unwrap()).unwrap();
        assert_eq!(
            (address.host.as_str(), address.enrollment),
            (w.hosts[0].key.as_str(), 5)
        );
        assert_eq!((address.service, address.env), (Service::Fcm, None));
        assert_eq!(open_token(&w.gateway.to_bytes(), &address).unwrap(), b"fid");
        assert_eq!(unb64(&key.unwrap()).unwrap().len(), 65);
        let off = w.notices.command("7", "", &Plan::off(), &w.keys).unwrap();
        let off: Value = serde_json::from_slice(&off).unwrap();
        assert_eq!(
            (&off["on"], &off["address"], &off["key"]),
            (&json!([]), &Value::Null, &Value::Null)
        );
    }

    #[test]
    fn a_local_only_mac_gets_the_hubs_that_pass_notifications_on() {
        let mut w = world();
        w.allow(Some(true), Some("fid"));
        let hub = |addr: &str, more: Value| {
            let mut all = json!({"hub": true, "hub_notify": true, "enrollment": 9, "addresses": [addr, "[fe80::1%4]:1"]});
            all.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            paired(&SigningKey::generate_from_rng(&mut OsRng), all)
        };
        w.hosts[0].addresses = vec!["192.168.1.5:1".into()];
        w.hosts.push(hub("192.168.1.6:2", json!({})));
        w.hosts
            .push(hub("192.168.1.7:2", json!({"hub_notify": false})));
        w.hosts.push(hub("192.168.2.6:2", json!({})));
        assert!(w.plan().unwrap().hubs.is_empty(), "it sends its own");
        w.hosts[0].local_only = true;
        let hubs = w.plan().unwrap().hubs;
        assert_eq!(hubs.len(), 1);
        assert_eq!(
            (hubs[0].0.host.as_str(), hubs[0].1),
            (w.hosts[1].key.as_str(), 9)
        );
        assert_eq!(hubs[0].0.addrs, ["192.168.1.6:2"]);
        w.hosts[0].hub_link_off = true;
        assert!(w.plan().unwrap().hubs.is_empty());
    }

    #[test]
    fn what_a_notification_says_is_its_macs_in_the_pairing_held() {
        let mut w = world();
        let seal = |enrollment, reason, t| {
            let content = Content {
                event: "e".into(),
                t,
                enrollment,
                s: "claude:1".into(),
                reason,
                title: Some("Fix".into()),
            };
            let key = pub_bytes(&w.notices.setup.secret.public_key().into());
            let (host, device) = (id_of(w.mac.verifying_key()), w.keys.id());
            seal_content(&host, &device, &w.mac, &key, &content, &mut OsRng).unwrap()
        };
        let done = seal(5, Reason::Done, 1000);
        let (other, old) = (seal(6, Reason::Done, 1000), seal(5, Reason::Approval, 1000));
        let read = |h: &PairedHost, m: &str, now| w.notices.read(h, &w.keys, m, now);
        let said = read(&w.hosts[0], &done, 1010);
        assert_eq!(
            said,
            json!({
                "s": "claude:1", "event": "e", "t": 1000, "reason": "done", "title": "Fix", "group": "done", "quiet": false,
            })
        );
        assert_eq!(read(&w.hosts[0], &other, 1010), Value::Null);
        assert_eq!(read(&w.hosts[0], "AAAA", 1010), Value::Null);
        assert_eq!(
            read(&w.hosts[0], &old, 1000 + OLDEST)["reason"],
            Value::Null
        );
        let stranger = paired(&SigningKey::generate_from_rng(&mut OsRng), json!({}));
        assert_eq!(read(&stranger, &done, 1010), Value::Null);
        w.hosts[0].notify_on = Some(vec!["answer".into()]);
        let off = w.notices.read(&w.hosts[0], &w.keys, &done, 1010);
        assert_eq!(
            (&off["reason"], &off["quiet"]),
            (&Value::Null, &json!(true))
        );
    }

    #[test]
    fn a_mac_is_told_one_thing_at_a_time_and_again_on_each_channel() {
        let on = |token: &str| {
            Some(Plan {
                on: vec!["done".into()],
                token: token.into(),
                ..Plan::off()
            })
        };
        let mut t = Telling::default();
        assert!(t.next(on("a")).is_none(), "not caught up");
        t.caught_up = true;
        assert!(t.next(None).is_none());
        let (id, _) = t.next(on("a")).unwrap();
        assert!(Telling::is_own(&id));
        assert!(t.next(on("b")).is_none(), "one at a time");
        assert_eq!(t.answered("7", true), None);
        assert_eq!(t.answered(&id, true), on("a"));
        assert!(t.next(on("a")).is_none(), "it knows");
        let (id, _) = t.next(on("b")).unwrap();
        // Refused: the same waits for the next channel.
        assert_eq!(t.answered(&id, false), None);
        assert!(t.unsure() && t.next(on("b")).is_none());
        let (id, _) = t.next(on("c")).unwrap();
        assert!(t.answered(&id, true).is_some() && !t.unsure());
        t.anew();
        t.caught_up = true;
        assert!(
            !t.unsure() && t.next(on("c")).is_some(),
            "told on each channel"
        );
        // One that never went is told as the channel goes on.
        t.unsent();
        t.lost();
        assert!(!t.unsure() && t.next(on("c")).is_some());
        // It went, and the answer never came.
        t.lost();
        assert!(t.unsure());
        t.anew();
        t.caught_up = true;
        assert!(t.unsure());
        let (id, _) = t.next(on("c")).unwrap();
        t.answered(&id, true);
        assert!(!t.unsure());
    }
}
