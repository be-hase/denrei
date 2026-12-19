//! The plugins' versions, as their hooks report them
//! (docs/spec/02-agent-adapters.md#plugin-versions).
//!
//! Each plugin's hook launcher passes the plugin's version to `denrei hook` in
//! `DENREI_PLUGIN_VERSION`, and the hook client sends it with the hook. The daemon keeps the
//! latest one per agent, and `denrei status`, `denrei doctor` and the Mac app's menu say when it
//! is older than [`MIN_PLUGIN_VERSION`]. Nothing else depends on it: a hook is served the same
//! whatever version it reports.

use std::collections::BTreeMap;
use std::fmt;

use denrei_proto::Agent;
use serde::{Deserialize, Serialize};

/// The name of the variable the launchers set.
pub const VERSION_VAR: &str = "DENREI_PLUGIN_VERSION";

/// The oldest plugin whose hooks this daemon serves in full. Raised only when the hooks
/// change in a way this daemon needs (an event it relies on, or what the launcher passes),
/// not with every release of the plugins.
pub const MIN_PLUGIN_VERSION: Version = Version(0, 1, 0);

/// What a plugin whose hooks report no version counts as: a launcher reports it from 0.1.0
/// on, so one that doesn't (an earlier launcher, or an earlier `denrei hook` between it and
/// this daemon) is at most that.
const UNREPORTED: Version = Version(0, 1, 0);

/// A plugin version, `MAJOR.MINOR.PATCH`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u32, pub u32, pub u32);

impl Version {
    /// `MAJOR.MINOR.PATCH`, with a pre-release or build suffix (`-…`, `+…`) ignored.
    pub fn parse(s: &str) -> Option<Self> {
        let core = s.split(['-', '+']).next()?;
        let mut parts = core.split('.').map(|p| {
            (!p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit()))
                .then(|| p.parse::<u32>().ok())
                .flatten()
        });
        let v = Version(parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(v)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

impl Serialize for Version {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Version {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Version::parse(&s).ok_or_else(|| serde::de::Error::custom("not a plugin version"))
    }
}

/// What the latest hook of an agent's plugin reported: in the `status` output too, which
/// `denrei doctor` reads back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginSeen {
    pub agent: Agent,
    /// The version it reported; `None` when it reported none it could read.
    pub version: Option<Version>,
    /// When that hook came, Unix seconds.
    pub seen_at: u64,
    /// Older than `min`.
    pub outdated: bool,
    /// The daemon's [`MIN_PLUGIN_VERSION`], which `outdated` compares with.
    #[serde(default = "min_plugin_version")]
    pub min: Version,
}

impl PluginSeen {
    /// The line `denrei status` shows, and `denrei doctor` after the check's name.
    pub fn describe(&self) -> String {
        let plugin = plugin_name(self.agent);
        let version = match self.version {
            Some(v) => v.to_string(),
            None => format!("{UNREPORTED} or older (its hooks report no version)"),
        };
        if self.outdated {
            format!(
                "{plugin} {version} is older than this denrei for Mac needs ({}); update the plugin, then restart its sessions",
                self.min
            )
        } else {
            format!("{plugin} {version}")
        }
    }
}

fn min_plugin_version() -> Version {
    MIN_PLUGIN_VERSION
}

/// The plugin's name in what the user reads.
pub fn plugin_name(agent: Agent) -> &'static str {
    match agent {
        Agent::Claude => "the Claude Code plugin",
        Agent::Codex => "the Codex plugin",
    }
}

/// The name of `denrei doctor`'s check of an agent's plugin version.
pub fn check_name(agent: Agent) -> &'static str {
    match agent {
        Agent::Claude => "Claude Code plugin version",
        Agent::Codex => "Codex plugin version",
    }
}

/// What the latest hook of an agent reported: the version, when it came (Unix seconds), and
/// its place in the order hooks arrived in.
#[derive(Debug, Clone, Copy)]
struct Latest {
    agent: Agent,
    version: Option<Version>,
    at: u64,
    arrival: u64,
}

/// The latest version each agent's plugin reported.
#[derive(Debug, Default)]
pub struct Plugins {
    seen: BTreeMap<&'static str, Latest>,
}

impl Plugins {
    /// A hook of `agent` came, from a plugin that reported `version` (as the hook client
    /// sent it), at `now` (Unix seconds). `arrival` orders the hooks as they arrived, before
    /// any of them waited for the engine: one that arrived before the latest kept changes
    /// nothing.
    pub fn hook(&mut self, agent: Agent, version: Option<&str>, now: u64, arrival: u64) {
        let latest = Latest {
            agent,
            version: version.and_then(Version::parse),
            at: now,
            arrival,
        };
        match self.seen.get(agent.as_str()) {
            Some(kept) if kept.arrival > arrival => {}
            _ => {
                self.seen.insert(agent.as_str(), latest);
            }
        }
    }

    /// The plugins seen since the daemon started, Claude Code's first.
    pub fn seen(&self) -> Vec<PluginSeen> {
        self.seen
            .values()
            .map(|l| PluginSeen {
                agent: l.agent,
                version: l.version,
                seen_at: l.at,
                outdated: l.version.unwrap_or(UNREPORTED) < MIN_PLUGIN_VERSION,
                min: MIN_PLUGIN_VERSION,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_read_and_ordered() {
        assert_eq!(Version::parse("0.1.0"), Some(Version(0, 1, 0)));
        assert_eq!(Version::parse("1.20.3-beta.1"), Some(Version(1, 20, 3)));
        assert_eq!(Version::parse("1.2.3+build"), Some(Version(1, 2, 3)));
        for bad in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "1..3",
            "a.b.c",
            "+1.2.3",
            "1.2.-3",
            "1.2.3 ",
            "99999999999.0.0",
        ] {
            assert_eq!(Version::parse(bad), None, "{bad:?}");
        }
        assert!(Version(0, 9, 9) < Version(0, 10, 0));
        assert!(Version(1, 0, 0) > Version(0, 99, 99));
        assert_eq!(Version(0, 1, 0).to_string(), "0.1.0");
    }

    #[test]
    fn the_latest_hook_of_each_agent_is_kept() {
        let mut p = Plugins::default();
        assert!(p.seen().is_empty());
        p.hook(Agent::Codex, Some("0.0.9"), 10, 1);
        p.hook(Agent::Claude, None, 11, 2);
        let seen = p.seen();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].agent, Agent::Claude);
        assert_eq!(seen[0].version, None);
        // Counted as 0.1.0, the minimum.
        assert!(!seen[0].outdated);
        assert_eq!(seen[1].version, Some(Version(0, 0, 9)));
        assert!(seen[1].outdated);
        assert_eq!(
            seen[1].describe(),
            "the Codex plugin 0.0.9 is older than this denrei for Mac needs (0.1.0); update the plugin, then restart its sessions"
        );
        assert_eq!(
            seen[0].describe(),
            "the Claude Code plugin 0.1.0 or older (its hooks report no version)"
        );
        // The latest wins, older or newer.
        p.hook(Agent::Codex, Some("0.1.0"), 12, 4);
        // One that arrived earlier but got to the engine later changes nothing.
        p.hook(Agent::Codex, Some("0.0.9"), 12, 3);
        assert_eq!(p.seen()[1].version, Some(Version(0, 1, 0)));
        assert!(!p.seen()[1].outdated);
        assert_eq!(p.seen()[1].seen_at, 12);
        // One it can't read counts as none.
        p.hook(Agent::Codex, Some("next"), 13, 5);
        assert_eq!(p.seen()[1].version, None);
        // As `status` gives it, and `denrei doctor` reads it back.
        let out = serde_json::to_value(p.seen()).unwrap();
        assert_eq!(
            out,
            serde_json::json!([
                {"agent": "claude", "version": null, "seen_at": 11, "outdated": false, "min": "0.1.0"},
                {"agent": "codex", "version": null, "seen_at": 13, "outdated": false, "min": "0.1.0"},
            ])
        );
        assert_eq!(
            serde_json::from_value::<Vec<PluginSeen>>(out).unwrap(),
            p.seen()
        );
    }

    /// Each launcher reports its plugin's version, as its manifest gives it, and none is
    /// below the minimum.
    #[test]
    fn the_launchers_report_their_manifests_version() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../plugins");
        for (plugin, manifest) in [
            ("claude", ".claude-plugin/plugin.json"),
            ("codex", ".codex-plugin/plugin.json"),
        ] {
            let dir = root.join(plugin);
            let manifest: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(dir.join(manifest)).unwrap())
                    .unwrap();
            let version = manifest["version"].as_str().unwrap();
            let launcher = std::fs::read_to_string(dir.join("bin/denrei-hook")).unwrap();
            let line = format!("{VERSION_VAR}={version}\n");
            assert!(
                launcher.lines().any(|l| format!("{l}\n") == line),
                "{plugin}'s launcher sets {VERSION_VAR}={version}"
            );
            assert!(
                launcher.contains(&format!("export {VERSION_VAR}\n")),
                "{plugin}'s launcher exports {VERSION_VAR}"
            );
            assert!(Version::parse(version).unwrap() >= MIN_PLUGIN_VERSION);
        }
    }
}
