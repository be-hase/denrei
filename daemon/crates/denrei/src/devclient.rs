//! `denrei dev-client`: a terminal client that speaks the application protocol over the local
//! socket, standing in for the phone during development.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, bail};
use denrei_daemon::control::{Lines, LocalRequest, write_json};
use denrei_daemon::paths::Paths;
use denrei_daemon::util::now_ms;
use denrei_proto::{
    AppInfo, AttachmentRef, ClientMessage, Command, CommandOp, CommandResult, Decision, Event,
    EventBody, Hello, Resume, ServerMessage, SessionSummary,
};
use tokio::io::AsyncBufReadExt;
use tokio::net::UnixStream;
use tokio::net::unix::OwnedWriteHalf;

pub struct Options {
    pub history: i64,
    pub raw: bool,
    /// Connect over the local path, to this address, as the paired dev device instead of
    /// the control socket.
    pub device: Option<std::net::SocketAddr>,
}

/// The connection to the daemon: its control socket, or a channel over the local path.
enum Conn {
    Local(Lines, OwnedWriteHalf),
    Device(Box<crate::devdevice::DeviceConn>),
}

impl Conn {
    async fn send(&mut self, msg: &ClientMessage) -> anyhow::Result<()> {
        match self {
            Conn::Local(_, wr) => Ok(write_json(wr, msg).await?),
            Conn::Device(r) => r.send(msg).await,
        }
    }

    /// Cancel-safe.
    async fn next(&mut self) -> anyhow::Result<Option<String>> {
        match self {
            Conn::Local(lines, _) => Ok(lines.next().await?),
            Conn::Device(r) => r.next().await,
        }
    }
}

const HELP: &str = "\
commands:
  /ls                 list sessions
  /use <n|id>         select a session (number from /ls, or a prefix of its id)
  <text>              send an instruction to the selected session
  /allow              allow the latest approval request
  /allow-session      allow it for the rest of the session
  /deny [reason]      deny it
  /stop               stop the current turn
  /unqueue <id>       cancel an instruction that waits in the queue
  /off                turn rc off for the selected session (as older apps' Disconnect)
  /close              take the selected session, rc off and idle, off the list (closed)
  /release [interrupt]
  /take [interrupt|idle|cancel]
                      go on with the selected conversation, closing the terminal at the Mac
                      that has it: now, stopping what runs there, or once it is idle there
                      have the daemon let go of the selected Claude conversation it runs,
                      after the turn (or now, interrupting it), to go on at the Mac
  /rename <label>     set the session's label
  /candidates <claude|codex> [query]
                      list directories a session can be launched in
  /defaults <claude|codex> [path]
                      what the agent runs with (there) when nothing is chosen
  /models <claude|codex>
                      list the models the agent's catalog offers, with their effort levels
  /launch <claude|codex> <n|path> [-w] [model=..] [effort=..] [mode=..] [prompt]
                      launch a session there (n from /candidates; -w: in a worktree)
  /history <claude|codex> <n|path> [cursor]
                      list the agent's past conversations there (n from /candidates)
  /resume <claude|codex> <n|path> <n|id> [copy=yes] [read=yes] [take=now|interrupt|idle] [model=..]
          [effort=..] [mode=..] [prompt]
                      launch a session that continues a past conversation (n from /history;
                      take: closing the terminal at the Mac that has it, as /take; copy:
                      Codex, going on in a copy of it)
  /settings [model=..] [effort=..] [mode=..]
                      change the selected launched session's settings (left out: default)
  /commands           list the selected session's slash commands, and how each runs
  /run <name> [args]  send slash command <name> for the agent to run (run: agent)
  /cmd <name> [args]  run built-in <name> the daemon carries out (run: daemon)
  /side <text>        ask beside the conversation, in the selected session's side chat
  /side-cancel        give the side question on its way up
  /side-clear         forget the side chat; the next /side starts another
  /tasks              list what runs in the background of the selected session, and what did
  /output <id>        the end of what a background task wrote
  /log <id>           the end of what a subagent was told, did and said
  /stop-task <id|all> [mac]
                      end one, or all that are the session's (mac: also one that may be the Mac's)
  /cancel <id>        cancel a schedule
  /launches           list launches
  /end [launch id]    end the selected launched session, or a launch
  /attach <file>      upload a JPEG or PNG; it goes with the next instruction or launch
  /send               send the uploaded images without text
  /discard <id>       discard an uploaded image not sent yet
  /image <id> <file>  save an image (an attachment or one the agent read) to a file
  /file <n> <file> [asset]
                      save file n that a reply names (or one its page needs) to a file
  /vocab              words of the selected session's project, for speech recognition
  /unpaired           unpair this device from the host; the Mac forgets it
  /help, /quit
as a paired device (--device):
  /open <sealed>      open something the host sealed to this device, such as a relay reply
  /notify <gateway key> [answer] [done]
                      take notifications of these kinds, or none
  /opened <message>   open what a notification says
  /drop               close the connection without a word, as a broken one; the channel is kept
  /resume             resume the channel on a new connection, without a handshake";

struct State {
    sessions: BTreeMap<String, SessionSummary>,
    current: Option<String>,
    /// Open approval per session.
    approvals: HashMap<String, i64>,
    /// The last candidates listed, and launches by id.
    candidates: Vec<String>,
    /// The agent the candidates were asked for.
    candidates_of: Option<denrei_proto::Agent>,
    /// The ids of the last past conversations listed.
    conversations: Vec<String>,
    /// What names the terminal at the Mac that has one of them.
    holds: HashMap<String, String>,
    launches: BTreeMap<String, denrei_proto::LaunchInfo>,
    /// The side chat of each session `/side` was used in.
    sides: HashMap<String, String>,
    /// The question asked last in each side chat.
    side_asked: HashMap<String, String>,
    /// Uploads that go with the next instruction or launch.
    staged: Vec<String>,
    /// The files the replies named: the session, the event and the path.
    files: Vec<(String, i64, String)>,
    raw: bool,
    /// The paired device's identity, over the local path.
    device: Option<Box<crate::devdevice::Identity>>,
}

impl State {
    fn short(&self, sid: &str) -> String {
        let s = self.sessions.get(sid);
        match s.and_then(|s| s.label.clone()) {
            Some(label) => label,
            None => {
                let (agent, id) = sid.split_once(':').unwrap_or(("", sid));
                format!("{agent}:{}", id.chars().take(8).collect::<String>())
            }
        }
    }

    fn list(&self) {
        if self.sessions.is_empty() {
            println!("(no sessions; start one with /launch)");
        }
        for (i, s) in self.sessions.values().enumerate() {
            let mark = if self.current.as_deref() == Some(&s.id) {
                "*"
            } else {
                " "
            };
            let held = s
                .launch
                .as_ref()
                .and_then(|l| l.held.as_deref())
                .map(|h| format!(" held={h}"))
                .unwrap_or_default();
            println!(
                "{mark}{:>2}. {} [{}] rc={} turn={:?} queue={} synced={}{held} {}",
                i + 1,
                self.short(&s.id),
                s.agent.as_str(),
                if s.rc { "on" } else { "off" },
                s.turn,
                s.queue,
                s.synced,
                s.cwd
            );
        }
    }

    fn select(&mut self, arg: &str) {
        let by_number = arg
            .parse::<usize>()
            .ok()
            .and_then(|n| self.sessions.values().nth(n.wrapping_sub(1)));
        let found = by_number
            .or_else(|| {
                self.sessions.values().find(|s| {
                    s.id.starts_with(arg)
                        || s.id
                            .split_once(':')
                            .is_some_and(|(_, id)| id.starts_with(arg))
                        || s.label.as_deref() == Some(arg)
                })
            })
            .map(|s| s.id.clone());
        match found {
            Some(id) => {
                println!("using {}", self.short(&id));
                self.current = Some(id);
            }
            None => println!("no such session"),
        }
    }

    /// Picks the session automatically when exactly one is connected.
    fn auto_select(&mut self) {
        if self
            .current
            .as_ref()
            .is_some_and(|c| self.sessions.get(c).is_some_and(|s| s.rc))
        {
            return;
        }
        let on: Vec<&SessionSummary> = self.sessions.values().filter(|s| s.rc).collect();
        if on.len() == 1 {
            let id = on[0].id.clone();
            if self.current.as_ref() != Some(&id) {
                println!("using {}", self.short(&id));
                self.current = Some(id);
            }
        }
    }

    fn show(&mut self, ev: &Event) {
        if self.raw {
            println!("{}", serde_json::to_string(ev).unwrap_or_default());
        }
        let who = if ev.s.is_empty() {
            "host".to_owned()
        } else {
            self.short(&ev.s)
        };
        let p = |text: String| {
            if !self.raw {
                println!("[{who}] {text}");
            }
        };
        match &ev.body {
            EventBody::SessionUpdated(s) => {
                let shown = |l: Option<&denrei_proto::LaunchRef>| {
                    l.map(|l| {
                        (
                            settings_text(&l.settings),
                            l.restarting
                                .then(|| l.restart_reason.clone().unwrap_or_default()),
                        )
                    })
                };
                let before = self
                    .sessions
                    .get(&s.id)
                    .and_then(|o| shown(o.launch.as_ref()));
                if let Some((text, restarting)) = shown(s.launch.as_ref())
                    && before.as_ref() != Some(&(text.clone(), restarting.clone()))
                {
                    p(format!(
                        "settings: {text}{}",
                        match restarting {
                            Some(why) if !why.is_empty() => format!(" (restarting: {why})"),
                            Some(_) => " (restarting)".to_owned(),
                            None => String::new(),
                        }
                    ));
                }
                // The model that replies, and what else it runs with, as it changes.
                let model = |s: &denrei_proto::SessionSummary| {
                    let l = s.launch.as_ref()?;
                    let of = [&l.model, &l.effort, &l.mode];
                    let said: Vec<&str> = of.into_iter().flatten().map(String::as_str).collect();
                    (!said.is_empty()).then(|| said.join(" "))
                };
                if let Some(now) = model(s)
                    && self.sessions.get(&s.id).and_then(model).as_ref() != Some(&now)
                {
                    p(format!("model: {now}"));
                }
                // Where a Claude Code conversation the daemon runs is, as it changes.
                let held = |l: Option<&denrei_proto::LaunchRef>| {
                    let l = l?;
                    Some(match &l.mac {
                        // A Codex thread another Codex has: it is held by nobody here.
                        Some(m) => {
                            let held = l.held.as_deref().unwrap_or("elsewhere");
                            let scheduled = if m.scheduled { ", scheduled" } else { "" };
                            format!("{held} ({}, {}{scheduled})", m.place, m.state)
                        }
                        None if l.archived => "archived".into(),
                        None => l.held.clone()?,
                    })
                };
                let was = self
                    .sessions
                    .get(&s.id)
                    .and_then(|o| held(o.launch.as_ref()));
                if let Some(now) = held(s.launch.as_ref())
                    && was.as_ref() != Some(&now)
                {
                    p(format!("held: {now}"));
                }
                self.sessions.insert(s.id.clone(), s.clone());
                self.auto_select();
            }
            EventBody::SessionConnected {
                last_prompt,
                last_reply,
                ..
            } => {
                p("● connected".into());
                if let Some(t) = last_prompt {
                    p(format!("  last prompt: {}", first_lines(t, 3)));
                }
                if let Some(t) = last_reply {
                    p(format!("  last reply: {}", first_lines(t, 5)));
                }
            }
            EventBody::SessionDisconnected { reason, .. } => p(format!("○ disconnected: {reason}")),
            EventBody::MessageUser {
                origin,
                text,
                attachments,
                command,
                ..
            } => {
                let mut line = format!("you ({origin:?}): {}", first_lines(text, 10));
                if let Some(c) = command {
                    line.push_str(&format!(" [command {}]", c.name));
                }
                for a in attachments {
                    line.push_str(&format!("\n  {}", image_line(a)));
                }
                p(line)
            }
            EventBody::MessageAssistant {
                is_final,
                markdown,
                files,
            } => {
                let mut line = format!("{} {}", if *is_final { "◆" } else { "·" }, markdown);
                for f in files {
                    self.files.push((ev.s.clone(), ev.seq, f.path.clone()));
                    let n = self.files.len();
                    line.push_str(&format!(
                        "\n  file {n}: {} ({}, {} bytes)",
                        f.path, f.mime, f.bytes
                    ));
                }
                p(line);
            }
            EventBody::ToolStarted {
                summary,
                diff,
                subagent,
                ..
            } => {
                p(format!(
                    "{}→ {summary}",
                    if *subagent { "  (subagent) " } else { "" }
                ));
                if let Some(d) = diff {
                    p(indent(&first_lines(d, 30)));
                }
            }
            EventBody::ToolFinished {
                ok, excerpt, image, ..
            } => {
                let mark = if *ok { "✓" } else { "✗" };
                match excerpt {
                    Some(x) => p(format!("  {mark}\n{}", indent(&first_lines(x, 8)))),
                    None => p(format!("  {mark}")),
                }
                if let Some(a) = image {
                    p(format!("  {}", image_line(a)));
                }
            }
            EventBody::ApprovalRequested {
                n,
                summary,
                input,
                diff,
                cwd,
                options,
                displayable,
                ..
            } => {
                self.approvals.insert(ev.s.clone(), *n);
                let mut text = format!("⚠ approval #{n}: {summary}");
                if let Some(c) = cwd {
                    text.push_str(&format!("\n  in {c}"));
                }
                // Show everything being approved, not a summary of it.
                if *displayable {
                    let full = serde_json::to_string_pretty(input).unwrap_or_default();
                    text.push_str(&format!("\n{}", indent(&full)));
                }
                if let Some(d) = diff {
                    text.push_str(&format!("\n{}", indent(d)));
                }
                if !displayable {
                    text.push_str("\n  (input too large to show; answer at the PC)");
                }
                let opts: Vec<String> = options
                    .iter()
                    .map(|o| match o {
                        Decision::Allow => "/allow",
                        Decision::AllowSession => "/allow-session",
                        Decision::Deny => "/deny",
                    })
                    .map(str::to_owned)
                    .collect();
                text.push_str(&format!("\n  answer with {}", opts.join(", ")));
                p(text);
            }
            EventBody::ApprovalResolved { n, decision, by } => {
                if self.approvals.get(&ev.s) == Some(n) {
                    self.approvals.remove(&ev.s);
                }
                p(format!(
                    "  approval #{n}: {decision:?}{}",
                    by.as_deref()
                        .map(|b| format!(" by {b}"))
                        .unwrap_or_default()
                ));
            }
            EventBody::TurnUpdated { state, origin, .. } => {
                p(format!("  turn: {state:?} ({origin:?})"))
            }
            EventBody::PromptState {
                command_id,
                state,
                reason,
                position,
                text: said,
                ..
            } => {
                let mut text = format!("  instruction: {state:?}");
                if let Some(pos) = position {
                    text.push_str(&format!(" (#{pos} in queue, {command_id})"));
                }
                if let Some(r) = reason {
                    text.push_str(&format!(": {r}"));
                }
                if let Some(said) = said {
                    text.push_str(&format!(" \u{201c}{said}\u{201d}"));
                }
                p(text);
            }
            EventBody::Notice { level, text, .. } => p(format!("! {level:?}: {text}")),
            EventBody::SideUpdated {
                side,
                command_id,
                state,
                question,
                answer,
                reason,
                ..
            } => {
                if *state == denrei_proto::SideState::Asking {
                    self.side_asked.insert(side.clone(), command_id.clone());
                }
                let text = question.as_ref().or(answer.as_ref()).or(reason.as_ref());
                let text = text.map(|t| format!(": {t}")).unwrap_or_default();
                p(format!("side {state:?}{text}"));
            }
            EventBody::CommandOutput {
                name,
                args,
                text,
                format,
                ..
            } => {
                let args = args.as_deref().map(|a| format!(" {a}")).unwrap_or_default();
                let format = format
                    .as_deref()
                    .map(|f| format!(" ({f})"))
                    .unwrap_or_default();
                p(format!(
                    "/{name}{args}{format}:\n{}",
                    indent(&first_lines(text, 40))
                ))
            }
            EventBody::Omitted { original } => p(format!("({original} too large to show)")),
            EventBody::LaunchUpdated(l) => {
                self.launches.insert(l.launch.clone(), l.clone());
                p(launch_line(l));
            }
        }
    }
}

fn image_line(a: &AttachmentRef) -> String {
    format!(
        "image {} ({}, {}x{}, {} bytes); /image {} <file> saves it",
        a.id, a.mime, a.width, a.height, a.bytes, a.id
    )
}

fn launch_line(l: &denrei_proto::LaunchInfo) -> String {
    let mut text = format!(
        "launch {} ({}) {}: {}{}",
        l.launch,
        l.agent.as_str(),
        l.state.as_str(),
        l.path,
        if l.worktree { " [worktree]" } else { "" }
    );
    if let Some(s) = &l.session {
        text.push_str(&format!(" → {s}"));
    }
    if let Some(r) = &l.reason {
        text.push_str(&format!(" ({r})"));
    }
    if let Some(h) = &l.attach_hint {
        text.push_str(&format!("; at the PC: {h}"));
    }
    if !l.settings.is_default() {
        text.push_str(&format!("; settings: {}", settings_text(&l.settings)));
    }
    text
}

/// `model=.. effort=.. mode=..`, or `default`.
fn settings_text(s: &denrei_proto::LaunchSettings) -> String {
    let parts: Vec<String> = [
        ("model", &s.model),
        ("effort", &s.effort),
        ("mode", &s.mode),
    ]
    .iter()
    .filter_map(|(k, v)| v.as_ref().map(|v| format!("{k}={v}")))
    .collect();
    if parts.is_empty() {
        "default".into()
    } else {
        parts.join(" ")
    }
}

/// The `model=`, `effort=` and `mode=` words at the start of `text`, and the rest.
fn take_settings(mut text: &str) -> (denrei_proto::LaunchSettings, &str) {
    let mut s = denrei_proto::LaunchSettings::default();
    loop {
        let (word, rest) = text.split_once(' ').unwrap_or((text, ""));
        let slot = match word.split_once('=') {
            Some(("model", v)) => (&mut s.model, v),
            Some(("effort", v)) => (&mut s.effort, v),
            Some(("mode", v)) => (&mut s.mode, v),
            _ => return (s, text),
        };
        *slot.0 = Some(slot.1.to_owned());
        text = rest.trim_start();
    }
}

fn first_lines(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().collect();
    if lines.len() <= n {
        return s.to_owned();
    }
    format!(
        "{}\n… ({} more lines)",
        lines[..n].join("\n"),
        lines.len() - n
    )
}

fn indent(s: &str) -> String {
    s.lines()
        .map(|l| format!("    {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The connection, and the device's identity when it connects as the paired device.
async fn connect(
    paths: &Paths,
    device: Option<std::net::SocketAddr>,
) -> anyhow::Result<(Conn, Option<Box<crate::devdevice::Identity>>)> {
    if let Some(addr) = device {
        let (conn, id) = crate::devdevice::connect(&paths.data, addr).await?;
        println!(
            "connected to {} over the local path as {}",
            id.host_name, id.name
        );
        return Ok((Conn::Device(Box::new(conn)), Some(Box::new(id))));
    }
    let stream = UnixStream::connect(&paths.socket).await.with_context(|| {
        format!(
            "cannot connect to the Denrei daemon at {} (is `denrei daemon` running?)",
            paths.socket.display()
        )
    })?;
    if denrei_daemon::control::peer_uid(&stream) != Some(denrei_daemon::control::my_uid()) {
        anyhow::bail!("{} is served by another user", paths.socket.display());
    }
    let (rd, mut wr) = stream.into_split();
    write_json(
        &mut wr,
        &LocalRequest::Client {
            device: Some("dev-client".into()),
        },
    )
    .await?;
    Ok((Conn::Local(Lines::new(rd), wr), None))
}

async fn hello(conn: &mut Conn, history: i64) -> anyhow::Result<denrei_proto::Welcome> {
    let hello = Hello {
        app: AppInfo {
            version: env!("CARGO_PKG_VERSION").into(),
            build: None,
        },
        clock: now_ms(),
        resume: Resume::default(),
        want: denrei_proto::Want { history },
        rev: Some(denrei_proto::REVISION),
        min_rev: Some(denrei_proto::MIN_REVISION),
    };
    conn.send(&ClientMessage::Hello(hello)).await?;
    let line = conn
        .next()
        .await?
        .context("the daemon closed the connection")?;
    match serde_json::from_str::<ServerMessage>(&line)? {
        ServerMessage::Welcome(w) => Ok(w),
        // Removed at the Mac: acknowledged, and nothing more to do here.
        ServerMessage::Unpaired { enrollment } => {
            let _ = conn.send(&ClientMessage::UnpairedAck { enrollment }).await;
            println!(
                "{}",
                serde_json::json!({"t": "unpaired", "enrollment": enrollment})
            );
            bail!("the Mac removed this device (enrollment {enrollment})")
        }
        // Not served: this build and the daemon don't share a revision.
        ServerMessage::Refused(r) => bail!("the daemon refused: {}", r.message),
        other => bail!("expected welcome, got {other:?}"),
    }
}

pub async fn run(opts: Options) -> anyhow::Result<()> {
    let paths = Paths::from_env();
    let (mut conn, mut device) = connect(&paths, opts.device).await?;
    let welcome = hello(&mut conn, opts.history).await?;
    if let Some(id) = &mut device {
        id.learn_welcome(
            &paths.data,
            welcome.host.enrollment,
            welcome.host.grant.as_ref(),
        )?;
    }
    let mut st = State {
        sessions: welcome
            .sessions
            .iter()
            .map(|s| (s.id.clone(), s.clone()))
            .collect(),
        current: None,
        approvals: HashMap::new(),
        candidates: Vec::new(),
        candidates_of: None,
        conversations: Vec::new(),
        holds: HashMap::new(),
        launches: welcome
            .launches
            .iter()
            .map(|l| (l.launch.clone(), l.clone()))
            .collect(),
        sides: HashMap::new(),
        side_asked: HashMap::new(),
        staged: Vec::new(),
        files: Vec::new(),
        raw: opts.raw,
        device,
    };
    println!(
        "connected to {} (denrei {}). /help for commands.",
        welcome.host.name, welcome.host.version
    );
    st.list();
    st.auto_select();

    let mut stdin = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    loop {
        tokio::select! {
            line = conn.next() => {
                let Some(line) = line? else {
                    if matches!(conn, Conn::Device(_)) {
                        // The channel stays, for /resume.
                        println!("the connection closed");
                        continue;
                    }
                    println!("the daemon closed the connection");
                    return Ok(());
                };
                handle_line(&mut st, &line);
            }
            input = stdin.next_line() => {
                let Some(input) = input? else { return Ok(()) };
                let input = input.trim();
                if input.is_empty() {
                    continue;
                }
                if let (Conn::Device(d), Some(addr)) = (&mut conn, opts.device)
                    && matches!(input, "/drop" | "/resume")
                {
                    if input == "/drop" {
                        d.drop_transport();
                        println!("{}", serde_json::json!({"dropped": true}));
                        continue;
                    }
                    let resumed = match crate::devdevice::Pipe::tcp(addr).await {
                        Ok(pipe) => d.resume(pipe).await,
                        Err(e) => Err(e),
                    };
                    match resumed {
                        Ok(next) => println!(
                            "{}",
                            serde_json::json!({"resumed": d.transport(), "next_h": next})
                        ),
                        Err(e) => println!("resuming failed: {e:#}"),
                    }
                    continue;
                }
                let Some(op) = parse_input(&mut st, input) else { continue };
                match op {
                    Op::Quit => return Ok(()),
                    Op::Unpair => conn.send(&ClientMessage::Unpaired {}).await?,
                    Op::Cmd(op) => {
                        let sent = conn.send(&ClientMessage::Cmd(command(op))).await;
                        match sent {
                            // A full send window leaves the channel as it is.
                            Err(e) if matches!(conn, Conn::Device(_)) => {
                                println!("  sending failed: {e:#}");
                            }
                            r => r?,
                        }
                    }
                    Op::Attach(file) => match upload(&mut conn, &mut st, &file).await {
                        Ok(a) => {
                            println!("  attached {}; it goes with the next instruction or launch", image_line(&a));
                            if !st.staged.contains(&a.id) {
                                st.staged.push(a.id);
                            }
                        }
                        Err(e) => println!("  upload failed: {e:#}"),
                    },
                    Op::Image(id, file) => match download(&mut conn, &mut st, &id, &file).await {
                        Ok((mime, bytes)) => {
                            println!("  saved {} ({mime}, {bytes} bytes, checksum ok)", file.display());
                        }
                        Err(e) => println!("  fetching {id} failed: {e:#}"),
                    },
                    Op::File(named, asset, file) => {
                        match fetch(&mut conn, &mut st, named, asset, &file).await {
                            Ok((mime, bytes)) => {
                                println!("  saved {} ({mime}, {bytes} bytes)", file.display());
                            }
                            Err(e) => println!("  fetching the file failed: {e:#}"),
                        }
                    }
                }
            }
        }
    }
}

fn command(op: CommandOp) -> Command {
    Command {
        id: Some(uuid::Uuid::now_v7().to_string()),
        command_id: uuid::Uuid::now_v7().to_string(),
        sent_at: now_ms(),
        op,
    }
}

/// Handles a line from the daemon: shows an event or a result.
fn handle_line(st: &mut State, line: &str) {
    match serde_json::from_str::<ServerMessage>(line) {
        Ok(ServerMessage::Event(ev)) => st.show(&ev),
        Ok(ServerMessage::Result(r)) => {
            if st.raw {
                println!("{}", serde_json::to_string(&r).unwrap_or_default());
            } else if r.ok {
                if let Some(m) = r.message {
                    println!("  ok: {m}");
                }
                show_data(st, r.data.as_ref());
            } else {
                println!(
                    "  error ({}): {}",
                    r.code.unwrap_or_default(),
                    r.message.unwrap_or_default()
                );
            }
        }
        Ok(ServerMessage::Welcome(_)) | Ok(ServerMessage::CaughtUp) => {}
        Ok(ServerMessage::Host(_)) => println!("(the host's details changed)"),
        Ok(ServerMessage::SidePartial(p)) => println!("(side so far: {})", p.text),
        Ok(ServerMessage::UnpairedAck { enrollment }) => {
            println!(
                "{}",
                serde_json::json!({"t": "unpaired.ack", "enrollment": enrollment})
            );
        }
        Ok(ServerMessage::Unpaired { enrollment }) => {
            println!(
                "{}",
                serde_json::json!({"t": "unpaired", "enrollment": enrollment})
            );
        }
        Ok(ServerMessage::Refused(r)) => println!("the daemon refused: {}", r.message),
        Err(e) => println!("bad message from the daemon: {e}"),
    }
}

/// Sends a command and waits for its result, showing what else arrives meanwhile. A
/// failed result is an error.
async fn request(conn: &mut Conn, st: &mut State, op: CommandOp) -> anyhow::Result<CommandResult> {
    let cmd = command(op);
    let id = cmd.id.clone();
    conn.send(&ClientMessage::Cmd(cmd)).await?;
    loop {
        let line = conn
            .next()
            .await?
            .context("the daemon closed the connection")?;
        if let Ok(ServerMessage::Result(r)) = serde_json::from_str::<ServerMessage>(&line)
            && r.id == id
        {
            if !r.ok {
                bail!(
                    "{} ({})",
                    r.message.unwrap_or_default(),
                    r.code.unwrap_or_default()
                );
            }
            return Ok(r);
        }
        handle_line(st, &line);
    }
}

/// Uploads an image or a video (docs/spec/05-protocol.md#attachments).
async fn upload(
    conn: &mut Conn,
    st: &mut State,
    file: &std::path::Path,
) -> anyhow::Result<AttachmentRef> {
    let bytes = std::fs::read(file).with_context(|| format!("reading {}", file.display()))?;
    let mime = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        "image/jpeg"
    } else if bytes.get(4..8) == Some(b"ftyp") {
        denrei_daemon::attach::VIDEO
    } else {
        bail!("{} is not a JPEG, PNG or MP4", file.display());
    };
    let begun = request(
        conn,
        st,
        CommandOp::AttachBegin {
            mime: mime.into(),
            bytes: bytes.len() as u64,
            sha256: denrei_daemon::attach::sha256_hex(&bytes),
        },
    )
    .await?;
    let data = begun.data.unwrap_or_default();
    let id = data["attachment_id"]
        .as_str()
        .context("no attachment id")?
        .to_owned();
    let mut offset = data["received"].as_u64().unwrap_or(0) as usize;
    while offset < bytes.len() {
        let end = (offset + denrei_daemon::attach::MAX_CHUNK).min(bytes.len());
        request(
            conn,
            st,
            CommandOp::AttachChunk {
                attachment_id: id.clone(),
                offset: offset as u64,
                data: data_encoding::BASE64.encode(&bytes[offset..end]),
            },
        )
        .await?;
        offset = end;
    }
    let done = request(
        conn,
        st,
        CommandOp::AttachEnd {
            attachment_id: id.clone(),
        },
    )
    .await?;
    let data = done.data.unwrap_or_default();
    Ok(serde_json::from_value(data["attachment"].clone())?)
}

/// Fetches an image into `file`, checking it against its checksum.
/// Fetches a file a reply names, or one its page needs, part by part.
async fn fetch(
    conn: &mut Conn,
    st: &mut State,
    (s, seq, path): (String, i64, String),
    asset: Option<String>,
    file: &std::path::Path,
) -> anyhow::Result<(String, u64)> {
    let mut bytes = Vec::new();
    let mut version = None;
    loop {
        let op = CommandOp::FileGet {
            s: s.clone(),
            seq,
            path: path.clone(),
            asset: asset.clone(),
            offset: bytes.len() as u64,
        };
        let data = request(conn, st, op).await?.data.unwrap_or_default();
        let part = data_encoding::BASE64.decode(data["data"].as_str().unwrap_or("").as_bytes())?;
        let total = data["bytes"].as_u64().context("no size")?;
        let of = data["version"].as_str().unwrap_or("").to_owned();
        if version.get_or_insert_with(|| of.clone()) != &of {
            bail!("the file changed while it was read");
        }
        bytes.extend_from_slice(&part);
        if bytes.len() as u64 >= total {
            std::fs::write(file, &bytes).with_context(|| format!("writing {}", file.display()))?;
            return Ok((data["mime"].as_str().unwrap_or("").to_owned(), total));
        }
        if part.is_empty() {
            bail!("the daemon sent no data");
        }
    }
}

async fn download(
    conn: &mut Conn,
    st: &mut State,
    id: &str,
    file: &std::path::Path,
) -> anyhow::Result<(String, u64)> {
    let mut bytes = Vec::new();
    loop {
        let r = request(
            conn,
            st,
            CommandOp::AttachGet {
                attachment_id: id.to_owned(),
                offset: bytes.len() as u64,
            },
        )
        .await?;
        let data = r.data.unwrap_or_default();
        let part = data_encoding::BASE64.decode(data["data"].as_str().unwrap_or("").as_bytes())?;
        if part.is_empty() {
            bail!("the daemon sent no data");
        }
        bytes.extend_from_slice(&part);
        let total = data["bytes"].as_u64().context("no size")?;
        if bytes.len() as u64 >= total {
            if bytes.len() as u64 != total
                || data["sha256"].as_str() != Some(&denrei_daemon::attach::sha256_hex(&bytes))
            {
                bail!("the image doesn't match its checksum");
            }
            std::fs::write(file, &bytes).with_context(|| format!("writing {}", file.display()))?;
            let mime = data["mime"].as_str().unwrap_or("").to_owned();
            return Ok((mime, total));
        }
    }
}

/// The directory `target` names: a path, or the number of one of the last candidates of
/// `agent` listed.
fn candidate_arg(
    st: &State,
    agent: denrei_proto::Agent,
    target: &str,
    usage: &str,
) -> Option<String> {
    match target.parse::<usize>() {
        Ok(_) if st.candidates_of != Some(agent) => {
            println!("/candidates {} first", agent.as_str());
            None
        }
        Ok(n) => match st.candidates.get(n.wrapping_sub(1)) {
            Some(p) => Some(p.clone()),
            None => {
                println!("no candidate {n}; /candidates first");
                None
            }
        },
        Err(_) if !target.is_empty() => Some(target.to_owned()),
        Err(_) => {
            println!("usage: {usage}");
            None
        }
    }
}

/// Shows what a result carries: candidates, or the id of a new launch.
fn show_data(st: &mut State, data: Option<&serde_json::Value>) {
    let Some(data) = data else { return };
    if let Some(list) = data.get("candidates").and_then(|c| c.as_array()) {
        st.candidates.clear();
        for c in list {
            let path = c.get("path").and_then(|p| p.as_str()).unwrap_or("");
            st.candidates.push(path.to_owned());
            let git = c.get("git").and_then(|g| g.as_bool()) == Some(true);
            println!(
                "  {:>2}. {path}{}",
                st.candidates.len(),
                if git { " (git)" } else { "" }
            );
        }
        if st.candidates.is_empty() {
            println!("  (no candidates)");
        }
        if data.get("cursor").is_some() {
            println!("  (more; narrow it down with a query)");
        }
    }
    if let Some(list) = data.get("conversations").and_then(|c| c.as_array()) {
        st.conversations.clear();
        for c in list {
            let text = |k: &str| c.get(k).and_then(|v| v.as_str()).unwrap_or("");
            st.conversations.push(text("id").to_owned());
            if let Some(hold) = c.pointer("/mac/hold").and_then(|h| h.as_str()) {
                st.holds.insert(text("id").to_owned(), hold.to_owned());
            }
            let mut notes = Vec::new();
            if c.get("running").and_then(|r| r.as_bool()) == Some(true) {
                notes.push("running".to_owned());
            }
            if c.get("at_mac").and_then(|r| r.as_bool()) == Some(true) {
                let mac = |k: &str| c.pointer(&format!("/mac/{k}")).and_then(|v| v.as_str());
                notes.push(match (mac("place"), mac("state")) {
                    (Some(place), Some(state)) => format!("at the Mac: {place}, {state}"),
                    _ => "at the Mac".to_owned(),
                });
            }
            if let Some(s) = c.get("session").and_then(|s| s.as_str()) {
                notes.push(s.to_owned());
            }
            let title = c
                .get("title")
                .and_then(|t| t.as_str())
                .unwrap_or("(untitled)");
            let notes = if notes.is_empty() {
                String::new()
            } else {
                format!(" [{}]", notes.join(", "))
            };
            println!(
                "  {:>2}. {} {title}{notes}",
                st.conversations.len(),
                text("id")
            );
        }
        if st.conversations.is_empty() {
            println!("  (no conversations)");
        }
        if let Some(c) = data.get("cursor").and_then(|c| c.as_str()) {
            println!("  (more: cursor {c})");
        }
    }
    if let Some(d) = data.get("defaults") {
        println!("  defaults: {d}");
    }
    if let Some(list) = data.get("models").and_then(|m| m.as_array()) {
        for m in list {
            let text = |k: &str| m.get(k).and_then(|v| v.as_str()).unwrap_or("");
            let efforts: Vec<String> = m
                .get("efforts")
                .and_then(|e| e.as_array())
                .into_iter()
                .flatten()
                .filter_map(|e| e.as_str())
                .map(|e| {
                    if e == text("default_effort") {
                        format!("{e}*")
                    } else {
                        e.to_owned()
                    }
                })
                .collect();
            // The model the agent runs when none is chosen, when its catalog says.
            let default = m.get("default").and_then(|d| d.as_bool()) == Some(true);
            println!(
                "  {} ({}){}: {}",
                text("model"),
                text("name"),
                if default { " default" } else { "" },
                efforts.join(" ")
            );
        }
        if list.is_empty() {
            println!("  (no models)");
        }
        let modes: Vec<&str> = data
            .get("permission_modes")
            .and_then(|m| m.as_array())
            .into_iter()
            .flatten()
            .filter_map(|m| m.as_str())
            .collect();
        if !modes.is_empty() {
            println!("  permission modes: {}", modes.join(" "));
        }
    }
    if let Some(list) = data.get("commands").and_then(|c| c.as_array()) {
        for c in list {
            let text = |k: &str| c.get(k).and_then(|v| v.as_str()).unwrap_or("");
            let mut line = format!("  /{} [{}", text("name"), text("run"));
            if !text("why").is_empty() {
                line.push_str(&format!(": {}", text("why")));
            }
            line.push(']');
            if !text("source").is_empty() {
                line.push_str(&format!(" ({})", text("source")));
            }
            if !text("hint").is_empty() {
                line.push_str(&format!(" {}", text("hint")));
            }
            if !text("description").is_empty() {
                line.push_str(&format!(" - {}", text("description")));
            }
            println!("{line}");
        }
        if list.is_empty() {
            println!("  (no commands)");
        }
    }
    if let Some(items) = data.get("items").and_then(|i| i.as_array()) {
        for i in items {
            let of = |k: &str| i.get(k).and_then(|v| v.as_str());
            let went = match i.get("ok").and_then(|o| o.as_bool()) {
                _ if i.get("open").is_some() => " (running)",
                Some(false) => " (failed)",
                _ => "",
            };
            let text = of("text").or(of("summary")).unwrap_or_default();
            for line in text.lines() {
                println!("{}| {line}{went}", of("kind").unwrap_or_default());
            }
        }
        println!("({})", data["state"].as_str().unwrap_or_default());
    }
    if let Some(list) = data.get("tasks").and_then(|t| t.as_array()) {
        for t in list {
            let text = |k: &str| t.get(k).and_then(|v| v.as_str()).unwrap_or("");
            let by = match text("by") {
                "" => String::new(),
                by => format!(" by={by}"),
            };
            println!(
                "  {} {} {}{by}: {} {}",
                text("id"),
                text("kind"),
                text("state"),
                text("title"),
                text("command")
            );
        }
        if list.is_empty() {
            println!("  (nothing in the background)");
        }
    }
    if let (Some(text), Some(state)) = (
        data.get("text").and_then(|t| t.as_str()),
        data.get("state").and_then(|s| s.as_str()),
    ) {
        println!("  output ({state}):");
        for line in text.lines() {
            println!("  | {line}");
        }
    }
    if let Some(id) = data.get("launch").and_then(|l| l.as_str()) {
        println!("  launch {id} is starting");
    }
    if let Some(terms) = data.get("terms").and_then(|t| t.as_array()) {
        let words: Vec<&str> = terms.iter().filter_map(|t| t.as_str()).collect();
        let partial = data.get("partial").and_then(|p| p.as_bool()) == Some(true);
        println!(
            "  {} terms{}: {}",
            words.len(),
            if partial { " (cut short)" } else { "" },
            words.join(", ")
        );
    }
}

fn agent_arg(word: &str) -> Option<denrei_proto::Agent> {
    match word {
        "claude" => Some(denrei_proto::Agent::Claude),
        "codex" => Some(denrei_proto::Agent::Codex),
        _ => {
            println!("name the agent: claude or codex");
            None
        }
    }
}

enum Op {
    Cmd(CommandOp),
    /// `/unpair`: the device unpairs itself.
    Unpair,
    Attach(std::path::PathBuf),
    Image(String, std::path::PathBuf),
    /// Its session, event and path, the asset, and where to save it.
    File((String, i64, String), Option<String>, std::path::PathBuf),
    Quit,
}

/// The commands that act as the paired device: its keys sign and open.
fn device_input(st: &State, word: &str, rest: &str) -> Option<Op> {
    let Some(id) = st.device.as_deref() else {
        println!("{word} works only as a paired device (--device)");
        return None;
    };
    let args: Vec<&str> = rest.split_whitespace().collect();
    let result = match (word, args.as_slice()) {
        ("/open", [sealed]) => id.open_sealed(sealed).map(|plain| {
            println!("opened {}", String::from_utf8_lossy(&plain));
            None
        }),
        ("/notify", [gateway, on @ ..]) => id.notify_set(gateway, on).map(|op| Some(Op::Cmd(op))),
        ("/opened", [message]) => id.open_notification(message).map(|c| {
            let c = serde_json::to_string(&c).unwrap_or_default();
            println!("notification {c}");
            None
        }),
        _ => {
            println!("usage: see /help");
            return None;
        }
    };
    result.unwrap_or_else(|e| {
        println!("  {word} failed: {e:#}");
        None
    })
}

fn parse_input(st: &mut State, input: &str) -> Option<Op> {
    let (word, rest) = match input.split_once(char::is_whitespace) {
        Some((w, r)) => (w, r.trim()),
        None => (input, ""),
    };
    let need_session = |st: &State| -> Option<String> {
        let s = st.current.clone();
        if s.is_none() {
            println!("no session selected; /ls then /use <n>");
        }
        s
    };
    let need_approval = |st: &State, sid: &str| -> Option<i64> {
        let n = st.approvals.get(sid).copied();
        if n.is_none() {
            println!("no open approval request in this session");
        }
        n
    };
    let decide = |st: &State, decision: Decision, reason: Option<String>| -> Option<Op> {
        let s = need_session(st)?;
        let n = need_approval(st, &s)?;
        Some(Op::Cmd(CommandOp::ApprovalDecide {
            s,
            n,
            decision,
            reason,
            digest: None,
        }))
    };
    match word {
        "/help" => {
            println!("{HELP}");
            None
        }
        "/quit" | "/exit" => Some(Op::Quit),
        "/unpaired" => Some(Op::Unpair),
        "/ls" => {
            st.list();
            None
        }
        "/use" => {
            st.select(rest);
            None
        }
        "/allow" => decide(st, Decision::Allow, None),
        "/allow-session" => decide(st, Decision::AllowSession, None),
        "/deny" => decide(
            st,
            Decision::Deny,
            (!rest.is_empty()).then(|| rest.to_owned()),
        ),
        "/stop" => need_session(st).map(|s| {
            Op::Cmd(CommandOp::TurnStop {
                s,
                generation: None,
            })
        }),
        "/off" => need_session(st).map(|s| Op::Cmd(CommandOp::SessionRcOff { s })),
        "/close" => need_session(st).map(|s| Op::Cmd(CommandOp::SessionClose { s })),
        "/release" => need_session(st).map(|s| {
            Op::Cmd(CommandOp::SessionRelease {
                s,
                interrupt: rest == "interrupt",
            })
        }),
        "/unarchive" => need_session(st).map(|s| Op::Cmd(CommandOp::SessionUnarchive { s })),
        "/take" => need_session(st).and_then(|s| {
            let launch = st.sessions.get(&s).and_then(|s| s.launch.as_ref());
            let Some(hold) = launch.and_then(|l| l.mac.as_ref()?.hold.clone()) else {
                println!("nothing at the Mac to close for it");
                return None;
            };
            Some(Op::Cmd(CommandOp::SessionTakeOver {
                s,
                hold,
                interrupt: rest == "interrupt",
                when_idle: match rest {
                    "idle" => Some(true),
                    "cancel" => Some(false),
                    _ => None,
                },
            }))
        }),
        "/candidates" => {
            let (agent, query) = rest.split_once(' ').unwrap_or((rest, ""));
            let agent = agent_arg(agent)?;
            st.candidates.clear();
            st.candidates_of = Some(agent);
            Some(Op::Cmd(CommandOp::LaunchCandidates {
                agent,
                query: (!query.trim().is_empty()).then(|| query.trim().to_owned()),
                cursor: None,
            }))
        }
        "/defaults" => {
            let (agent, path) = rest.split_once(' ').unwrap_or((rest, ""));
            Some(Op::Cmd(CommandOp::LaunchDefaults {
                agent: agent_arg(agent.trim())?,
                path: Some(path.trim().to_owned()).filter(|p| !p.is_empty()),
            }))
        }
        "/models" => agent_arg(rest.trim()).map(|agent| Op::Cmd(CommandOp::LaunchModels { agent })),
        "/launch" => {
            let mut words = rest.splitn(3, ' ');
            let agent = agent_arg(words.next().unwrap_or(""))?;
            let path = candidate_arg(
                st,
                agent,
                words.next().unwrap_or(""),
                "/launch <claude|codex> <n|path> [-w] [prompt]",
            )?;
            let mut prompt = words.next().unwrap_or("").trim();
            let worktree = prompt == "-w" || prompt.starts_with("-w ");
            if worktree {
                prompt = prompt[2..].trim();
            }
            let (settings, prompt) = take_settings(prompt);
            Some(Op::Cmd(CommandOp::LaunchStart {
                agent,
                path,
                worktree,
                prompt: (!prompt.is_empty()).then(|| prompt.to_owned()),
                attachments: std::mem::take(&mut st.staged),
                model: settings.model,
                effort: settings.effort,
                mode: settings.mode,
                resume: None,
                take_over: None,
                copy: false,
                read: false,
            }))
        }
        "/history" => {
            let mut words = rest.split_whitespace();
            let agent = agent_arg(words.next().unwrap_or(""))?;
            let path = candidate_arg(
                st,
                agent,
                words.next().unwrap_or(""),
                "/history <claude|codex> <n|path> [cursor]",
            )?;
            Some(Op::Cmd(CommandOp::LaunchHistory {
                agent,
                path,
                cursor: words.next().map(str::to_owned),
            }))
        }
        "/resume" => {
            let mut words = rest.splitn(4, ' ');
            let agent = agent_arg(words.next().unwrap_or(""))?;
            let usage = "/resume <claude|codex> <n|path> <n|id> [copy=yes] [read=yes] [prompt]";
            let path = candidate_arg(st, agent, words.next().unwrap_or(""), usage)?;
            let which = words.next().unwrap_or("");
            let conv = match which.parse::<usize>() {
                Ok(n) => match st.conversations.get(n.wrapping_sub(1)) {
                    Some(id) => id.clone(),
                    None => {
                        println!("no conversation {n}; /history first");
                        return None;
                    }
                },
                Err(_) if !which.is_empty() => which.to_owned(),
                Err(_) => {
                    println!("usage: {usage}");
                    return None;
                }
            };
            let mut prompt = words.next().unwrap_or("").trim();
            let mut take_over = None;
            let copy = prompt == "copy=yes" || prompt.starts_with("copy=yes ");
            if copy {
                prompt = prompt["copy=yes".len()..].trim();
            }
            let read = prompt == "read=yes" || prompt.starts_with("read=yes ");
            if read {
                prompt = prompt["read=yes".len()..].trim();
            }
            if let Some((how, rest)) = prompt
                .strip_prefix("take=")
                .map(|p| p.split_once(' ').unwrap_or((p, "")))
            {
                take_over = Some(denrei_proto::TakeOver {
                    hold: st.holds.get(&conv).cloned().unwrap_or_default(),
                    interrupt: how == "interrupt",
                    when_idle: how == "idle",
                });
                prompt = rest.trim();
            }
            let (settings, prompt) = take_settings(prompt);
            Some(Op::Cmd(CommandOp::LaunchStart {
                agent,
                path,
                worktree: false,
                prompt: (!prompt.is_empty()).then(|| prompt.to_owned()),
                attachments: std::mem::take(&mut st.staged),
                model: settings.model,
                effort: settings.effort,
                mode: settings.mode,
                resume: Some(conv),
                take_over,
                copy,
                read,
            }))
        }
        "/settings" => {
            let (settings, rest) = take_settings(rest);
            if !rest.is_empty() {
                println!("usage: /settings [model=..] [effort=..] [mode=..]");
                return None;
            }
            need_session(st).map(|s| {
                Op::Cmd(CommandOp::LaunchSettings {
                    s,
                    model: settings.model,
                    effort: settings.effort,
                    mode: settings.mode,
                    keep: vec![],
                })
            })
        }
        "/commands" => need_session(st).map(|s| Op::Cmd(CommandOp::CommandsList { s })),
        "/side" if !rest.is_empty() => need_session(st).map(|s| {
            let new = || uuid::Uuid::now_v7().to_string();
            let side = st.sides.entry(s.clone()).or_insert_with(new).clone();
            let text = rest.to_owned();
            Op::Cmd(CommandOp::SideAsk { s, side, text })
        }),
        "/side-cancel" | "/side-clear" => need_session(st).and_then(|s| {
            let side = if word == "/side-clear" {
                st.sides.remove(&s)
            } else {
                st.sides.get(&s).cloned()
            };
            let Some(side) = side else {
                println!("no side chat; ask with /side <text>");
                return None;
            };
            Some(Op::Cmd(if word == "/side-clear" {
                CommandOp::SideClear { s, side }
            } else {
                let asked = st.side_asked.get(&side).cloned().unwrap_or_default();
                CommandOp::SideCancel { s, side, asked }
            }))
        }),
        "/run" | "/cmd" if !rest.is_empty() => {
            let (name, args) = rest.split_once(' ').unwrap_or((rest, ""));
            let (name, args) = (name.to_owned(), args.trim().to_owned());
            need_session(st).map(|s| {
                Op::Cmd(if word == "/run" {
                    // What an older daemon, which ignores `command`, delivers.
                    let agent = if s.starts_with("codex:") {
                        denrei_proto::Agent::Codex
                    } else {
                        denrei_proto::Agent::Claude
                    };
                    let command = denrei_proto::PromptCommand { name, args };
                    CommandOp::PromptSend {
                        text: command.text(agent),
                        s,
                        attachments: std::mem::take(&mut st.staged),
                        epoch: None,
                        after_seq: None,
                        command: Some(command),
                    }
                } else {
                    CommandOp::SessionCommand {
                        s,
                        name,
                        args: (!args.is_empty()).then_some(args),
                    }
                })
            })
        }
        "/tasks" => need_session(st).map(|s| Op::Cmd(CommandOp::TasksList { s })),
        "/output" if !rest.is_empty() => need_session(st).map(|s| {
            Op::Cmd(CommandOp::TaskOutput {
                s,
                task: rest.to_owned(),
            })
        }),
        "/log" if !rest.is_empty() => need_session(st).map(|s| {
            Op::Cmd(CommandOp::TaskLog {
                s,
                task: rest.to_owned(),
                after: None,
                before: None,
            })
        }),
        "/stop-task" if !rest.is_empty() => need_session(st).map(|s| {
            let (id, mac) = match rest.split_once(' ') {
                Some((id, more)) => (id, more.trim() == "mac"),
                None => (rest, false),
            };
            Op::Cmd(CommandOp::TaskStop {
                s,
                task: (id != "all").then(|| id.to_owned()),
                mac,
            })
        }),
        "/cancel" if !rest.is_empty() => need_session(st).map(|s| {
            Op::Cmd(CommandOp::ScheduleCancel {
                s,
                task: rest.to_owned(),
            })
        }),
        "/unqueue" if !rest.is_empty() => need_session(st).map(|s| {
            Op::Cmd(CommandOp::PromptCancel {
                s,
                prompt: rest.to_owned(),
            })
        }),
        "/launches" => {
            if st.launches.is_empty() {
                println!("(no launches)");
            }
            for l in st.launches.values() {
                println!("  {}", launch_line(l));
            }
            None
        }
        "/end" => {
            if !rest.is_empty() {
                return Some(Op::Cmd(CommandOp::SessionEnd {
                    s: None,
                    launch: Some(rest.to_owned()),
                }));
            }
            need_session(st).map(|s| {
                Op::Cmd(CommandOp::SessionEnd {
                    s: Some(s),
                    launch: None,
                })
            })
        }
        "/attach" if !rest.is_empty() => Some(Op::Attach(rest.into())),
        "/image" => match rest.split_once(' ') {
            Some((id, file)) if !file.trim().is_empty() => {
                Some(Op::Image(id.to_owned(), file.trim().into()))
            }
            _ => {
                println!("usage: /image <id> <file>");
                None
            }
        },
        "/file" => {
            let mut words = rest.splitn(3, ' ');
            let n = words.next().and_then(|n| n.parse::<usize>().ok());
            let named = n.and_then(|n| st.files.get(n.checked_sub(1)?));
            match (named, words.next()) {
                (Some(named), Some(file)) => {
                    let asset = words.next().map(str::to_owned);
                    Some(Op::File(named.clone(), asset, file.into()))
                }
                _ => {
                    println!("usage: /file <n> <file> [asset]");
                    None
                }
            }
        }
        "/discard" if !rest.is_empty() => {
            st.staged.retain(|a| a != rest);
            Some(Op::Cmd(CommandOp::AttachDiscard {
                attachment_id: rest.to_owned(),
            }))
        }
        "/send" if !st.staged.is_empty() => need_session(st).map(|s| {
            Op::Cmd(CommandOp::PromptSend {
                s,
                text: String::new(),
                attachments: std::mem::take(&mut st.staged),
                epoch: None,
                after_seq: None,
                command: None,
            })
        }),
        "/vocab" => need_session(st).map(|s| {
            Op::Cmd(CommandOp::VocabGet {
                s: Some(s),
                path: None,
            })
        }),
        "/rename" => need_session(st).map(|s| {
            Op::Cmd(CommandOp::SessionRename {
                s,
                label: rest.to_owned(),
            })
        }),
        "/open" | "/notify" | "/opened" => device_input(st, word, rest),
        w if w.starts_with('/') && !w.starts_with("//") => {
            println!("unknown command {w}; /help for commands (start with // to send a slash)");
            None
        }
        _ => {
            let text = input
                .strip_prefix('/')
                .filter(|t| t.starts_with('/'))
                .unwrap_or(input)
                .to_owned();
            need_session(st).map(|s| {
                Op::Cmd(CommandOp::PromptSend {
                    s,
                    text,
                    attachments: std::mem::take(&mut st.staged),
                    epoch: None,
                    after_seq: None,
                    command: None,
                })
            })
        }
    }
}
