//! denrei's agent plugins that are still installed (docs/spec/02-agent-adapters.md#the-agent-plugins).
//!
//! denrei doesn't use them, and one that is installed does nothing: `denrei hook` answers
//! its hooks with nothing. `denrei status`, `denrei doctor` and the Mac app's menu say when
//! one is there, with the commands that remove it. They only read the agents' own files, and
//! never remove a plugin.

use std::io::Read;
use std::path::Path;

use denrei_proto::Agent;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::launch::Locations;

/// The largest of the agents' files read for this.
const MAX_FILE: u64 = 4 << 20;

/// An installed plugin of denrei's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installed {
    pub agent: Agent,
    /// Its id at the agent: `denrei@<marketplace>`.
    pub plugin: String,
    /// The shell commands that remove it, in order.
    pub remove: Vec<String>,
}

impl Installed {
    /// What `denrei doctor` and `denrei status` call it.
    pub fn name(&self) -> String {
        format!("{} plugin", agent_name(self.agent))
    }

    /// What they say of it, after its name.
    pub fn describe(&self) -> String {
        format!(
            "{} is installed, but denrei doesn't need it; remove it with `{}`, then restart the {} sessions that run",
            self.plugin,
            self.remove.join(" && "),
            agent_name(self.agent),
        )
    }
}

fn agent_name(agent: Agent) -> &'static str {
    match agent {
        Agent::Claude => "Claude Code",
        Agent::Codex => "Codex",
    }
}

/// denrei's plugins installed for the agents whose directories `loc` names, Claude Code's
/// first. A file that can't be read, or isn't as expected, names none.
pub fn installed(loc: &Locations) -> Vec<Installed> {
    let mut out = claude(&loc.claude);
    out.extend(codex(&loc.codex));
    out
}

/// Claude Code's: `plugins/installed_plugins.json` lists each plugin's installs, by scope.
fn claude(config: &Path) -> Vec<Installed> {
    let Some(v) = read(&config.join("plugins").join("installed_plugins.json"))
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
    else {
        return Vec::new();
    };
    let plugins = v.get("plugins").and_then(Value::as_object);
    let mut out = Vec::new();
    for (plugin, installs) in plugins.into_iter().flatten() {
        let Some(marketplace) = marketplace(plugin) else {
            continue;
        };
        let installs = installs.as_array().map_or(&[][..], Vec::as_slice);
        let mut remove: Vec<String> = installs.iter().map(|i| uninstall(plugin, i)).collect();
        if remove.is_empty() {
            continue;
        }
        if marketplace == "denrei" {
            remove.push(format!("claude plugin marketplace remove {marketplace}"));
        }
        out.push(Installed {
            agent: Agent::Claude,
            plugin: plugin.clone(),
            remove,
        });
    }
    out
}

/// The command that undoes install `i` of Claude Code plugin `plugin`: one of a project's is
/// uninstalled from its directory.
fn uninstall(plugin: &str, i: &Value) -> String {
    let text = |k: &str| i.get(k).and_then(Value::as_str);
    match text("scope") {
        Some(scope @ ("project" | "local")) => {
            let cd = text("projectPath")
                .map(|d| format!("cd {} && ", quoted(&crate::util::printable(d))))
                .unwrap_or_default();
            format!("({cd}claude plugin uninstall {plugin} --scope {scope})")
        }
        _ => format!("claude plugin uninstall {plugin}"),
    }
}

/// Codex's: `config.toml` has a `[plugins."<plugin>@<marketplace>"]` table for each.
fn codex(home: &Path) -> Vec<Installed> {
    let Some(config) = read(&home.join("config.toml")).and_then(|t| t.parse::<toml::Table>().ok())
    else {
        return Vec::new();
    };
    let plugins = config.get("plugins").and_then(toml::Value::as_table);
    let mut out = Vec::new();
    for plugin in plugins.into_iter().flat_map(|t| t.keys()) {
        let Some(marketplace) = marketplace(plugin) else {
            continue;
        };
        let mut remove = vec![format!("codex plugin remove {plugin}")];
        if marketplace == "denrei" {
            remove.push(format!("codex plugin marketplace remove {marketplace}"));
        }
        out.push(Installed {
            agent: Agent::Codex,
            plugin: plugin.clone(),
            remove,
        });
    }
    out
}

/// The marketplace of plugin id `id` when it is denrei's. Only a plain name counts: it goes
/// into the commands the user is shown.
fn marketplace(id: &str) -> Option<&str> {
    let m = id.strip_prefix("denrei@")?;
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-');
    (!m.is_empty() && m.bytes().all(plain)).then_some(m)
}

/// `s` as one word for a shell.
fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// A regular file's text, at most `MAX_FILE`: a pipe in its place can't hold the read.
fn read(path: &Path) -> Option<String> {
    let file = path.to_str().and_then(crate::util::open_regular)?;
    let mut text = String::new();
    file.take(MAX_FILE + 1).read_to_string(&mut text).ok()?;
    (text.len() as u64 <= MAX_FILE).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(dir: &Path) -> Locations {
        let loc = Locations {
            home: dir.to_owned(),
            claude: dir.join("claude"),
            codex: dir.join("codex"),
        };
        std::fs::create_dir_all(loc.claude.join("plugins")).unwrap();
        std::fs::create_dir_all(&loc.codex).unwrap();
        loc
    }

    fn write(loc: &Locations, claude: &str, codex: &str) {
        std::fs::write(loc.claude.join("plugins/installed_plugins.json"), claude).unwrap();
        std::fs::write(loc.codex.join("config.toml"), codex).unwrap();
    }

    #[test]
    fn installed_plugins_are_found_with_the_commands_that_remove_them() {
        let dir = tempfile::tempdir().unwrap();
        let loc = at(dir.path());
        assert_eq!(installed(&loc), []);
        // As Claude Code 2.1.357 and Codex 0.179.0 write them.
        write(
            &loc,
            r#"{"version": 2, "plugins": {
                "denrei@denrei": [{"scope": "user", "installPath": "/x/0.2.0", "version": "0.2.0"}],
                "denrei@fork": [{"scope": "local", "projectPath": "/w/it's", "installPath": "/y"}],
                "denrei@$(rm)": [{"scope": "user"}],
                "gone@denrei": [{"scope": "user"}],
                "other@market": [{"scope": "user"}]}}"#,
            "[marketplaces.denrei]\nsource_type = \"git\"\n\n[plugins.\"denrei@denrei\"]\nenabled = true\n\n\
             [plugins.\"other@market\"]\nenabled = true\n",
        );
        let found = installed(&loc);
        let expected = [
            (
                Agent::Claude,
                "denrei@denrei",
                vec![
                    "claude plugin uninstall denrei@denrei",
                    "claude plugin marketplace remove denrei",
                ],
            ),
            (
                Agent::Claude,
                "denrei@fork",
                vec![r"(cd '/w/it'\''s' && claude plugin uninstall denrei@fork --scope local)"],
            ),
            (
                Agent::Codex,
                "denrei@denrei",
                vec![
                    "codex plugin remove denrei@denrei",
                    "codex plugin marketplace remove denrei",
                ],
            ),
        ];
        assert_eq!(found.len(), expected.len(), "{found:?}");
        for (p, (agent, plugin, remove)) in found.iter().zip(expected) {
            assert_eq!((p.agent, p.plugin.as_str()), (agent, plugin));
            assert_eq!(p.remove, remove);
        }
        assert_eq!(found[2].name(), "Codex plugin");
        assert_eq!(
            found[2].describe(),
            "denrei@denrei is installed, but denrei doesn't need it; remove it with `codex plugin remove denrei@denrei \
             && codex plugin marketplace remove denrei`, then restart the Codex sessions that run"
        );
    }

    #[test]
    fn files_that_arent_as_expected_name_none() {
        let dir = tempfile::tempdir().unwrap();
        let loc = at(dir.path());
        for (claude, codex) in [
            ("", ""),
            ("[]", "plugins = 1"),
            (r#"{"plugins": []}"#, "[plugins"),
            (
                r#"{"plugins": {"denrei@denrei": []}}"#,
                "[plugins]\ndenrei = 1",
            ),
        ] {
            write(&loc, claude, codex);
            assert_eq!(installed(&loc), [], "{claude} {codex}");
        }
    }
}
