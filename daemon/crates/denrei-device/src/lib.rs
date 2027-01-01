//! The device side of denrei: pairing with a Mac, finding it, and keeping the channel to it
//! (docs/spec/04-transport.md, docs/spec/05-protocol.md, docs/spec/06-security.md). The Android
//! app uses it over JNI, and the iPhone's through the C ABI of `denrei-ios`; the app has the
//! sessions, the screens and what is stored.
//!
//! Each paired Mac has a [`link::Link`], one task that owns its channel. The app says which
//! Macs it wants and hands over commands as JSON; the Mac's messages come back as they are,
//! through [`Platform::event`].

mod command;
mod fail;
mod host;
mod internet;
#[cfg(any(target_os = "android", feature = "jni"))]
mod jni;
mod link;
mod notify;
mod pair;
mod paths;
mod pipe;
mod relay;
mod session;
mod start;
mod unpair;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use denrei_proto::AppInfo;
use denrei_proto::ids::{Id, Signer, id_of};
use denrei_proto::rng::OsRng;
use p256::SecretKey;
use rand_core::Rng;
use serde_json::json;
use tokio::sync::{mpsc, watch};

pub use fail::Fail;
pub use host::PairedHost;
pub use internet::Progress;
pub use notify::Setup as NotifySetup;
pub use pair::{PairName, check_link};
pub use paths::Service;
pub use pipe::Path;
pub use relay::{HttpAnswer, check_gateway};
pub use start::Sign;

/// What the device needs of the app around it. Called from the core's threads.
pub trait Platform: Send + Sync + 'static {
    /// `POST`s JSON over HTTPS, within 20 s, without following redirects. Blocks.
    fn post(&self, url: &str, body: &[u8]) -> Result<HttpAnswer, String>;
    /// Stores a Mac whose details changed. False if it couldn't be. The device waits for it with
    /// its Macs locked: it must not call the device.
    fn store(&self, host: &PairedHost) -> bool;
    /// Something happened: `kind`, about the Mac `host`, as JSON. In order for one Mac. `link`
    /// is the number of the connection's link that says it, 0 for what none says: one no higher
    /// than [`Device::last_link`] was when the Mac was added is about an earlier pairing with it.
    fn event(&self, link: u64, host: &str, kind: &str, json: &str);
    fn log(&self, line: &str);
}

/// The device's keys. The signing key may live in the platform's key store.
#[derive(Clone)]
pub struct Keys {
    pub signer: Arc<dyn Signer>,
    /// Opens what a Mac seals to this device.
    pub box_secret: SecretKey,
}

impl Keys {
    pub(crate) fn id(&self) -> Id {
        id_of(&self.signer.public())
    }
}

/// How the device runs.
pub struct Setup {
    pub app: AppInfo,
    /// The gateway's URL; without one there is no internet path.
    pub gateway: Option<String>,
    pub rtc: denrei_rtc::Config,
    /// Without it the core tells the Macs nothing of notifications.
    pub notify: Option<NotifySetup>,
}

/// The network as the platform last described it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Network {
    /// No Mac can be on it: every interface is cellular.
    pub no_local: bool,
}

pub(crate) struct Core {
    pub keys: Keys,
    pub app: AppInfo,
    pub platform: Arc<dyn Platform>,
    pub internet: Option<internet::Internet>,
    pub services: watch::Sender<Arc<paths::Around>>,
    pub network: RwLock<Network>,
    /// The paired Macs, in the app's order.
    pub hosts: RwLock<Vec<PairedHost>>,
    pub notices: Option<notify::Notices>,
    /// The Macs, or what they are to be told of notifications, may have changed.
    pub changed: watch::Sender<()>,
}

impl Core {
    pub fn host(&self, id: &str) -> Option<PairedHost> {
        let hosts = self.hosts.read().unwrap();
        hosts.iter().find(|h| h.id == id).cloned()
    }

    /// Changes a Mac's details and stores them; undone when they can't be stored. Whether
    /// they stand.
    pub fn update(&self, id: &str, change: impl FnOnce(&mut PairedHost) -> bool) -> bool {
        let mut hosts = self.hosts.write().unwrap();
        let Some(h) = hosts.iter_mut().find(|h| h.id == id) else {
            return true;
        };
        let before = h.clone();
        if !change(h) {
            return true;
        }
        let stored = self.platform.store(h);
        if stored {
            self.changed.send_replace(());
        } else {
            *h = before;
        }
        stored
    }

    pub fn log(&self, line: impl AsRef<str>) {
        self.platform.log(line.as_ref());
    }
}

/// The device: its Macs and the connections to them.
pub struct Device {
    core: Arc<Core>,
    /// There until the device goes.
    rt: Option<tokio::runtime::Runtime>,
    links: Mutex<HashMap<String, mpsc::UnboundedSender<link::Cmd>>>,
    /// How many links there have been: the number of the latest.
    numbered: AtomicU64,
    pairing: Mutex<(u64, Option<pair::Handle>)>,
    tickets: pair::Tickets,
    unpairing: unpair::Unpairing,
}

impl Device {
    pub fn new(
        setup: Setup,
        keys: Keys,
        platform: Arc<dyn Platform>,
        hosts: Vec<PairedHost>,
    ) -> std::io::Result<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("denrei")
            .enable_all()
            .build()?;
        let internet = setup
            .gateway
            .as_deref()
            .and_then(check_gateway)
            .map(|base| {
                let relay = relay::Relay {
                    base,
                    platform: platform.clone(),
                };
                internet::Internet::new(relay, setup.rtc)
            });
        let core = Arc::new(Core {
            keys,
            app: setup.app,
            platform,
            internet,
            services: watch::channel(Arc::default()).0,
            network: RwLock::default(),
            hosts: RwLock::new(hosts.into_iter().filter(PairedHost::is_valid).collect()),
            notices: setup.notify.map(notify::Notices::new),
            changed: watch::channel(()).0,
        });
        Ok(Self {
            unpairing: unpair::Unpairing::new(core.clone()),
            core,
            rt: Some(rt),
            links: Mutex::default(),
            numbered: AtomicU64::new(0),
            pairing: Mutex::default(),
            tickets: pair::Tickets::default(),
        })
    }

    fn rt(&self) -> &tokio::runtime::Runtime {
        self.rt.as_ref().expect("until dropped")
    }

    fn cmd(&self, host: &str, cmd: link::Cmd) -> bool {
        let mut links = self.links.lock().unwrap();
        if self.core.host(host).is_none() {
            return false;
        }
        let tx = links.entry(host.to_owned()).or_insert_with(|| {
            let (tx, rx) = mpsc::unbounded_channel();
            let number = self.numbered.fetch_add(1, Ordering::Relaxed) + 1;
            self.rt()
                .spawn(link::Link::new(self.core.clone(), number, host.to_owned(), rx).run());
            tx
        });
        tx.send(cmd).is_ok()
    }

    /// The number of the latest link, of any Mac.
    pub fn last_link(&self) -> u64 {
        self.numbered.load(Ordering::Relaxed)
    }

    /// Connects to the Mac, and again after each failure, until [`Self::disconnect`].
    pub fn connect(&self, host: &str) {
        self.cmd(host, link::Cmd::Want);
    }

    /// Lets the connection go. `keep`: the channel stays, to be resumed by the next
    /// [`Self::connect`].
    pub fn disconnect(&self, host: &str, keep: bool) {
        if self.links.lock().unwrap().contains_key(host) {
            self.cmd(host, link::Cmd::Unwant { keep });
        }
    }

    /// Sends an application message (JSON) on the Mac's channel. An event `sent` or
    /// `not_sent` with `id` tells whether it went.
    pub fn send(&self, host: &str, id: String, json: Vec<u8>) {
        let not_sent = json!({"id": id, "error": Fail::NotConnected}).to_string();
        if !self.cmd(host, link::Cmd::Send { id, json }) {
            self.core.platform.event(0, host, "not_sent", &not_sent);
        }
    }

    /// Takes back a message that waits for room on the channel: `not_sent` says so, unless it
    /// went before.
    pub fn cancel(&self, host: &str, id: String) {
        self.cmd(host, link::Cmd::Cancel { id });
    }

    /// The network changed. `interfaces`: the names in use, the first one first, when they are
    /// not what they were; `no_local`: all of them are cellular. Connections under way start
    /// over with new interfaces, unless `moved` says that those were there before the
    /// connections were.
    pub fn network(&self, interfaces: Option<Vec<String>>, no_local: bool, moved: Option<bool>) {
        self.core.network.write().unwrap().no_local = no_local;
        let changed = moved.unwrap_or(interfaces.is_some());
        if let (Some(names), Some(i)) = (interfaces, &self.core.internet) {
            i.set_interfaces(names);
        }
        for tx in self.links.lock().unwrap().values() {
            let _ = tx.send(link::Cmd::Network { changed });
        }
        self.unpairing.poke();
    }

    /// The `_denrei._tcp` services seen on the network now. `denied`: the platform gives the
    /// app no access to the local network, or not yet, as while it asks the user.
    pub fn services(&self, services: Vec<Service>, denied: bool) {
        let around = Arc::new(paths::Around {
            services,
            denied,
            old: false,
        });
        self.core.services.send_if_modified(|now| {
            let new = *now != around;
            *now = around;
            new
        });
    }

    /// The app stopped looking around: what it saw may not be there any more by the time it
    /// looks again, which may be on another network.
    pub fn services_stopped(&self) {
        self.core.services.send_if_modified(|now| {
            let new = !now.old && !now.services.is_empty();
            if new {
                Arc::make_mut(now).old = true;
            }
            new
        });
    }

    pub fn hosts(&self) -> Vec<PairedHost> {
        self.core.hosts.read().unwrap().clone()
    }

    /// Adds a Mac just paired, or replaces the one it was paired again as, and stores it: the
    /// connection made under the earlier pairing ends. `None` if it couldn't be stored.
    pub fn add(&self, host: PairedHost) -> Option<PairedHost> {
        let mut links = self.links.lock().unwrap();
        let mut hosts = self.core.hosts.write().unwrap();
        let at = hosts.iter().position(|h| h.id == host.id);
        let host = match at {
            Some(i) => hosts[i].paired_again(host),
            None => host,
        };
        if !self.core.platform.store(&host) {
            return None;
        }
        // Forgotten before, it is this device's again: nothing to tell it any more.
        self.unpairing.stop(&host.id);
        // What that link still hears is about the earlier pairing, not this one.
        links.remove(&host.id);
        match at {
            Some(i) => hosts[i] = host.clone(),
            None => hosts.push(host.clone()),
        }
        self.core.changed.send_replace(());
        Some(host)
    }

    /// What the user calls a Mac on this device; an empty name brings its own back. False if it
    /// can't be stored.
    pub fn rename(&self, host: &str, name: &str) -> bool {
        self.core.update(host, |h| h.rename(name))
    }

    /// Reaching a local-only Mac through a hub, on or off. False if it can't be stored.
    pub fn set_hub_link(&self, host: &str, on: bool) -> bool {
        self.core
            .update(host, |h| std::mem::replace(&mut h.hub_link_off, !on) == on)
    }

    /// Keeps which notifications the user wants of a Mac (`on`), or which ones it took that
    /// they are (`told`). False if it can't be stored.
    pub fn set_notify(
        &self,
        host: &str,
        on: Option<Vec<String>>,
        told: Option<Vec<String>>,
    ) -> bool {
        self.core.update(host, |h| {
            let before = (h.notify_on.clone(), h.notify_told.clone());
            if on.is_some() {
                h.notify_on = on;
            }
            if let Some(told) = told {
                h.notify_told = told;
            }
            before != (h.notify_on.clone(), h.notify_told.clone())
        })
    }

    /// What the system lets the app do: show notifications (`None`: not known yet), and the push
    /// token. The Macs that are connected are told what changes for them, the others as they
    /// connect. An event `notify` says for a Mac whether it is `unsure` what it took.
    pub fn notifies(&self, shows: Option<bool>, token: Option<String>) {
        if let Some(notices) = &self.core.notices {
            *notices.allowed.write().unwrap() = notify::Allowed { shows, token };
            self.core.changed.send_replace(());
        }
    }

    /// The hubs that pass on the notifications of the Mac `host`.
    pub fn notify_hubs(&self, host: &str) -> Vec<String> {
        let hosts = self.core.hosts.read().unwrap();
        let hubs = hosts
            .iter()
            .find(|h| h.id == host)
            .map(|h| notify::hubs(h, &hosts));
        hubs.into_iter().flatten().map(|h| h.id.clone()).collect()
    }

    /// What a notification says ([`notify::Notices::read`]); `null` for one that doesn't open.
    pub fn read_notification(&self, host: &str, message: &str) -> serde_json::Value {
        let (Some(notices), Some(host)) = (&self.core.notices, self.core.host(host)) else {
            return serde_json::Value::Null;
        };
        notices.read(&host, &self.core.keys, message, now_secs())
    }

    /// Takes the Mac off the list; the app has stored the list without it. With `tell`, the
    /// Mac is told (docs/spec/06-security.md#unpairing): on the channel if one is up, and
    /// otherwise as [`Self::unpair`] does. An event `untold` says when it needn't be any more.
    pub fn remove(&self, host: &str, tell: bool) {
        let record = {
            let mut hosts = self.core.hosts.write().unwrap();
            let Some(i) = hosts.iter().position(|h| h.id == host) else {
                return;
            };
            let gone = hosts.remove(i);
            self.core.changed.send_replace(());
            gone
        };
        let link = self.links.lock().unwrap().remove(host);
        if tell {
            let _in = self.rt().enter();
            self.unpairing.tell(record, link);
        } else if let Some(tx) = link {
            let _ = tx.send(link::Cmd::Unwant { keep: false });
        }
    }

    /// Goes on telling a Mac forgotten earlier.
    pub fn unpair(&self, host: PairedHost) {
        let _in = self.rt().enter();
        self.unpairing.tell(host, None);
    }

    /// Stops telling it.
    pub fn stop_unpairing(&self, host: &str) {
        self.unpairing.stop(host);
    }

    /// Whether the app is in the foreground: only then are forgotten Macs told.
    pub fn foreground(&self, on: bool) {
        self.unpairing.foreground(on);
    }

    /// Pairs with the Mac of `link`, in place of any pairing under way. Events with no host,
    /// with the number returned as `pairing`: `pair.progress`, `pair.words`, then `pair.done`
    /// or `pair.failed`, or `pair.given_up` for one given up here; both failures say whether the
    /// link is `spent`. A Mac that had paired as it was given up is told that it is unpaired, and is
    /// the last one's `host`, for the app to keep until that is `untold`.
    pub fn pair(&self, link: &str, name: PairName) -> u64 {
        let mut current = self.pairing.lock().unwrap();
        current.0 += 1;
        let id = current.0;
        let before = current.1.take();
        let _in = self.rt().enter();
        let pairing = pair::Pairing {
            id,
            core: self.core.clone(),
            tickets: self.tickets.clone(),
            unpairing: self.unpairing.clone(),
            name,
        };
        current.1 = Some(pairing.start(link.to_owned(), before));
        id
    }

    /// The user's answer to the words of `pairing`: they match, or not. Also gives it up at any
    /// point. An answer to an earlier pairing says nothing about the one under way.
    pub fn answer_pairing(&self, pairing: u64, matches: bool) {
        let current = self.pairing.lock().unwrap();
        if let (id, Some(p)) = &*current
            && *id == pairing
        {
            p.answer(matches);
        }
    }

    /// Waits for the tasks to end: for tests.
    pub fn shutdown(mut self) {
        if let Some(rt) = self.rt.take() {
            rt.shutdown_timeout(Duration::from_secs(2));
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // Waits for nothing: a request may still take its time.
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}

pub(crate) fn random16() -> [u8; 16] {
    let mut a = [0u8; 16];
    OsRng.fill_bytes(&mut a);
    a
}

fn since_epoch() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

pub(crate) fn now_secs() -> u64 {
    since_epoch().as_secs()
}

pub(crate) fn now_ms() -> i64 {
    i64::try_from(since_epoch().as_millis()).unwrap_or(i64::MAX)
}
