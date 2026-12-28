//! Telling a Mac this device has forgotten that it unpaired itself
//! (docs/spec/06-security.md#unpairing): on the channel if one is up, and otherwise through the
//! relay and on the local network, until the Mac acknowledges it. Only while the app is in the
//! foreground. The app keeps the record, and ends one that is too old.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use denrei_proto::ids::{b64, unb64};
use serde_json::json;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::AbortHandle;
use tokio::time::{sleep, sleep_until, timeout};

use crate::host::PairedHost;
use crate::link::{Cmd, Told, UNPAIR_WAIT, tell};
use crate::relay::{RelayError, To};
use crate::{Core, now_secs, paths, random16, relay};

const RELAY_FIRST: Duration = Duration::from_secs(60);
const RELAY_MAX: Duration = Duration::from_secs(6 * 3600);
const LOCAL_FIRST: Duration = Duration::from_secs(30);
const LOCAL_MAX: Duration = Duration::from_secs(600);
/// How long the message may take to arrive.
const EXPIRES: u64 = 480;

#[derive(Clone)]
pub(crate) struct Unpairing(Arc<Inner>);

struct Inner {
    core: Arc<Core>,
    foreground: watch::Sender<bool>,
    network: watch::Sender<u64>,
    running: Mutex<HashMap<String, AbortHandle>>,
}

impl Unpairing {
    pub fn new(core: Arc<Core>) -> Self {
        Self(Arc::new(Inner {
            core,
            foreground: watch::channel(false).0,
            network: watch::channel(0).0,
            running: Mutex::default(),
        }))
    }

    pub fn foreground(&self, on: bool) {
        self.0.foreground.send_replace(on);
    }

    /// The network changed: worth another try.
    pub fn poke(&self) {
        self.0.network.send_modify(|n| *n += 1);
    }

    pub fn stop(&self, host: &str) {
        if let Some(t) = self.0.running.lock().unwrap().remove(host) {
            t.abort();
        }
    }

    /// Tells `host`, on `link`'s channel first. In place of what was telling it before.
    pub fn tell(&self, host: PairedHost, link: Option<mpsc::UnboundedSender<Cmd>>) {
        let id = host.id.clone();
        let inner = self.0.clone();
        let mut running = self.0.running.lock().unwrap();
        let task = tokio::spawn(async move {
            let (id, enrollment) = (host.id.clone(), host.enrollment);
            let how = inner.until_told(host, link).await;
            inner
                .core
                .log(format!("unpairing {}: {how}", &id[..6.min(id.len())]));
            let v = json!({"how": how, "enrollment": enrollment});
            inner.core.platform.event(0, &id, "untold", &v.to_string());
        });
        if let Some(before) = running.insert(id, task.abort_handle()) {
            before.abort();
        }
    }
}

impl Inner {
    async fn until_told(
        &self,
        host: PairedHost,
        link: Option<mpsc::UnboundedSender<Cmd>>,
    ) -> &'static str {
        let Some(enrollment) = host.enrollment else {
            return "unreachable";
        };
        if let Some(link) = link {
            let (done, told) = oneshot::channel();
            let _ = link.send(Cmd::Unpair { enrollment, done });
            // `link` is held until then: dropping it ends the connection.
            if let Ok(Ok(true)) = timeout(UNPAIR_WAIT, told).await {
                return "told";
            }
        }
        tokio::select! {
            how = self.by_relay(&host) => how,
            how = self.on_local(&host) => how,
            () = self.out_of_reach(&host) => "unreachable",
        }
    }

    async fn in_foreground(&self) {
        let _ = self.foreground.subscribe().wait_for(|on| *on).await;
    }

    /// Until nothing finds the Mac: no grant that can be used, and nothing to look for.
    async fn out_of_reach(&self, host: &PairedHost) {
        let device = self.core.keys.signer.public();
        while !host.tags().is_empty()
            || host.last_address.is_some()
            || self.core.internet.is_some() && host.usable_grant(&device).is_some()
        {
            sleep(LOCAL_MAX).await;
        }
    }

    async fn by_relay(&self, host: &PairedHost) -> &'static str {
        let mut wait = RELAY_FIRST;
        loop {
            self.in_foreground().await;
            let Some(internet) = &self.core.internet else {
                return std::future::pending().await;
            };
            if let Some(until) = host.verifying_key().and_then(|k| internet.quiet_until(&k)) {
                sleep_until(until).await;
                continue;
            }
            if let Some(how) = self.once_by_relay(host, internet).await {
                return how;
            }
            sleep(wait).await;
            wait = (wait * 2).min(RELAY_MAX);
        }
    }

    async fn once_by_relay(
        &self,
        host: &PairedHost,
        internet: &crate::internet::Internet,
    ) -> Option<&'static str> {
        let keys = &self.core.keys;
        let grant = host.usable_grant(&keys.signer.public())?;
        let (key, enrollment) = (host.verifying_key()?, host.enrollment?);
        let box_key = unb64(&host.box_key).ok()?;
        let to = To {
            key: &key,
            box_key: &box_key,
        };
        let message = json!({
            "t": "unpaired", "id": b64(&random16()), "expires": now_secs() + EXPIRES,
            "enrollment": enrollment,
        });
        let sealed = relay::seal(&to, keys, &message).ok()??;
        let reply = match internet.relay.send(sealed, grant, &*keys.signer).await {
            Ok(r) => r?,
            Err(RelayError::Limited(after)) => {
                internet.pause(&key, after);
                return None;
            }
            Err(_) => return None,
        };
        let v = relay::open(&key, keys, &reply)?;
        if v["enrollment"].as_i64() != Some(enrollment) {
            return None;
        }
        match v["t"].as_str()? {
            "unpaired.ack" => Some("told"),
            "unpaired" => Some("gone"),
            _ => None,
        }
    }

    async fn on_local(&self, host: &PairedHost) -> &'static str {
        let mut wait = LOCAL_FIRST;
        let mut services = self.core.services.subscribe();
        let mut network = self.network.subscribe();
        let mut foreground = self.foreground.subscribe();
        loop {
            self.in_foreground().await;
            network.mark_unchanged();
            foreground.mark_unchanged();
            match tell(&self.core, host).await {
                Ok(Told::Acknowledged) => return "told",
                Ok(Told::Gone) => return "gone",
                Err(_) => {}
            }
            let tags = host.tags();
            tokio::select! {
                () = paths::appears(&mut services, &tags, wait) => {}
                _ = network.changed() => {}
                _ = foreground.changed() => {}
            }
            wait = (wait * 2).min(LOCAL_MAX);
        }
    }
}
