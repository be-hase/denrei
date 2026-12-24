//! `denrei resume`: the conversations devices started or resumed, and opening one in this
//! terminal (docs/spec/02-agent-adapters.md#opening-them-at-the-mac). Claude Code's
//! `--resume` picker leaves out conversations made in print mode, as the daemon runs them.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use denrei_daemon::util::printable;
use serde::Deserialize;
use serde_json::{Value, json};

/// Longer than the daemon waits for its process to be gone (`control::RESUME_WAIT`).
pub const RELEASE_TIMEOUT: Duration = Duration::from_secs(30);
/// The fewest characters of an id the list shows.
const SHORT_ID: usize = 8;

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
    /// What has it at the Mac, while `held` is `mac`.
    #[serde(default)]
    pub mac: Option<denrei_proto::AtMac>,
    #[serde(default)]
    pub busy: bool,
    #[serde(default)]
    pub handoff: bool,
    /// Nothing was said in it yet, so there is nothing to open.
    #[serde(default)]
    pub empty: bool,
    #[serde(default)]
    pub program: Option<String>,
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

    fn device_name(&self) -> String {
        if self.device.is_empty() {
            "your device".to_owned()
        } else {
            printable(&self.device)
        }
    }

    /// Where it is, as the list says it.
    pub fn place(&self) -> String {
        if self.handoff && matches!(self.held.as_str(), "releasing" | "released") {
            return "being opened in a terminal".into();
        }
        let device = self.device_name();
        if self.empty && !self.busy {
            return format!("waits for its first prompt on {device}");
        }
        match (self.held.as_str(), self.busy) {
            ("daemon", true) => format!("running a turn on {device}"),
            ("daemon", false) => format!("on {device}; opens here"),
            ("releasing", _) => "being handed over".into(),
            ("released", _) => "opens here".into(),
            ("mac", _) => match self.mac.as_ref().map(|m| m.place.as_str()) {
                Some("claude_app") => "in use in the Claude app at this Mac".into(),
                Some("other") => "open in another program at this Mac".into(),
                _ => "open in a terminal at this Mac".into(),
            },
            ("leftover", _) => "held by a Claude Code process from before denrei restarted".into(),
            ("shared", true) => "running a turn; opens here beside it".into(),
            ("shared", false) => "opens here at any time".into(),
            (other, _) => other.to_owned(),
        }
    }

    /// The arguments that open it.
    fn args(&self) -> Option<Vec<String>> {
        match self.agent.as_str() {
            "claude" => Some(vec!["--resume".into(), self.id.clone()]),
            "codex" => Some(vec!["resume".into(), self.id.clone()]),
            _ => None,
        }
    }
}

/// The shortest prefix of each id, of at least `SHORT_ID` characters, that no other id in
/// the list starts with (the whole id if none is).
pub fn short_ids(list: &[Conversation]) -> Vec<String> {
    list.iter()
        .enumerate()
        .map(|(i, c)| {
            let chars: Vec<char> = c.id.chars().collect();
            (SHORT_ID.min(chars.len())..=chars.len())
                .map(|n| chars[..n].iter().collect::<String>())
                .find(|p| {
                    list.iter()
                        .enumerate()
                        .all(|(j, o)| j == i || !o.id.starts_with(p.as_str()))
                })
                .unwrap_or_else(|| c.id.clone())
        })
        .collect()
}

/// The list as `denrei resume` prints it, newest first, with the home directory as `~`:
/// numbered for a choice made here (`numbered`), else by the id to give it.
pub fn render(list: &[Conversation], home: Option<&str>, numbered: bool) -> String {
    if list.is_empty() {
        return "No conversations from your devices: one a device starts or resumes is listed \
                here while denrei runs it.\n"
            .into();
    }
    let mut out = String::from("Conversations from your devices, newest first:\n\n");
    for (i, (c, id)) in list.iter().zip(short_ids(list)).enumerate() {
        if numbered {
            out.push_str(&format!("{:>3}  {}\n", i + 1, c.name()));
        } else {
            out.push_str(&format!("  {}\n", c.name()));
        }
        out.push_str(&format!(
            "     {} · {} · {} · {}\n",
            c.agent_name(),
            c.place(),
            printable(&tilde(&c.cwd, home)),
            printable(&id)
        ));
    }
    if !numbered {
        out.push_str("\nOpen one here with `denrei resume <id>`.\n");
    }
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

/// The conversation `target` names: its session id, the agent's id of it, or a prefix of
/// that id (4 characters at least) that names one alone.
pub fn pick<'a>(list: &'a [Conversation], target: &str) -> Result<&'a Conversation, String> {
    let target = target.trim();
    if let Some(c) = list.iter().find(|c| c.session == target || c.id == target) {
        return Ok(c);
    }
    let unknown = || {
        format!(
            "no conversation from your devices is {}; `denrei resume` lists them",
            printable(target)
        )
    };
    if target.chars().count() < 4 {
        return Err(unknown());
    }
    let mut found = list.iter().filter(|c| c.id.starts_with(target));
    match (found.next(), found.next()) {
        (Some(c), None) => Ok(c),
        (Some(_), Some(_)) => Err(format!(
            "more than one conversation starts with {}; give more of its id",
            printable(target)
        )),
        _ => Err(unknown()),
    }
}

/// What the daemon answered to `resume.release`.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Release {
    pub session: String,
    pub agent: String,
    pub state: String,
    pub cwd: String,
    #[serde(default)]
    pub turn: Option<i64>,
    /// While `busy`: a turn runs, and what runs in the background, by its titles.
    #[serde(default)]
    pub turn_runs: bool,
    #[serde(default)]
    pub background: Vec<String>,
    /// The same by its ids, for the interrupt to name.
    #[serde(default)]
    pub background_ids: Vec<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, Option<String>>,
    #[serde(default)]
    pub message: Option<String>,
}

/// A request to the daemon: `(output, message)`.
pub type Request<'a> =
    dyn Fn(&str, Value, Duration) -> anyhow::Result<(Option<Value>, Option<String>)> + 'a;

/// What `denrei resume` asks the user, in a terminal.
pub struct Prompts<'a> {
    /// Which conversation of the list to open; `None`: none.
    pub choose: &'a dyn Fn(&[Conversation]) -> anyhow::Result<Option<usize>>,
    /// Whether to stop what runs (`Release::running` says what).
    pub interrupt: &'a dyn Fn(&Conversation, &str) -> anyhow::Result<bool>,
    /// Whether there is a terminal to ask in.
    pub terminal: bool,
}

/// How a conversation is opened: the agent's command, run in place of denrei.
#[derive(Debug, Clone, PartialEq)]
pub struct Opening {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: String,
    pub env: std::collections::BTreeMap<String, Option<String>>,
}

/// `denrei resume [<target>] [--interrupt]`: what to run, or the exit code without it.
pub fn run(
    target: Option<&str>,
    interrupt: bool,
    request: &Request,
    prompts: &Prompts,
) -> anyhow::Result<Result<(Conversation, Opening), ExitCode>> {
    let (output, message) = request("resume.list", json!({}), Duration::from_secs(10))?;
    if let Some(error) = output.as_ref().and_then(|o| o.get("error")) {
        anyhow::bail!("{}", error.as_str().unwrap_or("the daemon failed"));
    }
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
    let c = match target {
        Some(target) => match pick(&list, target) {
            Ok(c) => c.clone(),
            Err(e) => {
                eprintln!("denrei: {e}");
                return Ok(Err(ExitCode::FAILURE));
            }
        },
        None => {
            // Numbers mean something only for the list printed now.
            let numbered = prompts.terminal && !list.is_empty();
            print!("{}", render(&list, home.as_deref(), numbered));
            if !numbered {
                return Ok(Err(ExitCode::SUCCESS));
            }
            match (prompts.choose)(&list)? {
                Some(i) if i < list.len() => list[i].clone(),
                _ => return Ok(Err(ExitCode::SUCCESS)),
            }
        }
    };
    let Some(want) = c.args() else {
        anyhow::bail!(
            "denrei doesn't know how to open a conversation of {}",
            c.agent
        );
    };
    // Found before anything is let go of.
    let Some(program) = agent_program(&c) else {
        eprintln!(
            "denrei: {} isn't found: set launch.{} in denrei's config, or put it on PATH",
            c.agent, c.agent
        );
        return Ok(Err(ExitCode::FAILURE));
    };
    let mut turn: Option<i64> = None;
    let mut background: Vec<String> = Vec::new();
    let mut asked: Option<i64> = None;
    // `--interrupt` stops the turn found; one that started meanwhile is asked about again,
    // a few times at most.
    for _ in 0..4 {
        let (output, message) = request(
            "resume.release",
            json!({"session": c.session, "interrupt_turn": turn, "interrupt_background": background}),
            RELEASE_TIMEOUT,
        )?;
        let output = output.unwrap_or_default();
        if output.get("error").is_some() {
            eprintln!("denrei: {}", printable(&message.unwrap_or_default()));
            return Ok(Err(ExitCode::FAILURE));
        }
        let r: Release = serde_json::from_value(output)
            .map_err(|e| anyhow::anyhow!("bad reply from the daemon: {e}"))?;
        if r.session != c.session || r.agent != c.agent {
            anyhow::bail!("the daemon answered for another conversation");
        }
        match r.state.as_str() {
            "free" => {
                if r.args != want || !Path::new(&r.cwd).is_absolute() {
                    anyhow::bail!(
                        "the daemon's command for the conversation isn't what denrei runs"
                    );
                }
                let opening = Opening {
                    program,
                    args: want,
                    cwd: r.cwd,
                    env: r.env,
                };
                return Ok(Ok((c, opening)));
            }
            "busy" => {
                let Some(now) = r.turn else {
                    anyhow::bail!("the daemon didn't say which turn runs");
                };
                if asked.is_some() {
                    eprintln!("Something else has started meanwhile.");
                }
                let running = r.running();
                let stop = if interrupt {
                    true
                } else if prompts.terminal {
                    (prompts.interrupt)(&c, &running)?
                } else {
                    false
                };
                if !stop {
                    eprintln!(
                        "denrei: {running} Run `denrei resume {} --interrupt` to stop it and open \
                         the conversation here, or try again once it ends.",
                        short_ids(std::slice::from_ref(&c))[0]
                    );
                    return Ok(Err(ExitCode::FAILURE));
                }
                asked = Some(now);
                turn = Some(now);
                background = r.background_ids;
            }
            state => {
                eprintln!("denrei: {}", refusal(state, r.message.as_deref()));
                return Ok(Err(ExitCode::FAILURE));
            }
        }
    }
    eprintln!("denrei: new turns keep starting on the device; try again once they end.");
    Ok(Err(ExitCode::FAILURE))
}

/// Why a conversation in state `state` isn't opened.
fn refusal(state: &str, message: Option<&str>) -> String {
    match state {
        "releasing" => "the conversation is still being handed over; try again in a moment.".into(),
        "superseded" => {
            "a device took the conversation up again meanwhile; try again once it is idle.".into()
        }
        "mac" => "this conversation is in use at this Mac already, in a terminal or an app; \
                  continue it there. Opening it a second time would fork it."
            .into(),
        _ => printable(message.unwrap_or(state)),
    }
}

/// The agent's command, as an absolute path: the daemon's, else the first on `PATH`.
fn agent_program(c: &Conversation) -> Option<PathBuf> {
    if let Some(p) = c.program.as_deref().map(PathBuf::from)
        && p.is_absolute()
    {
        return Some(p);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(&c.agent))
        .find(|p| {
            std::fs::metadata(p).is_ok_and(|m| {
                use std::os::unix::fs::PermissionsExt;
                m.is_file() && m.permissions().mode() & 0o111 != 0
            })
        })
}

/// Asks which conversation of the list to open, by its number.
pub fn choose(list: &[Conversation]) -> anyhow::Result<Option<usize>> {
    print!("\nOpen which one here? Its number, or Enter for none: ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    let answer = answer.trim();
    if answer.is_empty() {
        return Ok(None);
    }
    match answer.parse::<usize>() {
        Ok(n) if (1..=list.len()).contains(&n) => Ok(Some(n - 1)),
        _ => anyhow::bail!("there is no conversation {answer} in the list"),
    }
}

impl Release {
    /// What opening the conversation here would stop, as a sentence or two.
    fn running(&self) -> String {
        let mut says = Vec::new();
        // (a daemon that doesn't say which has a turn)
        if self.turn_runs || self.background.is_empty() {
            says.push("A turn is running from a device (or waits for an approval).".to_owned());
        }
        if !self.background.is_empty() {
            says.push(format!(
                "This runs in the background: {}.",
                printable(&self.background.join(", "))
            ));
        }
        says.join(" ")
    }
}

/// Asks whether to stop what runs in the conversation.
pub fn ask_interrupt(c: &Conversation, running: &str) -> anyhow::Result<bool> {
    print!(
        "\"{}\", from {}: {running}\nStop it and open the conversation here? [y/N] ",
        c.name(),
        c.device_name()
    );
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
}

/// Whether `denrei resume` can ask the user.
pub fn in_terminal() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// Runs the agent's command in place of denrei, in the conversation's directory, with the
/// agent's directory the daemon uses.
pub fn open(c: &Conversation, o: &Opening) -> anyhow::Result<ExitCode> {
    use std::os::unix::process::CommandExt;
    eprintln!(
        "Opening \"{}\" in {}: {} {}",
        c.name(),
        printable(&o.cwd),
        c.agent,
        printable(&o.args.join(" "))
    );
    let mut cmd = std::process::Command::new(&o.program);
    cmd.args(&o.args).current_dir(&o.cwd);
    for (var, value) in &o.env {
        match value {
            Some(v) => cmd.env(var, v),
            None => cmd.env_remove(var),
        };
    }
    let err = cmd.exec();
    anyhow::bail!("cannot run {} in {}: {err}", o.program.display(), o.cwd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn conv(n: u32, agent: &str, held: &str, busy: bool) -> Conversation {
        Conversation {
            session: format!("{agent}:id-{n}"),
            agent: agent.into(),
            id: format!("id-{n}-0000"),
            title: Some(format!("task {n}")),
            cwd: format!("/Users/me/src/p{n}"),
            device: "iPhone".into(),
            held: held.into(),
            mac: None,
            busy,
            handoff: false,
            empty: false,
            program: Some("/bin/echo".into()),
        }
    }

    #[test]
    fn a_target_is_a_session_id_an_id_or_a_prefix_of_one() {
        let list = [
            conv(1, "claude", "released", false),
            conv(2, "codex", "shared", false),
        ];
        assert_eq!(pick(&list, "codex:id-2").unwrap().id, "id-2-0000");
        assert_eq!(pick(&list, " id-1-0000 ").unwrap().id, "id-1-0000");
        assert_eq!(pick(&list, "id-1").unwrap().id, "id-1-0000");
        assert!(pick(&list, "id-").is_err());
        assert!(pick(&list, "id-1-0").is_ok());
        let mut twins = list.clone();
        twins[0].id = "abcd-1".into();
        twins[1].id = "abcd-2".into();
        assert!(pick(&twins, "abcd").unwrap_err().contains("more than one"));
        // Numbers are for the choice made in the same run only.
        assert!(pick(&list, "1").is_err());
        assert!(pick(&list, "nope").is_err());
        assert!(pick(&[], "id-1").is_err());
    }

    #[test]
    fn short_ids_are_unambiguous() {
        let mut a = conv(1, "claude", "daemon", false);
        let mut b = conv(2, "claude", "daemon", false);
        a.id = "b3372839-aaaa".into();
        b.id = "b3372839-abbb".into();
        let c = conv(3, "codex", "shared", false);
        assert_eq!(
            short_ids(&[a, b, c]),
            ["b3372839-aa", "b3372839-ab", "id-3-000"]
        );
    }

    #[test]
    fn the_list_says_where_each_is() {
        let mut untitled = conv(3, "claude", "mac", false);
        untitled.title = None;
        let list = [
            conv(1, "claude", "daemon", true),
            conv(2, "codex", "shared", false),
            untitled,
        ];
        let text = render(&list, Some("/Users/me/"), false);
        assert!(text.contains(
            "  task 1\n     Claude Code · running a turn on iPhone · ~/src/p1 · id-1-000\n"
        ));
        assert!(
            text.contains("  task 2\n     Codex · opens here at any time · ~/src/p2 · id-2-000\n")
        );
        assert!(text.contains(
            "  p3\n     Claude Code · open in a terminal at this Mac · ~/src/p3 · id-3-000\n"
        ));
        assert!(text.ends_with("`denrei resume <id>`.\n"));
        let mut new = conv(4, "claude", "daemon", false);
        new.empty = true;
        assert_eq!(new.place(), "waits for its first prompt on iPhone");
        new.busy = true;
        assert_eq!(new.place(), "running a turn on iPhone");
        assert!(render(&list, None, true).contains("  1  task 1\n"));
        assert!(render(&[], None, false).starts_with("No conversations"));
        assert_eq!(tilde("/Users/meme/x", Some("/Users/me")), "/Users/meme/x");
    }

    /// A daemon that answers `resume.list` with `list` and each `resume.release` with the next
    /// of `releases`; what was asked is kept.
    struct Fake {
        list: Value,
        releases: RefCell<Vec<Value>>,
        asked: RefCell<Vec<Value>>,
    }

    impl Fake {
        fn request(&self, cmd: &str, args: Value) -> (Option<Value>, Option<String>) {
            if cmd == "resume.list" {
                return (Some(self.list.clone()), None);
            }
            self.asked.borrow_mut().push(args);
            (Some(self.releases.borrow_mut().remove(0)), None)
        }
    }

    fn fake(releases: Vec<Value>) -> Fake {
        Fake {
            list: json!({"conversations": [{"session": "claude:u", "agent": "claude", "id": "u",
                "cwd": "/w", "held": "daemon", "busy": true, "program": "/bin/claude"}]}),
            releases: RefCell::new(releases),
            asked: RefCell::new(vec![]),
        }
    }

    fn busy(turn: i64) -> Value {
        json!({"session": "claude:u", "agent": "claude", "state": "busy", "cwd": "/w", "turn": turn})
    }

    fn free() -> Value {
        json!({"session": "claude:u", "agent": "claude", "state": "free", "cwd": "/w",
            "args": ["--resume", "u"], "env": {"CLAUDE_CONFIG_DIR": null}})
    }

    fn go(f: &Fake, interrupt: bool, yes: bool) -> Result<(Conversation, Opening), ExitCode> {
        let prompts = Prompts {
            choose: &|_| Ok(None),
            interrupt: &|_, _| Ok(yes),
            terminal: true,
        };
        run(
            Some("claude:u"),
            interrupt,
            &|cmd, args, _| Ok(f.request(cmd, args)),
            &prompts,
        )
        .unwrap()
    }

    #[test]
    fn a_turn_is_stopped_only_as_the_one_the_user_was_asked_about() {
        // No: nothing is interrupted.
        let f = fake(vec![busy(4)]);
        assert_eq!(go(&f, false, false), Err(ExitCode::FAILURE));
        assert_eq!(
            *f.asked.borrow(),
            [json!({"session": "claude:u", "interrupt_turn": null, "interrupt_background": []})]
        );
        // Yes: the interrupt names the turn; a new one meanwhile is asked about again.
        let f = fake(vec![busy(4), busy(5), free()]);
        let (_, o) = go(&f, false, true).unwrap();
        let turns: Vec<Value> = f
            .asked
            .borrow()
            .iter()
            .map(|a| a["interrupt_turn"].clone())
            .collect();
        assert_eq!(turns, [json!(null), json!(4), json!(5)]);
        assert_eq!(o.program, PathBuf::from("/bin/claude"));
        assert_eq!(o.args, ["--resume", "u"]);
        assert_eq!(o.env["CLAUDE_CONFIG_DIR"], None);
        // `--interrupt` without asking.
        let f = fake(vec![busy(7), free()]);
        assert!(go(&f, true, false).is_ok());
    }

    #[test]
    fn an_answer_for_another_command_is_refused() {
        let mut other = free();
        other["args"] = json!(["--resume", "v"]);
        assert!(
            run(
                Some("u"),
                false,
                &|cmd, args, _| Ok(fake(vec![other.clone()]).request(cmd, args)),
                &Prompts {
                    choose: &|_| Ok(None),
                    interrupt: &|_, _| Ok(false),
                    terminal: false
                },
            )
            .is_err()
        );
        let f = fake(vec![
            json!({"session": "claude:u", "agent": "claude", "state": "superseded",
            "cwd": "/w"}),
        ]);
        assert_eq!(go(&f, false, false), Err(ExitCode::FAILURE));
    }
}
