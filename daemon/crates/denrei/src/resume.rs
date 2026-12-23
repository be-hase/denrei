//! `denrei resume`: the conversations devices started or resumed, and opening one in this
//! terminal (docs/spec/02-agent-adapters.md#opening-them-at-the-mac). Claude Code's
//! `--resume` picker leaves out conversations made in print mode, as the daemon runs them.

use std::io::{IsTerminal, Write};
use std::process::ExitCode;
use std::time::Duration;

use denrei_daemon::util::printable;
use serde::Deserialize;
use serde_json::{Value, json};

/// Longer than the daemon waits for its process to be gone (`control::RESUME_WAIT`).
pub const RELEASE_TIMEOUT: Duration = Duration::from_secs(30);

/// One entry of `resume.list`.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Conversation {
    pub session: String,
    pub agent: String,
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
    pub cwd: String,
    #[serde(default)]
    pub device: String,
    pub held: String,
    #[serde(default)]
    pub busy: bool,
}

impl Conversation {
    /// Its name, else its directory's.
    pub fn name(&self) -> String {
        let name = self
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .or_else(|| self.cwd.rsplit('/').find(|p| !p.is_empty()))
            .unwrap_or(&self.id);
        printable(name)
    }

    pub fn agent_name(&self) -> &str {
        match self.agent.as_str() {
            "claude" => "Claude Code",
            "codex" => "Codex",
            other => other,
        }
    }

    /// Where it is, as the list says it.
    pub fn place(&self) -> String {
        let device = if self.device.is_empty() {
            "your device".to_owned()
        } else {
            printable(&self.device)
        };
        match (self.held.as_str(), self.busy) {
            ("daemon", true) => format!("running a turn for {device}"),
            ("daemon", false) => format!("kept for {device}; opening it here lets go of it"),
            ("releasing", _) => "being let go of".into(),
            ("released", _) => "free to open here".into(),
            ("mac", _) => "open in a terminal at this Mac".into(),
            ("leftover", _) => "held by a Claude Code process from before denrei restarted".into(),
            ("shared", true) => "running a turn; opens here beside it".into(),
            ("shared", false) => "opens here at any time".into(),
            (other, _) => other.to_owned(),
        }
    }
}

/// The list as `denrei resume` prints it: numbered, newest first, the home directory as `~`.
pub fn render(list: &[Conversation], home: Option<&str>) -> String {
    if list.is_empty() {
        return "No conversations from your devices: one a device starts or resumes is listed \
                here while denrei runs it.\n"
            .into();
    }
    let mut out = String::from("Conversations from your devices, newest first:\n\n");
    for (i, c) in list.iter().enumerate() {
        out.push_str(&format!("{:>3}  {}\n", i + 1, c.name()));
        out.push_str(&format!(
            "     {} · {} · {}\n",
            c.agent_name(),
            c.place(),
            printable(&tilde(&c.cwd, home))
        ));
    }
    out.push_str("\nOpen one here with `denrei resume <number>`.\n");
    out
}

fn tilde(path: &str, home: Option<&str>) -> String {
    match home
        .map(|h| h.trim_end_matches('/'))
        .filter(|h| !h.is_empty())
    {
        Some(h) if path == h => "~".into(),
        Some(h) => match path.strip_prefix(h).filter(|rest| rest.starts_with('/')) {
            Some(rest) => format!("~{rest}"),
            None => path.to_owned(),
        },
        None => path.to_owned(),
    }
}

/// The conversation `target` names: its number in the list, its session id, or the agent's
/// id of it.
pub fn pick<'a>(list: &'a [Conversation], target: &str) -> Result<&'a Conversation, String> {
    let target = target.trim();
    if let Some(c) = list.iter().find(|c| c.session == target || c.id == target) {
        return Ok(c);
    }
    if !target.is_empty() && target.len() <= 4 && target.bytes().all(|b| b.is_ascii_digit()) {
        let n: usize = target.parse().unwrap_or(0);
        return match n.checked_sub(1).and_then(|i| list.get(i)) {
            Some(c) => Ok(c),
            None if list.is_empty() => Err("there are no conversations from your devices".into()),
            None => Err(format!(
                "there is no conversation {n}: `denrei resume` lists {}",
                list.len()
            )),
        };
    }
    Err(format!(
        "no conversation from your devices is {}; `denrei resume` lists them",
        printable(target)
    ))
}

/// What the daemon answered to `resume.release`.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Release {
    pub state: String,
    pub cwd: String,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub program: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub message: Option<String>,
}

/// A request to the daemon: `(output, message)`.
pub type Request<'a> =
    dyn Fn(&str, Value, Duration) -> anyhow::Result<(Option<Value>, Option<String>)> + 'a;

/// `denrei resume [<target>] [--interrupt]`. `ask`: whether to stop a turn that runs
/// (`ask_interrupt`).
pub fn run(
    target: Option<&str>,
    interrupt: bool,
    request: &Request,
    ask: &dyn Fn(&Conversation) -> anyhow::Result<bool>,
) -> anyhow::Result<ExitCode> {
    let (output, message) = request("resume.list", json!({}), Duration::from_secs(10))?;
    let Some(list) = output
        .as_ref()
        .and_then(|o| o.get("conversations"))
        .cloned()
    else {
        anyhow::bail!(
            "{}",
            message.unwrap_or_else(
                || "this denrei daemon doesn't list conversations; update it".into()
            )
        );
    };
    let list: Vec<Conversation> = list
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| serde_json::from_value(c.clone()).ok())
        .collect();
    let home = std::env::var("HOME").ok();
    let Some(target) = target else {
        print!("{}", render(&list, home.as_deref()));
        return Ok(ExitCode::SUCCESS);
    };
    let c = match pick(&list, target) {
        Ok(c) => c.clone(),
        Err(e) => {
            eprintln!("denrei: {e}");
            return Ok(ExitCode::FAILURE);
        }
    };
    let mut interrupt = interrupt;
    loop {
        let (output, message) = request(
            "resume.release",
            json!({"session": c.session, "interrupt": interrupt}),
            RELEASE_TIMEOUT,
        )?;
        let output = output.unwrap_or_default();
        if output.get("error").is_some() {
            eprintln!("denrei: {}", printable(&message.unwrap_or_default()));
            return Ok(ExitCode::FAILURE);
        }
        let r: Release = serde_json::from_value(output)
            .map_err(|e| anyhow::anyhow!("bad reply from the daemon: {e}"))?;
        match r.state.as_str() {
            "free" => return open(&c, &r),
            "busy" if !interrupt && ask(&c)? => interrupt = true,
            "busy" => {
                eprintln!(
                    "denrei: a turn of this conversation is running for {} (or waits for an \
                     approval). Run `denrei resume {} --interrupt` to stop it and open the \
                     conversation here, or try again once it ends.",
                    if c.device.is_empty() {
                        "your device".into()
                    } else {
                        printable(&c.device)
                    },
                    target.trim()
                );
                return Ok(ExitCode::FAILURE);
            }
            "releasing" => {
                eprintln!(
                    "denrei: denrei is still letting go of the conversation; try again in a \
                     moment."
                );
                return Ok(ExitCode::FAILURE);
            }
            "mac" => {
                eprintln!(
                    "denrei: this conversation is open in a terminal at this Mac already; \
                     continue it there. Opening it a second time would fork it."
                );
                return Ok(ExitCode::FAILURE);
            }
            _ => {
                eprintln!(
                    "denrei: {}",
                    printable(
                        &r.message
                            .unwrap_or_else(|| format!("the conversation is {}", r.state))
                    )
                );
                return Ok(ExitCode::FAILURE);
            }
        }
    }
}

/// Asks whether to stop the turn, in a terminal; `false` without one.
pub fn ask_interrupt(c: &Conversation) -> anyhow::Result<bool> {
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        return Ok(false);
    }
    print!(
        "A turn of \"{}\" is running for {} (or waits for an approval).\nStop it and open the \
         conversation here? [y/N] ",
        c.name(),
        if c.device.is_empty() {
            "your device".into()
        } else {
            printable(&c.device)
        }
    );
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
}

/// Runs the agent's command in place of denrei, in the conversation's directory.
fn open(c: &Conversation, r: &Release) -> anyhow::Result<ExitCode> {
    use std::os::unix::process::CommandExt;
    let program = r.program.clone().unwrap_or_else(|| c.agent.clone());
    eprintln!(
        "Opening \"{}\" in {}: {}",
        c.name(),
        printable(&r.cwd),
        printable(r.command.as_deref().unwrap_or_default())
    );
    let err = std::process::Command::new(&program)
        .args(&r.args)
        .current_dir(&r.cwd)
        .exec();
    anyhow::bail!("cannot run {program} in {}: {err}", r.cwd)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conv(n: u32, agent: &str, held: &str, busy: bool) -> Conversation {
        Conversation {
            session: format!("{agent}:id-{n}"),
            agent: agent.into(),
            id: format!("id-{n}"),
            title: Some(format!("task {n}")),
            cwd: format!("/Users/me/src/p{n}"),
            device: "iPhone".into(),
            held: held.into(),
            busy,
        }
    }

    #[test]
    fn a_target_is_a_number_a_session_id_or_the_agents_id() {
        let list = [
            conv(1, "claude", "released", false),
            conv(2, "codex", "shared", false),
        ];
        assert_eq!(pick(&list, "1").unwrap().id, "id-1");
        assert_eq!(pick(&list, " 2 ").unwrap().id, "id-2");
        assert_eq!(pick(&list, "codex:id-2").unwrap().id, "id-2");
        assert_eq!(pick(&list, "id-1").unwrap().id, "id-1");
        assert!(pick(&list, "0").is_err());
        assert!(pick(&list, "3").unwrap_err().contains("lists 2"));
        assert!(pick(&list, "nope").is_err());
        assert!(pick(&[], "1").is_err());
    }

    #[test]
    fn the_list_is_numbered_with_where_each_is() {
        let mut untitled = conv(3, "claude", "mac", false);
        untitled.title = None;
        let list = [
            conv(1, "claude", "daemon", true),
            conv(2, "codex", "shared", false),
            untitled,
        ];
        let text = render(&list, Some("/Users/me/"));
        assert!(
            text.contains("  1  task 1\n     Claude Code · running a turn for iPhone · ~/src/p1\n")
        );
        assert!(text.contains("  2  task 2\n     Codex · opens here at any time · ~/src/p2\n"));
        assert!(
            text.contains(
                "  3  p3\n     Claude Code · open in a terminal at this Mac · ~/src/p3\n"
            )
        );
        assert!(render(&[], None).starts_with("No conversations"));
        assert_eq!(tilde("/Users/meme/x", Some("/Users/me")), "/Users/meme/x");
    }

    #[test]
    fn a_free_conversation_is_released_then_opened_and_a_busy_one_is_left() {
        let list = json!({"conversations": [{"session": "claude:u", "agent": "claude", "id": "u",
            "cwd": "/nonexistent-denrei-dir", "held": "daemon", "busy": true}]});
        let asked = std::cell::RefCell::new(Vec::new());
        let request = |cmd: &str, args: Value, _: Duration| {
            asked.borrow_mut().push((cmd.to_owned(), args));
            Ok(match cmd {
                "resume.list" => (Some(list.clone()), None),
                _ => (
                    Some(
                        json!({"session": "claude:u", "agent": "claude", "state": "busy",
                        "cwd": "/nonexistent-denrei-dir"}),
                    ),
                    None,
                ),
            })
        };
        // Not stopped when the answer is no.
        let code = run(Some("1"), false, &request, &|_| Ok(false)).unwrap();
        assert_eq!(code, ExitCode::FAILURE);
        let asked = asked.into_inner();
        assert_eq!(asked.len(), 2);
        assert_eq!(asked[1].0, "resume.release");
        assert_eq!(
            asked[1].1,
            json!({"session": "claude:u", "interrupt": false})
        );
    }
}
