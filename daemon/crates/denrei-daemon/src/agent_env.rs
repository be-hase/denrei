//! The variables of the user's shell, for the agents alone (docs/spec/02-agent-adapters.md#the-shells-variables).
//!
//! denrei for Mac hands them over on the daemon's input. They never become the daemon's own: a
//! proxy, say, that the shell sets is the agent's to use, not the relay connection's.

use std::ffi::OsString;
use std::io::Read;
use std::os::unix::ffi::OsStringExt;
use std::sync::OnceLock;
use std::time::Duration;

static SHELL: OnceLock<Vec<(OsString, OsString)>> = OnceLock::new();

/// More than a process can be started with.
const MAX: u64 = 2 * 1024 * 1024;

/// Reads them from `input` (`NAME=value`, each ended by a NUL) until it ends, for `wait` at most.
pub fn read(input: impl Read + Send + 'static, wait: Duration) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut all = Vec::new();
        let read = input.take(MAX + 1).read_to_end(&mut all);
        let _ = tx.send(read.map(|_| all));
    });
    match rx.recv_timeout(wait) {
        Ok(Ok(all)) if all.len() as u64 <= MAX => {
            let vars = parse(&all);
            tracing::info!(count = vars.len(), "the agents get the shell's variables");
            let _ = SHELL.set(vars);
        }
        _ => tracing::warn!("the shell's variables couldn't be read; the agents go without them"),
    }
}

fn parse(all: &[u8]) -> Vec<(OsString, OsString)> {
    all.split(|b| *b == 0)
        .filter_map(|entry| {
            let at = entry.iter().position(|b| *b == b'=')?;
            let name = std::str::from_utf8(&entry[..at]).ok()?;
            passed(name).then(|| {
                let value = OsString::from_vec(entry[at + 1..].to_vec());
                (name.into(), value)
            })
        })
        .collect()
}

/// Whether the agents get variable `name` of the shell's. Not what is about the shell itself or
/// its terminal, what the daemon has itself (`PATH`, and where the agents keep what is theirs),
/// denrei's own, or what marks a child of another Claude Code session.
fn passed(name: &str) -> bool {
    const ONES: [&str; 19] = [
        "PATH",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "CLAUDECODE",
        "CLAUDE_PID",
        "PWD",
        "OLDPWD",
        "SHLVL",
        "_",
        "HOME",
        "USER",
        "LOGNAME",
        "SHELL",
        "TMPDIR",
        "TERM",
        "COLORTERM",
        "COLUMNS",
        "LINES",
        "TTY",
    ];
    const KINDS: [&str; 6] = ["DENREI_", "TERM_", "XPC_", "__CF", "DYLD_", "BASH_FUNC_"];
    !name.is_empty() && !ONES.contains(&name) && !KINDS.iter().any(|k| name.starts_with(k))
}

/// Gives an agent's command the shell's variables.
pub fn give(cmd: &mut tokio::process::Command) {
    if let Some(vars) = SHELL.get() {
        cmd.envs(vars.iter().map(|(k, v)| (k, v)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_agents_get_what_the_user_set_and_not_what_is_the_shells_or_denreis() {
        let all = b"GRAFANA_TOKEN=a=b\nc\0PATH=/x\0PWD=/y\0ANTHROPIC_API_KEY=k\0CLAUDE_CONFIG_DIR=/z\0CLAUDECODE=1\0CLAUDE_CODE_USE_BEDROCK=1\0CODEX_HOME=/w\0DENREI_HOME=/v\0TERM_PROGRAM=t\0HTTPS_PROXY=http://p\0EMPTY=\0broken\0=x\0";
        let got: Vec<(String, String)> = parse(all)
            .into_iter()
            .map(|(k, v)| (k.into_string().unwrap(), v.into_string().unwrap()))
            .collect();
        let want = [
            ("GRAFANA_TOKEN", "a=b\nc"),
            ("ANTHROPIC_API_KEY", "k"),
            ("CLAUDE_CODE_USE_BEDROCK", "1"),
            ("HTTPS_PROXY", "http://p"),
            ("EMPTY", ""),
        ];
        assert_eq!(got, want.map(|(k, v)| (k.to_owned(), v.to_owned())));
    }
}
