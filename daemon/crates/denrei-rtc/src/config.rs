//! Instance configuration: the STUN servers and the interface settings. The apps' device core
//! takes it as JSON; nothing in it comes from a signaling message.

use serde::Deserialize;

pub const DEFAULT_STUN: &str = "stun:stun.cloudflare.com:3478";
const DEFAULT_STUN_PORT: u16 = 3478;

#[derive(Debug, Clone)]
pub struct Config {
    /// STUN servers as `stun:host[:port]`. Empty leaves only host candidates.
    pub stun: Vec<StunServer>,
    /// Interfaces to use instead of the default selection, by name, in order.
    pub interfaces: Option<Vec<String>>,
    /// Ask the router for a port mapping (PCP, else NAT-PMP) for the IPv4 socket on the
    /// default route, and signal the mapped address (docs/spec/04-transport.md#port-mapping).
    pub port_mapping: bool,
    /// End-to-end tests only: accept, signal and pair candidates of every class, and use
    /// loopback interfaces. Exists only with the `e2e-unsignaled-classes` feature.
    #[cfg(feature = "e2e-unsignaled-classes")]
    pub e2e_allow_unsignaled_classes: bool,
    #[cfg(test)]
    pub(crate) test: TestOptions,
}

/// Settings for tests that no configuration file or message can set.
#[cfg(test)]
#[derive(Debug, Clone, Default)]
pub(crate) struct TestOptions {
    /// Accept, signal and pair candidates of every class, and loopback interfaces.
    pub allow_unsignaled_classes_for_tests: bool,
    /// Override the ICE role the attempt starts with.
    pub ice_controlling: Option<bool>,
    /// Ask this address for a port mapping, for the attempt's first IPv4 socket, instead of
    /// the default gateway for the one on the default route.
    pub port_mapping_gateway: Option<std::net::SocketAddr>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            stun: vec![StunServer::parse(DEFAULT_STUN).expect("valid default")],
            interfaces: None,
            port_mapping: false,
            #[cfg(feature = "e2e-unsignaled-classes")]
            e2e_allow_unsignaled_classes: false,
            #[cfg(test)]
            test: TestOptions::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StunServer {
    pub host: String,
    pub port: u16,
}

impl StunServer {
    pub fn parse(s: &str) -> Option<StunServer> {
        let rest = s.strip_prefix("stun:")?;
        let (host, port) = if let Some(r) = rest.strip_prefix('[') {
            let (h, tail) = r.split_once(']')?;
            let port = match tail {
                "" => DEFAULT_STUN_PORT,
                t => t.strip_prefix(':')?.parse().ok()?,
            };
            (h.to_owned(), port)
        } else {
            match rest.rsplit_once(':') {
                Some((h, p)) if !h.contains(':') => (h.to_owned(), p.parse().ok()?),
                Some(_) => return None,
                None => (rest.to_owned(), DEFAULT_STUN_PORT),
            }
        };
        if host.is_empty() || port == 0 || host.len() > 253 {
            return None;
        }
        Some(StunServer { host, port })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    #[serde(default)]
    stun: Option<Vec<String>>,
    #[serde(default)]
    interfaces: Option<Vec<String>>,
    #[serde(default)]
    port_mapping: bool,
    /// Only with the `e2e-unsignaled-classes` feature; without it the key is unknown, and
    /// refused like any other.
    #[cfg(feature = "e2e-unsignaled-classes")]
    #[serde(default)]
    e2e_allow_unsignaled_classes: bool,
}

impl Config {
    /// Whether candidates of every class are allowed: never, without the
    /// `e2e-unsignaled-classes` feature.
    pub(crate) fn e2e_allows_any_class(&self) -> bool {
        #[cfg(feature = "e2e-unsignaled-classes")]
        return self.e2e_allow_unsignaled_classes;
        #[cfg(not(feature = "e2e-unsignaled-classes"))]
        false
    }

    /// `{"stun": ["stun:host:port", ...], "interfaces": ["en0", ...], "port_mapping": true}`,
    /// each optional (`port_mapping` is off unless set). A build
    /// with the `e2e-unsignaled-classes` feature also takes `"e2e_allow_unsignaled_classes":
    /// true`.
    pub fn from_json(json: &[u8]) -> Result<Config, String> {
        let w: Wire = serde_json::from_slice(json).map_err(|e| e.to_string())?;
        let mut c = Config::default();
        if let Some(list) = w.stun {
            c.stun = list
                .iter()
                .map(|s| StunServer::parse(s).ok_or_else(|| format!("bad STUN server {s:?}")))
                .collect::<Result<_, _>>()?;
        }
        c.interfaces = w.interfaces;
        c.port_mapping = w.port_mapping;
        #[cfg(feature = "e2e-unsignaled-classes")]
        {
            c.e2e_allow_unsignaled_classes = w.e2e_allow_unsignaled_classes;
        }
        Ok(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stun_servers() {
        let p = |s| StunServer::parse(s).map(|x| (x.host, x.port));
        assert_eq!(p("stun:example.com"), Some(("example.com".into(), 3478)));
        assert_eq!(
            p("stun:example.com:19302"),
            Some(("example.com".into(), 19302))
        );
        assert_eq!(p("stun:[2001:db8::1]:5"), Some(("2001:db8::1".into(), 5)));
        assert_eq!(p("stun:[2001:db8::1]"), Some(("2001:db8::1".into(), 3478)));
        assert_eq!(p("stun:2001:db8::1"), None);
        assert_eq!(p("turn:example.com"), None);
        assert_eq!(p("stun:"), None);
        assert_eq!(p("stun:a:0"), None);
    }

    #[test]
    fn json() {
        let c = Config::from_json(br#"{}"#).unwrap();
        assert_eq!(c.stun.len(), 1);
        let c = Config::from_json(br#"{"stun": [], "interfaces": ["en0"]}"#).unwrap();
        assert!(c.stun.is_empty());
        assert_eq!(c.interfaces, Some(vec!["en0".into()]));
        assert!(!c.port_mapping);
        assert!(
            Config::from_json(br#"{"port_mapping": true}"#)
                .unwrap()
                .port_mapping
        );
        assert!(Config::from_json(br#"{"allow_unsignaled_classes_for_tests": true}"#).is_err());
        assert!(Config::from_json(br#"{"stun": ["x"]}"#).is_err());
    }

    #[test]
    fn the_e2e_switch_exists_only_with_its_feature() {
        let on = br#"{"stun": [], "e2e_allow_unsignaled_classes": true}"#;
        #[cfg(not(feature = "e2e-unsignaled-classes"))]
        {
            let Err(e) = Config::from_json(on) else {
                panic!("the key must be unknown without the feature");
            };
            assert!(e.contains("e2e_allow_unsignaled_classes"), "{e}");
        }
        #[cfg(feature = "e2e-unsignaled-classes")]
        {
            assert!(Config::from_json(on).unwrap().e2e_allows_any_class());
            assert!(!Config::from_json(br#"{}"#).unwrap().e2e_allows_any_class());
        }
    }
}
