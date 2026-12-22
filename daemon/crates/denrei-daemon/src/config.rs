//! `config.toml` (docs/spec/08-setup-and-operations.md#configuration). Every item has a default,
//! so a missing file is valid.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, bail};
use serde::Deserialize;

const MAX_WAIT: Duration = Duration::from_secs(7 * 24 * 3600);

/// The file written on first start: every item, commented out at its default.
pub const DEFAULT_FILE: &str = r##"# denrei configuration (docs/spec/08-setup-and-operations.md#configuration).
# Every item has a default, shown here; remove the leading "# " of a line to change it.

# [transport]
# local = true                    # the local path (Bonjour and TCP)
# internet = true                 # false: local network only; no internet path, STUN, port mapping or relay
# listen_port = 0                 # 0: a port the system chooses
# stun = ["stun:stun.cloudflare.com:3478"]   # an empty list turns STUN lookups off; host candidates and any router mapping remain
# port_mapping = true             # ask the router for a port mapping (PCP or NAT-PMP)
# hub = false                     # a hub: relay this Mac's devices to other Macs on its network (denrei for Mac sets it from its menu)

# [relay]
# gateway = "https://..."         # the Mac app passes its own; set here, it takes precedence (https, or http to localhost)

# [attach]
# approval_wait = "7d"            # PC-started turns: how long devices can answer an approval (max 7d)
# return_on_input = true          # PC-started turns: input at the Mac hands an approval to the PC
# stop_wait = "7d"                # how long Stop waits for a device instruction; also the approval wait in device-started turns (max 7d)
# off_session_close_after = "7d"
# closed_session_retention = "7d"
# allow_unsafe_modes = false

# [limits]
# queue_limit = 5
# stale_threshold = "10m"
# max_launched = 5               # 1 to 50

# [launch]
# claude = "/path/to/claude"    # the agent commands launches run; by default the first found in
# codex = "/path/to/codex"      # ~/.local/bin, /opt/homebrew/bin, /usr/local/bin, then PATH
# dev_local_clients = false     # development only: lets local clients (not paired devices) launch
# release_after = "10m"         # Claude Code: how long a device session's process may sit idle before denrei lets it go (5s to 7d)
# claude_models = [{ id = "claude-opus-5-5", name = "Opus 5.5" }]   # Claude Code's models in the
#                               # app's picker, in place of the ones Claude Code lists

# [events]
# retain_per_session = 5000
# retain_days = 30

# [redact]
# extra_patterns = []

# [log]
# level = "info"
"##;

#[derive(Debug, Clone)]
pub struct Config {
    pub transport: Transport,
    pub approval_wait: Duration,
    pub stop_wait: Duration,
    pub off_session_close_after: Duration,
    pub closed_session_retention: Duration,
    pub allow_unsafe_modes: bool,
    /// In turns started at the PC, input at the Mac hands an open approval to the agent's
    /// own prompt (`attach.return_on_input`).
    pub return_on_input: bool,
    pub queue_limit: usize,
    pub stale_threshold: Duration,
    /// Launches that may count at once (`maxLaunched`).
    pub max_launched: usize,
    /// `[launch]`: the agent commands launches run, when set.
    pub claude_bin: Option<std::path::PathBuf>,
    pub codex_bin: Option<std::path::PathBuf>,
    /// Development: local clients (not paired devices) may use launch commands.
    pub dev_local_clients: bool,
    /// `[launch] release_after`: how long the process of a Claude Code session launched from
    /// a device may be idle before the daemon lets it go (the next instruction starts it
    /// again).
    pub release_after: Duration,
    /// `[launch] claude_models`: Claude Code's models offered to devices, when
    /// `claude_models_set`; else denrei's own list, which stands in for Claude Code's
    /// catalog when that can't be read.
    pub claude_models: Vec<denrei_proto::AgentModel>,
    /// The config names Claude Code's models.
    pub claude_models_set: bool,
    pub retain_per_session: i64,
    pub redact_extra_patterns: Vec<String>,
    pub host_name: String,
    pub relay: Relay,
}

/// `[relay]`.
#[derive(Debug, Clone, Default)]
pub struct Relay {
    /// The gateway the relay connection goes to: from the config (for self-built apps), or
    /// else the one the Mac app gives. None: devices reach the Mac on the local network only.
    pub gateway: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            transport: Transport::default(),
            approval_wait: MAX_WAIT,
            stop_wait: MAX_WAIT,
            off_session_close_after: MAX_WAIT,
            closed_session_retention: MAX_WAIT,
            allow_unsafe_modes: false,
            return_on_input: true,
            queue_limit: 5,
            stale_threshold: Duration::from_secs(10 * 60),
            max_launched: 5,
            claude_bin: None,
            codex_bin: None,
            dev_local_clients: false,
            release_after: Duration::from_secs(10 * 60),
            claude_models: crate::launch::models::claude_builtin(),
            claude_models_set: false,
            retain_per_session: 5000,
            redact_extra_patterns: Vec::new(),
            host_name: default_host_name(),
            relay: Relay::default(),
        }
    }
}

/// `[transport]`: which paths run and how.
#[derive(Debug, Clone)]
pub struct Transport {
    pub local: bool,
    /// False: local network only. The daemon then never reaches the internet: no internet
    /// path (no STUN lookups, no port mapping) and no relay connection, and devices are told
    /// not to try it.
    pub internet: bool,
    pub listen_port: u16,
    /// The internet path's STUN servers (`stun:host[:port]`); empty turns STUN lookups off
    /// (host candidates and any router mapping remain).
    pub stun: Vec<String>,
    /// The internet path asks the router for a port mapping (PCP, else NAT-PMP).
    pub port_mapping: bool,
    /// The Mac is a hub: it relays channels to other Macs on its network for its own paired
    /// devices (docs/spec/04-transport.md#through-a-hub). Only with the internet path.
    pub hub: bool,
    /// End-to-end tests only: the internet path may use loopback and private candidates.
    #[cfg(feature = "e2e-unsignaled-classes")]
    pub e2e_allow_unsignaled_classes: bool,
}

impl Transport {
    /// The configuration of the internet path's `denrei-rtc` instance.
    pub fn rtc_config(&self) -> denrei_rtc::Config {
        denrei_rtc::Config {
            stun: self
                .stun
                .iter()
                .filter_map(|s| denrei_rtc::StunServer::parse(s))
                .collect(),
            port_mapping: self.port_mapping,
            // The end-to-end switch: both sides on this machine's loopback interface.
            interfaces: self
                .allows_any_class()
                .then(|| vec!["lo0".to_owned(), "lo".to_owned()]),
            #[cfg(feature = "e2e-unsignaled-classes")]
            e2e_allow_unsignaled_classes: self.e2e_allow_unsignaled_classes,
        }
    }

    /// Whether the Mac relays for others: a hub, with the internet path.
    pub fn relays_for_others(&self) -> bool {
        self.hub && self.internet
    }

    /// Whether candidates of every class may be used: only with the end-to-end switch,
    /// which only an `e2e-unsignaled-classes` build has.
    pub fn allows_any_class(&self) -> bool {
        #[cfg(feature = "e2e-unsignaled-classes")]
        return self.e2e_allow_unsignaled_classes;
        #[cfg(not(feature = "e2e-unsignaled-classes"))]
        false
    }
}

impl Default for Transport {
    fn default() -> Self {
        Self {
            local: true,
            internet: true,
            listen_port: 0,
            stun: vec![denrei_rtc::DEFAULT_STUN.to_owned()],
            port_mapping: true,
            hub: false,
            #[cfg(feature = "e2e-unsignaled-classes")]
            e2e_allow_unsignaled_classes: false,
        }
    }
}

fn default_host_name() -> String {
    // An absolute path: the daemon may inherit a PATH that searches project directories.
    std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOST").ok())
        .unwrap_or_else(|| "mac".to_owned())
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    #[serde(default)]
    transport: RawTransport,
    #[serde(default)]
    attach: RawAttach,
    #[serde(default)]
    limits: RawLimits,
    #[serde(default)]
    events: RawEvents,
    #[serde(default)]
    redact: RawRedact,
    #[serde(default)]
    host: RawHost,
    #[serde(default)]
    relay: RawRelay,
    #[serde(default)]
    push: RawPush,
    #[serde(default)]
    launch: RawLaunch,
    #[serde(default)]
    log: toml::Table,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLaunch {
    claude: Option<String>,
    codex: Option<String>,
    dev_local_clients: Option<bool>,
    release_after: Option<String>,
    claude_models: Option<Vec<RawModel>>,
}

/// An entry of `[launch] claude_models`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawModel {
    id: String,
    name: String,
}

/// `[launch] claude_models`, checked: each id a model name denrei takes, once; each name
/// shown as it is written; at most `models::MAX_MODELS`.
fn claude_models(raw: Vec<RawModel>) -> anyhow::Result<Vec<denrei_proto::AgentModel>> {
    use crate::launch::models;
    if raw.len() > models::MAX_MODELS {
        bail!(
            "launch.claude_models: at most {} models",
            models::MAX_MODELS
        );
    }
    let mut out: Vec<denrei_proto::AgentModel> = Vec::new();
    for m in raw {
        if !crate::launch::settings::valid_model(&m.id) {
            bail!(
                "launch.claude_models: an id is 1 to 64 letters, digits and .-_:[], not starting with -"
            );
        }
        if out.iter().any(|o| o.model == m.id) {
            bail!("launch.claude_models: each id once");
        }
        let name = models::shown_name(&m.name);
        if name.is_empty() || name != m.name {
            bail!(
                "launch.claude_models: a name is 1 to {} characters, without control characters or spaces around it",
                models::MAX_NAME
            );
        }
        out.push(models::claude_model(&m.id, &name));
    }
    Ok(out)
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTransport {
    local: Option<bool>,
    internet: Option<bool>,
    listen_port: Option<u16>,
    stun: Option<Vec<String>>,
    port_mapping: Option<bool>,
    hub: Option<bool>,
    /// Only a build with the `e2e-unsignaled-classes` feature knows it; others refuse it as
    /// an unknown key.
    #[cfg(feature = "e2e-unsignaled-classes")]
    e2e_allow_unsignaled_classes: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAttach {
    approval_wait: Option<String>,
    stop_wait: Option<String>,
    off_session_close_after: Option<String>,
    closed_session_retention: Option<String>,
    allow_unsafe_modes: Option<bool>,
    return_on_input: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLimits {
    queue_limit: Option<usize>,
    stale_threshold: Option<String>,
    max_launched: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEvents {
    retain_per_session: Option<i64>,
    retain_days: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRedact {
    #[serde(default)]
    extra_patterns: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRelay {
    gateway: Option<String>,
}

/// `[push]`, another name of `[relay]` that configuration files may hold: its `gateway` is
/// the relay's, and the rest is unused.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPush {
    gateway: Option<String>,
    #[allow(dead_code)]
    alerts_per_hour: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHost {
    name: Option<String>,
}

fn duration(
    field: &str,
    value: Option<String>,
    default: Duration,
    min: Duration,
    max: Duration,
) -> anyhow::Result<Duration> {
    let Some(raw) = value else { return Ok(default) };
    let d = humantime::parse_duration(&raw)
        .with_context(|| format!("{field}: not a duration: {raw:?}"))?;
    if d < min || d > max {
        bail!(
            "{field}: must be between {} and {}",
            humantime::format_duration(min),
            humantime::format_duration(max)
        );
    }
    Ok(d)
}

/// The error is one line, like every fatal error: the Mac app shows the last line the daemon
/// printed. regex's own text has several, the last being the reason; the others repeat the
/// pattern.
fn check_patterns(patterns: &[String]) -> anyhow::Result<()> {
    for (i, p) in patterns.iter().enumerate() {
        if let Err(e) = regex::Regex::new(p) {
            let text = e.to_string();
            let last = text.lines().last().unwrap_or_default().trim();
            let why = last.strip_prefix("error: ").unwrap_or(last);
            bail!(
                "redact.extra_patterns: entry {} is not a valid regular expression: {why}",
                i + 1
            );
        }
    }
    Ok(())
}

impl Config {
    /// Only the extra masking patterns, validated. Cheap and runs nothing, for the hook client.
    pub fn load_redact_patterns(path: &Path) -> anyhow::Result<Vec<String>> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
        };
        let raw: RawConfig = toml::from_str(&text).map_err(|_| anyhow::anyhow!("config error"))?;
        check_patterns(&raw.redact.extra_patterns)?;
        Ok(raw.redact.extra_patterns)
    }

    /// Writes [`DEFAULT_FILE`] to `path` if there is no file there. Never replaces one.
    /// Returns whether it wrote the file.
    pub fn write_default(path: &Path) -> anyhow::Result<bool> {
        use std::io::Write;
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            // Only the directory itself is private: its parents (`~/.config`) are made as
            // the umask says.
            if let Some(parent) = dir.parent().filter(|d| !d.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("cannot create {}", parent.display()))?;
            }
            match std::fs::DirBuilder::new().mode(0o700).create(dir) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => {
                    return Err(e).with_context(|| format!("cannot create {}", dir.display()));
                }
            }
        }
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path);
        let mut file = match file {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
            Err(e) => return Err(e).with_context(|| format!("cannot create {}", path.display())),
        };
        file.write_all(DEFAULT_FILE.as_bytes())
            .with_context(|| format!("cannot write {}", path.display()))?;
        Ok(true)
    }

    pub fn load(path: &Path) -> anyhow::Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                Self::parse(&text).with_context(|| format!("invalid config {}", path.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    pub fn parse(text: &str) -> anyhow::Result<Self> {
        // Report only the kind and position of a syntax error: messages can echo values.
        let raw: RawConfig = toml::from_str(text).map_err(|e| match e.span() {
            Some(span) => {
                let line = text[..span.start].matches('\n').count() + 1;
                anyhow::anyhow!("config error near line {line}")
            }
            None => anyhow::anyhow!("config error"),
        })?;
        let d = Self::default();
        let hour = Duration::from_secs(3600);
        let stun = raw.transport.stun.unwrap_or(d.transport.stun);
        for url in &stun {
            if url.contains('@') || denrei_rtc::StunServer::parse(url).is_none() {
                bail!("transport.stun: each entry is stun:host[:port], without credentials");
            }
        }
        check_patterns(&raw.redact.extra_patterns)?;
        let _ = (raw.events.retain_days, raw.log);
        let bin = |field: &str, v: Option<String>| -> anyhow::Result<Option<std::path::PathBuf>> {
            match v {
                Some(p) if !p.starts_with('/') => bail!("{field}: an absolute path"),
                Some(p) => Ok(Some(p.into())),
                None => Ok(None),
            }
        };
        let claude_bin = bin("launch.claude", raw.launch.claude)?;
        let codex_bin = bin("launch.codex", raw.launch.codex)?;
        let gateway = match raw.relay.gateway.or(raw.push.gateway) {
            Some(url) => Some(
                crate::relay::check_url(&url)
                    .context("relay.gateway: an https URL without credentials")?,
            ),
            None => None,
        };
        Ok(Self {
            transport: Transport {
                local: raw.transport.local.unwrap_or(d.transport.local),
                internet: raw.transport.internet.unwrap_or(d.transport.internet),
                listen_port: raw.transport.listen_port.unwrap_or(d.transport.listen_port),
                stun,
                port_mapping: raw
                    .transport
                    .port_mapping
                    .unwrap_or(d.transport.port_mapping),
                hub: raw.transport.hub.unwrap_or(d.transport.hub),
                #[cfg(feature = "e2e-unsignaled-classes")]
                e2e_allow_unsignaled_classes: raw
                    .transport
                    .e2e_allow_unsignaled_classes
                    .unwrap_or(false),
            },
            approval_wait: duration(
                "attach.approval_wait",
                raw.attach.approval_wait,
                d.approval_wait,
                Duration::from_secs(10),
                MAX_WAIT,
            )?,
            stop_wait: duration(
                "attach.stop_wait",
                raw.attach.stop_wait,
                d.stop_wait,
                Duration::from_secs(10),
                MAX_WAIT,
            )?,
            off_session_close_after: duration(
                "attach.off_session_close_after",
                raw.attach.off_session_close_after,
                d.off_session_close_after,
                hour,
                Duration::from_secs(365 * 24 * 3600),
            )?,
            closed_session_retention: duration(
                "attach.closed_session_retention",
                raw.attach.closed_session_retention,
                d.closed_session_retention,
                hour,
                Duration::from_secs(365 * 24 * 3600),
            )?,
            allow_unsafe_modes: raw.attach.allow_unsafe_modes.unwrap_or(false),
            return_on_input: raw.attach.return_on_input.unwrap_or(d.return_on_input),
            queue_limit: raw.limits.queue_limit.unwrap_or(d.queue_limit).clamp(1, 50),
            stale_threshold: duration(
                "limits.stale_threshold",
                raw.limits.stale_threshold,
                d.stale_threshold,
                Duration::from_secs(10),
                MAX_WAIT,
            )?,
            max_launched: match raw.limits.max_launched {
                None => d.max_launched,
                Some(n @ 1..=50) => n,
                Some(_) => bail!("limits.max_launched: must be between 1 and 50"),
            },
            dev_local_clients: raw.launch.dev_local_clients.unwrap_or(false),
            release_after: duration(
                "launch.release_after",
                raw.launch.release_after,
                d.release_after,
                Duration::from_secs(5),
                MAX_WAIT,
            )?,
            claude_models_set: raw.launch.claude_models.is_some(),
            claude_models: match raw.launch.claude_models {
                Some(list) => claude_models(list)?,
                None => d.claude_models,
            },
            claude_bin,
            codex_bin,
            retain_per_session: raw
                .events
                .retain_per_session
                .unwrap_or(d.retain_per_session)
                .max(100),
            redact_extra_patterns: raw.redact.extra_patterns,
            host_name: raw.host.name.unwrap_or(d.host_name),
            relay: Relay { gateway },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_is_default() {
        let c = Config::parse("").unwrap();
        assert_eq!(c.approval_wait, MAX_WAIT);
        assert!(c.return_on_input);
        assert_eq!(c.queue_limit, 5);
        let c = Config::parse("[attach]\nreturn_on_input = false\n").unwrap();
        assert!(!c.return_on_input);
    }

    #[test]
    fn a_bad_pattern_is_reported_in_one_line() {
        for (second, why) in [
            ("k(ey", "unclosed group"),
            ("(?x)\\nk(ey", "unclosed group"),
            ("(a{1000}){1000}", "size limit"),
        ] {
            let text = format!("[redact]\nextra_patterns = [\"ok\", \"{second}\"]\n");
            let e = format!("{:#}", Config::parse(&text).unwrap_err());
            assert!(
                e.starts_with("redact.extra_patterns: entry 2 is not"),
                "{e}"
            );
            assert!(e.contains(why) && !e.contains("k(ey"), "{e}");
            assert_eq!(e.lines().count(), 1, "{e}");
        }
    }

    #[test]
    fn values_and_limits() {
        let c = Config::parse("[attach]\napproval_wait = \"30m\"\n[limits]\nqueue_limit = 3\n")
            .unwrap();
        assert_eq!(c.approval_wait, Duration::from_secs(1800));
        assert_eq!(c.queue_limit, 3);
        assert!(Config::parse("[attach]\nstop_wait = \"8d\"\n").is_err());
        assert!(Config::parse("[attach]\nunknown = 1\n").is_err());
        assert!(Config::parse("[transport]\nstun = [\"turn:u@x\"]\n").is_err());
        let t = Config::parse("[transport]\nlocal = false\nlisten_port = 4567\nstun = []\n")
            .unwrap()
            .transport;
        assert!(!t.local && t.listen_port == 4567 && t.stun.is_empty());
        assert!(t.port_mapping && t.rtc_config().port_mapping);
        assert!(t.internet);
        let t = Config::parse("[transport]\ninternet = false\n")
            .unwrap()
            .transport;
        assert!(!t.internet && t.local);
        let t = Config::parse("[transport]\nport_mapping = false\n")
            .unwrap()
            .transport;
        assert!(!t.port_mapping && !t.rtc_config().port_mapping);
        assert!(Config::parse("[relay]\nurl = \"https://x\"\n").is_err());
    }

    #[test]
    fn stun_servers_and_the_test_switch() {
        let t = Config::parse(
            "[transport]\nstun = [\"stun:a.example:19302\", \"stun:[2001:db8::1]\"]\n",
        )
        .unwrap()
        .transport;
        let servers = t.rtc_config().stun;
        assert_eq!(servers.len(), 2);
        assert_eq!(
            (servers[0].host.as_str(), servers[0].port),
            ("a.example", 19302)
        );
        assert!(Config::parse("[transport]\nstun = [\"stun:\"]\n").is_err());
        assert!(Config::parse("[transport]\nstun = [\"stun:2001:db8::1\"]\n").is_err());
        assert_eq!(Config::default().transport.rtc_config().stun.len(), 1);
        let switch = "[transport]\ne2e_allow_unsignaled_classes = true\n";
        // A build without the e2e feature doesn't know the key at all.
        #[cfg(not(feature = "e2e-unsignaled-classes"))]
        assert!(Config::parse(switch).is_err());
        #[cfg(feature = "e2e-unsignaled-classes")]
        assert!(
            Config::parse(switch)
                .unwrap()
                .transport
                .e2e_allow_unsignaled_classes
        );
    }

    #[test]
    fn relay_section() {
        assert!(Config::parse("").unwrap().relay.gateway.is_none());
        let r = Config::parse("[relay]\ngateway = \"https://gw.example/\"\n")
            .unwrap()
            .relay;
        assert_eq!(r.gateway.as_deref(), Some("https://gw.example"));
        assert!(Config::parse("[relay]\ngateway = \"http://gw.example\"\n").is_err());
        assert!(Config::parse("[relay]\ngateway = \"https://u:p@gw.example\"\n").is_err());
        assert!(Config::parse("[relay]\nother = 1\n").is_err());
        // An earlier configuration's `[push]`: its gateway is the relay's.
        let r = Config::parse("[push]\ngateway = \"https://old.example\"\nalerts_per_hour = 5\n")
            .unwrap()
            .relay;
        assert_eq!(r.gateway.as_deref(), Some("https://old.example"));
        let r = Config::parse(
            "[relay]\ngateway = \"https://new.example\"\n[push]\ngateway = \"https://old.example\"\n",
        )
        .unwrap()
        .relay;
        assert_eq!(r.gateway.as_deref(), Some("https://new.example"));
    }

    #[test]
    fn launch_settings() {
        let c = Config::parse("").unwrap();
        assert!(c.max_launched == 5 && !c.dev_local_clients);
        let c = Config::parse("[limits]\nmax_launched = 1\n[launch]\ndev_local_clients = true\n")
            .unwrap();
        assert!(c.max_launched == 1 && c.dev_local_clients);
        assert!(Config::parse("[limits]\nmax_launched = 0\n").is_err());
        assert!(Config::parse("[limits]\nmax_launched = 51\n").is_err());
    }

    #[test]
    fn claude_models() {
        let names = |c: &Config| -> Vec<(String, String)> {
            c.claude_models
                .iter()
                .map(|m| (m.model.clone(), m.name.clone()))
                .collect()
        };
        let c = Config::parse("").unwrap();
        assert!(!c.claude_models_set);
        assert_eq!(
            names(&c),
            [
                ("claude-opus-5-5", "Opus 5.5"),
                ("claude-fable-5-2", "Fable 5.2"),
                ("claude-sonnet-5-5", "Sonnet 5.5"),
                ("claude-haiku-5-5", "Haiku 5.5"),
            ]
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
        );
        assert!(
            c.claude_models
                .iter()
                .all(|m| m.efforts == ["low", "medium", "high", "xhigh", "max"]
                    && m.default_effort.is_none())
        );
        let c = Config::parse(
            "[launch]\nclaude_models = [{ id = \"claude-opus-6-0\", name = \"Opus 6\" }, \
             { id = \"claude-opus-5-5[1m]\", name = \"Opus 5.5 (1M)\" }]\n",
        )
        .unwrap();
        assert!(c.claude_models_set);
        assert_eq!(
            names(&c),
            [
                ("claude-opus-6-0".to_owned(), "Opus 6".to_owned()),
                ("claude-opus-5-5[1m]".to_owned(), "Opus 5.5 (1M)".to_owned())
            ]
        );
        // None at all: no models offered by name.
        assert!(
            Config::parse("[launch]\nclaude_models = []\n")
                .unwrap()
                .claude_models
                .is_empty()
        );
        for bad in [
            r#"[{ id = "-x", name = "X" }]"#,
            r#"[{ id = "a b", name = "X" }]"#,
            r#"[{ id = "a", name = "" }]"#,
            r#"[{ id = "a", name = " A" }]"#,
            r#"[{ id = "a", name = "A\n" }]"#,
            r#"[{ id = "a", name = "A" }, { id = "a", name = "B" }]"#,
            r#"[{ id = "a" }]"#,
            r#"[{ id = "a", name = "A", efforts = [] }]"#,
            r#""claude-opus-5-5""#,
        ] {
            let text = format!("[launch]\nclaude_models = {bad}\n");
            assert!(Config::parse(&text).is_err(), "{bad}");
        }
        let long = format!(r#"[{{ id = "a", name = "{}" }}]"#, "n".repeat(65));
        assert!(Config::parse(&format!("[launch]\nclaude_models = {long}\n")).is_err());
        let many: Vec<String> = (0..33)
            .map(|i| format!(r#"{{ id = "m{i}", name = "M{i}" }}"#))
            .collect();
        let text = format!("[launch]\nclaude_models = [{}]\n", many.join(", "));
        assert!(Config::parse(&text).is_err());
    }

    #[test]
    fn the_default_file_gives_the_defaults() {
        let defaults = format!("{:?}", Config::default());
        assert_eq!(
            format!("{:?}", Config::parse(DEFAULT_FILE).unwrap()),
            defaults
        );
        // With every item uncommented (but the gateway, which has none), the values shown
        // are the defaults.
        let item = regex::Regex::new(r"^# (\[[a-z]+\]|[a-z_]+ = )").unwrap();
        let uncommented: String = DEFAULT_FILE
            .lines()
            // Examples, not defaults.
            .filter(|l| {
                !["# gateway", "# claude", "# codex"]
                    .iter()
                    .any(|p| l.starts_with(p))
            })
            .map(|l| {
                if item.is_match(l) {
                    l.trim_start_matches("# ")
                } else {
                    l
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(uncommented.contains("\n[log]\nlevel = \"info\""));
        assert_eq!(
            format!("{:?}", Config::parse(&uncommented).unwrap()),
            defaults
        );
    }

    #[test]
    fn the_default_file_never_replaces_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/config.toml");
        assert!(Config::write_default(&path).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), DEFAULT_FILE);
        // Private, whatever the umask: the file, and the directory made for it.
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&dir.path().join("sub")), 0o700);
        std::fs::write(&path, "[limits]\nqueue_limit = 3\n").unwrap();
        assert!(!Config::write_default(&path).unwrap());
        assert_eq!(Config::load(&path).unwrap().queue_limit, 3);
    }

    #[test]
    fn syntax_error_hides_values() {
        let err = Config::parse("[host]\nname = \"secret-value")
            .unwrap_err()
            .to_string();
        assert!(!err.contains("secret"), "{err}");
    }
}
