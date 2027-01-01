//! A paired Mac as the device keeps it, and reaching one through a hub
//! (docs/spec/04-transport.md#through-a-hub).

use std::net::{IpAddr, SocketAddr};

use denrei_proto::ids::{b64, id_of, parse_pub, pub_bytes, unb64};
use denrei_proto::local::{day_of, discovery_tag};
use denrei_proto::relay::{Purpose, open_grant};
use denrei_proto::signed::Signed;
use p256::ecdsa::VerifyingKey;
use serde::{Deserialize, Serialize};

use crate::now_secs;

const MAX_ADDRESSES: usize = 8;
/// The most characters of a name the user gives a Mac: as many as of a session's.
const MAX_ALIAS: usize = 64;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairedHost {
    pub id: String,
    /// The Mac's signing key, pinned at pairing.
    pub key: String,
    /// The Mac's own name, as it said it last.
    pub name: String,
    /// What the user calls it on this device, instead of its own name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    pub box_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery_key: Option<String>,
    #[serde(default)]
    pub discovery_epoch: u64,
    /// Where the Mac was last reached on a local network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_address: Option<String>,
    /// The Mac's own addresses, from its latest `welcome`: what links it to a hub.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<Signed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enrollment: Option<i64>,
    #[serde(default)]
    pub local_only: bool,
    #[serde(default)]
    pub hub: bool,
    /// The user turned off reaching this Mac through a hub.
    #[serde(default)]
    pub hub_link_off: bool,
    /// The Mac takes notification addresses, as its last `welcome` said; `None` before one did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<bool>,
    /// The Mac, a hub, passes on the notifications of other Macs.
    #[serde(default)]
    pub hub_notify: bool,
    /// The notifications the user wants of this Mac, by the app's names for them; `None` until
    /// they chose, which the app takes for all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_on: Option<Vec<String>>,
    /// Those the Mac was last told of, in this enrollment: it goes by these until told anew.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notify_told: Vec<String>,
}

/// What a `welcome`, a `host` or a `paired` says of the Mac.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct Details {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub box_key: Option<String>,
    #[serde(default)]
    pub grant: Option<Signed>,
    #[serde(default)]
    pub discovery_key: Option<String>,
    #[serde(default)]
    pub discovery_epoch: Option<u64>,
    #[serde(default)]
    pub enrollment: Option<i64>,
    #[serde(default)]
    pub internet: Option<bool>,
    #[serde(default)]
    pub hub: Option<bool>,
    #[serde(default)]
    pub notify: Option<bool>,
    #[serde(default)]
    pub hub_notify: Option<bool>,
    #[serde(default)]
    pub addrs: Vec<String>,
}

impl PairedHost {
    /// The name the user sees.
    pub fn shown_name(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.name)
    }

    /// Takes the user's name for the Mac; an empty one, or the Mac's own, takes it away. True
    /// if it changed.
    pub(crate) fn rename(&mut self, name: &str) -> bool {
        let name: String = name.trim().chars().take(MAX_ALIAS).collect();
        let name = name.trim_end();
        let alias = (!name.is_empty() && name != self.name).then(|| name.to_owned());
        std::mem::replace(&mut self.alias, alias.clone()) != alias
    }

    /// Whether the record can be used: its id is its key's.
    pub fn is_valid(&self) -> bool {
        self.verifying_key()
            .is_some_and(|k| denrei_proto::ids::encode_id(&id_of(&k)) == self.id)
            && unb64(&self.box_key).is_ok_and(|k| parse_pub(&k).is_ok())
    }

    pub(crate) fn verifying_key(&self) -> Option<VerifyingKey> {
        parse_pub(&unb64(&self.key).ok()?).ok()
    }

    /// The names the Mac may announce itself under now: today's and yesterday's.
    pub(crate) fn tags(&self) -> Vec<String> {
        let Some(key) = self
            .discovery_key
            .as_deref()
            .and_then(|k| unb64(k).ok())
            .and_then(|k| <[u8; 32]>::try_from(k).ok())
        else {
            return Vec::new();
        };
        let day = day_of(now_secs());
        [day, day.saturating_sub(1)]
            .map(|d| discovery_tag(&key, d))
            .into()
    }

    /// Takes a discovery key of a higher epoch than the one held. True if it changed.
    pub(crate) fn learn_discovery(&mut self, d: &Details) -> bool {
        let (Some(key), Some(epoch)) = (&d.discovery_key, d.discovery_epoch) else {
            return false;
        };
        if unb64(key).map_or(0, |k| k.len()) != 32 || epoch <= self.discovery_epoch {
            return false;
        }
        self.discovery_key = Some(key.clone());
        self.discovery_epoch = epoch;
        true
    }

    /// Takes a grant that is the Mac's own for `device`, valid, and lasts longer than the
    /// one held. True if it changed.
    pub(crate) fn learn_grant(&mut self, grant: Option<&Signed>, device: &VerifyingKey) -> bool {
        let Some(new) = grant else { return false };
        let Some(expires) = self.grant_expires(new, device) else {
            return false;
        };
        let held = self
            .grant
            .as_ref()
            .and_then(|g| self.grant_expires(g, device));
        if expires <= now_secs() || held.is_some_and(|h| h >= expires) {
            return false;
        }
        self.grant = Some(new.clone());
        true
    }

    fn grant_expires(&self, grant: &Signed, device: &VerifyingKey) -> Option<u64> {
        let body = open_grant(grant).ok()?;
        (body.purpose == Purpose::Peer
            && body.host == self.key
            && body.sender == b64(&pub_bytes(device)))
        .then_some(body.expires)
    }

    /// The grant, if it can be used now: never while the Mac uses the local network only.
    pub(crate) fn usable_grant(&self, device: &VerifyingKey) -> Option<&Signed> {
        let grant = self.grant.as_ref().filter(|_| !self.local_only)?;
        (self.grant_expires(grant, device)? > now_secs()).then_some(grant)
    }

    /// Takes what a `welcome` says of the Mac. True if something changed.
    pub(crate) fn learn(&mut self, d: &Details, device: &VerifyingKey) -> bool {
        let before = self.clone();
        self.learn_discovery(d);
        self.learn_grant(d.grant.as_ref(), device);
        if d.enrollment.is_some() && d.enrollment != self.enrollment {
            self.enrollment = d.enrollment;
            // The Mac knows nothing of what it was told in another one.
            self.notify_told.clear();
        }
        if let Some(name) = &d.name {
            self.name.clone_from(name);
        }
        self.local_only = d.internet == Some(false);
        self.hub = d.hub == Some(true);
        self.notify = Some(d.notify == Some(true));
        self.hub_notify = d.hub_notify == Some(true);
        self.addresses = d
            .addrs
            .iter()
            .filter(|a| forwardable(a).is_some())
            .take(MAX_ADDRESSES)
            .cloned()
            .collect();
        *self != before
    }

    /// This Mac paired again as `new`: what the stored copy knows stays unless the answer
    /// has something newer.
    pub fn paired_again(&self, mut new: PairedHost) -> PairedHost {
        if self.discovery_key.is_some() && self.discovery_epoch >= new.discovery_epoch {
            new.discovery_key.clone_from(&self.discovery_key);
            new.discovery_epoch = self.discovery_epoch;
        }
        if new.last_address.is_none() {
            new.last_address.clone_from(&self.last_address);
        }
        if new.addresses.is_empty() {
            new.addresses.clone_from(&self.addresses);
        }
        // The user's own choices outlast a new pairing.
        new.alias.clone_from(&self.alias);
        new.hub_link_off = self.hub_link_off;
        new.notify_on.clone_from(&self.notify_on);
        new
    }

    fn known_addresses(&self) -> Vec<&str> {
        if self.addresses.is_empty() {
            self.last_address.as_deref().into_iter().collect()
        } else {
            self.addresses.iter().map(String::as_str).collect()
        }
    }

    /// The hub to reach this Mac through: none unless it is local-only and the link is on.
    /// The first Mac in the list that fits.
    pub fn find_hub<'a>(&self, hosts: &'a [PairedHost]) -> Option<&'a PairedHost> {
        hosts.iter().find(|h| self.goes_through(h))
    }

    /// Whether this Mac, a local-only one, can be reached through `hub`.
    pub(crate) fn goes_through(&self, hub: &PairedHost) -> bool {
        self.local_only
            && !self.hub_link_off
            && hub.id != self.id
            && hub.hub
            && !hub.local_only
            && self.forward_through(hub).is_some()
    }

    /// This Mac's addresses that another one can connect to.
    pub(crate) fn forwardable(&self) -> Vec<String> {
        let known = self.known_addresses().into_iter();
        let good = known.filter_map(forwardable).map(|a| a.to_string());
        good.take(MAX_ADDRESSES).collect()
    }

    /// The address `hub` forwards to for this Mac: the first that shares a prefix with one of
    /// the hub's.
    pub(crate) fn forward_through(&self, hub: &PairedHost) -> Option<String> {
        let theirs: Vec<SocketAddr> = hub
            .known_addresses()
            .into_iter()
            .filter_map(forwardable)
            .collect();
        self.known_addresses()
            .into_iter()
            .filter_map(forwardable)
            .find(|a| theirs.iter().any(|t| same_prefix(a.ip(), t.ip())))
            .map(|a| a.to_string())
    }
}

/// `address` as a plain literal with a port, without a zone; `None` for anything else.
fn forwardable(address: &str) -> Option<SocketAddr> {
    if address.contains('%') {
        return None;
    }
    let a: SocketAddr = address.parse().ok()?;
    (a.port() != 0).then(|| SocketAddr::new(a.ip().to_canonical(), a.port()))
}

fn same_prefix(a: IpAddr, b: IpAddr) -> bool {
    match (a, b) {
        (IpAddr::V4(a), IpAddr::V4(b)) => a.octets()[..3] == b.octets()[..3],
        (IpAddr::V6(a), IpAddr::V6(b)) => a.octets()[..8] == b.octets()[..8],
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(id: &str, addrs: &[&str]) -> PairedHost {
        PairedHost {
            id: id.into(),
            key: String::new(),
            name: id.into(),
            alias: None,
            box_key: String::new(),
            discovery_key: None,
            discovery_epoch: 0,
            last_address: None,
            addresses: addrs.iter().map(|&a| a.to_owned()).collect(),
            grant: None,
            enrollment: None,
            local_only: false,
            hub: false,
            hub_link_off: false,
            notify: None,
            hub_notify: false,
            notify_on: None,
            notify_told: Vec::new(),
        }
    }

    #[test]
    fn the_users_name_for_a_mac_stands_until_it_is_taken_away() {
        let mut mac = host("mac-1", &[]);
        assert!(mac.rename("  Work Mac \n"));
        assert!(!mac.rename("Work Mac"));
        assert_eq!((mac.shown_name(), mac.name.as_str()), ("Work Mac", "mac-1"));
        // Paired again, and named otherwise by its own user.
        let mut mac = mac.paired_again(host("mac-2", &[]));
        assert_eq!((mac.shown_name(), mac.name.as_str()), ("Work Mac", "mac-2"));
        assert!(mac.rename(&"n".repeat(80)));
        assert_eq!(mac.shown_name().chars().count(), MAX_ALIAS);
        assert!(mac.rename(" "));
        assert!(!mac.rename("mac-2"));
        assert_eq!((mac.shown_name(), mac.alias.clone()), ("mac-2", None));
    }

    #[test]
    fn a_local_only_mac_is_reached_through_a_hub_of_its_network() {
        let mut target = host("t", &["[fe80::1%4]:9", "10.0.1.7:5000"]);
        let mut hub = host("h", &["10.0.1.2:4000"]);
        let far = host("f", &["10.0.2.2:4000"]);
        hub.hub = true;
        let all = [far, hub];
        assert_eq!(target.find_hub(&all), None);
        target.local_only = true;
        assert_eq!(target.find_hub(&all).unwrap().id, "h");
        assert_eq!(target.forward_through(&all[1]).unwrap(), "10.0.1.7:5000");
        target.hub_link_off = true;
        assert_eq!(target.find_hub(&all), None);
    }

    #[test]
    fn only_a_later_discovery_key_is_taken() {
        let mut h = host("t", &[]);
        let d = |n: u8, epoch| Details {
            discovery_key: Some(b64(&[n; 32])),
            discovery_epoch: Some(epoch),
            ..Details::default()
        };
        assert!(h.learn_discovery(&d(1, 5)));
        assert!(!h.learn_discovery(&d(2, 5)));
        assert!(!h.learn_discovery(&d(2, 4)));
        assert_eq!(h.discovery_key, Some(b64(&[1; 32])));
        assert!(h.learn_discovery(&d(2, 6)));
        assert_eq!(h.tags().len(), 2);
    }

    #[test]
    fn what_a_mac_was_told_of_notifications_is_its_enrollments() {
        use p256::elliptic_curve::Generate;
        let device = *p256::ecdsa::SigningKey::generate_from_rng(&mut denrei_proto::rng::OsRng)
            .verifying_key();
        let mut h = host("t", &[]);
        h.enrollment = Some(1);
        h.notify_on = Some(vec!["done".into()]);
        h.notify_told = vec!["done".into()];
        let said = |json: &str| serde_json::from_str::<Details>(json).unwrap();
        assert!(h.learn(&said(r#"{"enrollment":1,"notify":true}"#), &device));
        assert_eq!((h.notify, h.hub_notify), (Some(true), false));
        assert_eq!(h.notify_told, ["done"]);
        assert!(!h.learn(&said(r#"{"enrollment":1,"notify":true}"#), &device));
        assert!(h.learn(&said(r#"{"enrollment":2,"hub_notify":true}"#), &device));
        assert_eq!((h.notify, h.hub_notify), (Some(false), true));
        assert!(h.notify_told.is_empty());
        h.notify_told = vec!["done".into()];
        let again = h.paired_again(host("t", &[]));
        assert_eq!(again.notify_on, Some(vec!["done".into()]));
        assert!(again.notify_told.is_empty());
    }

    /// As either app stores it: what is absent reads as its default.
    #[test]
    fn a_record_with_only_what_it_needs() {
        let h: PairedHost =
            serde_json::from_str(r#"{"id":"t","key":"","name":"t","box_key":""}"#).unwrap();
        assert_eq!(h, host("t", &[]));
    }

    #[test]
    fn all_notifications_turned_off_is_not_the_same_as_nothing_chosen() {
        let mut h = host("t", &[]);
        let stored = |h: &PairedHost| {
            let json = serde_json::to_string(h).unwrap();
            serde_json::from_str::<PairedHost>(&json).unwrap().notify_on
        };
        assert_eq!(stored(&h), None);
        h.notify_on = Some(Vec::new());
        assert_eq!(stored(&h), Some(Vec::new()));
    }
}
