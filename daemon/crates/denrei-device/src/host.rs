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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairedHost {
    pub id: String,
    /// The Mac's signing key, pinned at pairing.
    pub key: String,
    pub name: String,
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
    pub addrs: Vec<String>,
}

impl PairedHost {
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
        if d.enrollment.is_some() {
            self.enrollment = d.enrollment;
        }
        if let Some(name) = &d.name {
            self.name.clone_from(name);
        }
        self.local_only = d.internet == Some(false);
        self.hub = d.hub == Some(true);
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
        new.hub_link_off = self.hub_link_off;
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
        if !self.local_only || self.hub_link_off {
            return None;
        }
        hosts.iter().find(|h| {
            h.id != self.id && h.hub && !h.local_only && self.forward_through(h).is_some()
        })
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
        }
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
}
