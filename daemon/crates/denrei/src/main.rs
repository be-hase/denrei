//! The `denrei` binary: daemon and CLI.

#[cfg(feature = "dev-client")]
mod devclient;
#[cfg(feature = "dev-client")]
mod devdevice;
#[cfg(feature = "e2e-unsignaled-classes")]
mod devinternet;
mod hook;
mod logfile;
mod resume;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context;
use clap::{Parser, Subcommand};
use denrei_daemon::config::Config;
use denrei_daemon::control::{LocalReply, LocalRequest};
use denrei_daemon::paths::Paths;
use denrei_daemon::util::printable;
use serde_json::{Value, json};

#[derive(Parser)]
#[command(
    name = "denrei",
    version,
    about = "Remote control for Claude Code and Codex sessions from your own devices"
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the daemon in the foreground.
    Daemon {
        /// The relay gateway, as the Mac app gives it (https to a public host). `[relay]
        /// gateway` in the config takes precedence.
        #[arg(long)]
        gateway: Option<String>,
        /// Be a hub: relay this Mac's devices to other Macs on its network, as the Mac app's
        /// menu sets it. It takes precedence over `transport.hub` in the config.
        #[arg(long, overrides_with = "no_hub")]
        hub: bool,
        /// Don't be a hub, whatever `transport.hub` says.
        #[arg(long, overrides_with = "hub")]
        no_hub: bool,
        /// Read the variables of the user's shell, for the agents, from the input (`NAME=value`,
        /// each ended by a NUL), as the Mac app gives them.
        #[arg(long)]
        agent_env: bool,
    },
    /// Show the daemon and its sessions.
    Status,
    /// End a session your devices started or resumed: a turn that runs is interrupted. Its
    /// conversation stays, and can be resumed.
    #[command(alias = "off")]
    End(EndArgs),
    /// List the conversations your devices started or resumed (in a terminal, choose one by
    /// its number), or open one in this terminal by its id.
    Resume {
        conversation: Option<String>,
        /// Claude Code: stop a turn that is running for the device, then open the
        /// conversation here.
        #[arg(long)]
        interrupt: bool,
    },
    /// Development builds with the dev-client feature only: a client that stands in for the
    /// phone, over the local socket.
    #[cfg(feature = "dev-client")]
    DevClient {
        /// Show this many recent events of each session at start.
        #[arg(long, default_value_t = 20)]
        history: i64,
        /// Print every event as JSON.
        #[arg(long)]
        raw: bool,
        /// Connect over the local path as the paired dev device (see --pair).
        #[arg(long)]
        device: bool,
        /// The daemon's local path address for --device and --pair; by default, the port the
        /// running daemon reports, on the loopback address.
        #[arg(long, value_name = "HOST:PORT")]
        addr: Option<std::net::SocketAddr>,
        /// Pair this terminal as a device from a pairing link printed by denrei pair, then exit.
        #[arg(long, value_name = "LINK")]
        pair: Option<String>,
        /// Device name to pair with.
        #[arg(long, default_value = "dev-client")]
        name: String,
        /// End-to-end test builds only: connect as the paired dev device over the internet
        /// path on the loopback interface. Sends the offer through the relay at --gateway,
        /// and exits after the welcome.
        #[cfg(feature = "e2e-unsignaled-classes")]
        #[arg(long)]
        internet: bool,
        /// The gateway on this machine whose relay carries the offer (with --internet).
        #[cfg(feature = "e2e-unsignaled-classes")]
        #[arg(long, value_name = "URL", default_value = "")]
        gateway: String,
        /// With --internet: stay after the welcome, and take /drop, /resume local and
        /// /resume internet from standard input (local at --addr).
        #[cfg(feature = "e2e-unsignaled-classes")]
        #[arg(long)]
        switch: bool,
    },
    /// Create the host keys.
    Init,
    /// Pair a new device: shows a QR code and asks you to compare six words.
    Pair,
    /// Manage paired devices.
    Devices {
        #[command(subcommand)]
        command: Option<DevicesCmd>,
    },
    /// Check the installation.
    Doctor,
    /// Configuration file commands.
    Config {
        #[command(subcommand)]
        command: ConfigCmd,
    },
}

/// One session, or all of them said so.
#[derive(clap::Args)]
#[group(required = true, multiple = false)]
struct EndArgs {
    /// The session's id, as `denrei status` shows it, with or without the agent prefix.
    session: Option<String>,
    /// End every session.
    #[arg(long)]
    all: bool,
}

#[derive(Subcommand)]
enum DevicesCmd {
    /// List paired devices.
    List {
        /// Include revoked devices.
        #[arg(long)]
        all: bool,
    },
    /// Revoke a device: it can no longer connect.
    Revoke { device: String },
    /// Rename a device.
    Rename { device: String, name: String },
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// Validate the configuration file.
    Check,
}

fn main() -> ExitCode {
    // Before the command line is parsed: an argument clap doesn't know would exit with 2,
    // which blocks the agent (`hook.rs`).
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|a| a == "hook") {
        hook::run(args);
        return ExitCode::SUCCESS;
    }
    match run(Cli::parse().command) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("denrei: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?)
}

fn run(cmd: Cmd) -> anyhow::Result<ExitCode> {
    let paths = Paths::from_env();
    // Commands that make denrei's files make them private. Programs the daemon starts get the
    // user's own umask back (`paths::user_umask`).
    let makes_files = match &cmd {
        Cmd::Daemon { .. } | Cmd::Init => true,
        #[cfg(feature = "dev-client")]
        Cmd::DevClient { .. } => true,
        _ => false,
    };
    if makes_files {
        denrei_daemon::paths::private_umask();
    }
    match cmd {
        Cmd::Daemon {
            gateway,
            hub,
            no_hub,
            agent_env,
        } => {
            init_daemon_log(&paths);
            if agent_env {
                let wait = std::time::Duration::from_secs(5);
                denrei_daemon::agent_env::read(std::io::stdin(), wait);
            }
            write_default_config(&paths);
            let mut cfg = Config::load(&paths.config_file)?;
            if hub || no_hub {
                cfg.transport.hub = hub;
            }
            // An empty one (a build without a gateway) is none.
            if let Some(url) = gateway.filter(|u| !u.trim().is_empty())
                && cfg.relay.gateway.is_none()
            {
                match denrei_daemon::relay::check_public_url(&url) {
                    Ok(url) => cfg.relay.gateway = Some(url),
                    Err(e) => tracing::error!(error = %format!("{e:#}"), "ignored the gateway"),
                }
            }
            runtime()?.block_on(denrei_daemon::run(&paths, cfg, shutdown_signal()))?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Status => {
            let (output, message) = cli_request(&paths, "status", json!({}))?;
            let _ = output;
            print!("{}", message.unwrap_or_default());
            Ok(ExitCode::SUCCESS)
        }
        Cmd::End(EndArgs { session, .. }) => {
            // The request older daemons know too: they end every session without a `session`.
            let args = match &session {
                Some(s) => json!({"session": s}),
                None => json!({"all": true}),
            };
            let (output, message) = cli_request(&paths, "off", args)?;
            let text = message.unwrap_or_default();
            if output.as_ref().and_then(|o| o.get("error")).is_some() {
                eprintln!("denrei: {text}");
                return Ok(ExitCode::FAILURE);
            }
            println!("{text}");
            let ended = output
                .as_ref()
                .and_then(|o| o.get("sessions"))
                .and_then(Value::as_array)
                .is_some_and(|s| !s.is_empty());
            Ok(if ended || session.is_none() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Cmd::Resume {
            conversation,
            interrupt,
        } => {
            let prompts = resume::Prompts {
                choose: &resume::choose,
                interrupt: &resume::ask_interrupt,
                terminal: resume::in_terminal(),
            };
            match resume::run(
                conversation.as_deref(),
                interrupt,
                &|cmd, args, timeout| cli_request_waiting(&paths, cmd, args, timeout),
                &prompts,
            )? {
                Ok((c, opening)) => resume::open(&c, &opening),
                Err(code) => Ok(code),
            }
        }
        #[cfg(feature = "dev-client")]
        Cmd::DevClient {
            history,
            raw,
            device,
            addr,
            pair,
            name,
            #[cfg(feature = "e2e-unsignaled-classes")]
            internet,
            #[cfg(feature = "e2e-unsignaled-classes")]
            gateway,
            #[cfg(feature = "e2e-unsignaled-classes")]
            switch,
        } => {
            let local_addr = || match addr {
                Some(a) => Ok(a),
                None => local_port(&paths)
                    .map(|port| std::net::SocketAddr::from(([127, 0, 0, 1], port))),
            };
            #[cfg(feature = "e2e-unsignaled-classes")]
            if internet {
                let switch = if switch { Some(local_addr()?) } else { None };
                let rt = runtime()?;
                let result = rt.block_on(devinternet::connect(&paths.data, &gateway, switch));
                rt.shutdown_background();
                result?;
                return Ok(ExitCode::SUCCESS);
            }
            if let Some(link) = pair {
                let addr = local_addr()?;
                runtime()?.block_on(devdevice::pair(&paths.data, addr, &link, &name))?;
                return Ok(ExitCode::SUCCESS);
            }
            let device = if device { Some(local_addr()?) } else { None };
            let rt = runtime()?;
            let result = rt.block_on(devclient::run(devclient::Options {
                history,
                raw,
                device,
            }));
            // Reading stdin blocks a runtime thread that never ends on its own: don't wait
            // for it when the connection ends first.
            rt.shutdown_background();
            result?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Init => init(&paths),
        Cmd::Pair => pair(&paths),
        Cmd::Devices { command } => {
            let (cmd, args) = match command.unwrap_or(DevicesCmd::List { all: false }) {
                DevicesCmd::List { all } => ("devices.list", json!({"all": all})),
                DevicesCmd::Revoke { device } => ("devices.revoke", json!({"device": device})),
                DevicesCmd::Rename { device, name } => {
                    ("devices.rename", json!({"device": device, "name": name}))
                }
            };
            let (output, message) = cli_request(&paths, cmd, args)?;
            let failed = output.as_ref().and_then(|o| o.get("error")).is_some();
            let text = message.unwrap_or_default();
            if failed {
                eprintln!("denrei: {text}");
                return Ok(ExitCode::FAILURE);
            }
            print!("{text}");
            if !text.ends_with('\n') {
                println!();
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Doctor => Ok(doctor(&paths)),
        Cmd::Config {
            command: ConfigCmd::Check,
        } => {
            Config::load(&paths.config_file)?;
            println!("{}: ok", paths.config_file.display());
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// The daemon's log: readable lines on stderr, and JSON lines in `daemon.jsonl`.
fn init_daemon_log(paths: &Paths) {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    let filter = tracing_subscriber::EnvFilter::try_from_env("DENREI_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let (file, failure) = match logfile::JsonLog::open(&paths.logs) {
        Ok(l) => (Some(l), None),
        Err(e) => (None, Some(e)),
    };
    tracing_subscriber::registry()
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                // Colors only for a terminal, not for a captured log file.
                .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr())),
        )
        .with(file)
        .init();
    if let Some(e) = failure {
        tracing::warn!(error = %e, dir = %paths.logs.display(), "cannot write daemon.jsonl");
    }
}

/// The config file with every item at its default, on first start. An existing one is
/// never replaced.
fn write_default_config(paths: &Paths) {
    match Config::write_default(&paths.config_file) {
        Ok(true) => tracing::info!(path = %paths.config_file.display(), "created the config file"),
        Ok(false) => {}
        Err(e) => tracing::warn!(error = %format!("{e:#}"), "cannot create the config file"),
    }
}

/// `denrei init`: the host keys, and the config file if there is none.
fn init(paths: &Paths) -> anyhow::Result<ExitCode> {
    denrei_daemon::control::ensure_private_dir(&paths.data)?;
    // As for the daemon, a config file that can't be written is not a failure: the Mac app
    // runs init before each start, and the daemon decides whether it can go on without one.
    match Config::write_default(&paths.config_file) {
        Ok(true) => println!("created {}", paths.config_file.display()),
        Ok(false) => {}
        Err(e) => eprintln!("cannot create {}: {e:#}", paths.config_file.display()),
    }
    use denrei_daemon::keys::HostKeys;
    let location = HostKeys::location(&paths.data);
    // Keys that exist aren't read: in the keychain, reading them is the daemon's alone, and
    // `init` runs at every start of the Mac app.
    if let Some(found) = HostKeys::existing(&paths.data)? {
        println!("host keys already exist {found}");
        return Ok(ExitCode::SUCCESS);
    }
    let keys = match HostKeys::create(&paths.data) {
        Ok(k) => k,
        // Another init made them meanwhile.
        Err(e) if e.downcast_ref::<denrei_daemon::keys::KeysExist>().is_some() => {
            let found = HostKeys::existing(&paths.data)
                .ok()
                .flatten()
                .unwrap_or_else(|| format!("in {location}"));
            println!("host keys already exist {found}");
            return Ok(ExitCode::SUCCESS);
        }
        Err(e) => return Err(e),
    };
    println!(
        "created host keys in {location}\nhost id: {}\n\nRestart the daemon if it is running, then \
         pair a device: from the Denrei for Mac menu, or with denrei pair if this build is not \
         signed.",
        keys.id_text()
    );
    Ok(ExitCode::SUCCESS)
}

/// The TCP port of the running daemon's local path.
fn local_port(paths: &Paths) -> anyhow::Result<u16> {
    let (output, message) = cli_request(paths, "local", json!({}))?;
    output
        .as_ref()
        .and_then(|o| o.get("port"))
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .with_context(|| message.unwrap_or_else(|| "the daemon reported no local port".into()))
}

/// `denrei pair`: shows the QR code and asks for the confirmation.
fn pair(paths: &Paths) -> anyhow::Result<ExitCode> {
    let stream = connect_daemon(paths)?;
    let mut w = stream.try_clone()?;
    let send = |w: &mut UnixStream, req: &LocalRequest| -> anyhow::Result<()> {
        let mut line = serde_json::to_vec(req)?;
        line.push(b'\n');
        w.write_all(&line)?;
        Ok(())
    };
    send(&mut w, &LocalRequest::Pair)?;
    // Daemon replies and the user's answer arrive on one channel, so an outcome (the device
    // left, the ticket expired) shows even while the question is open.
    enum Input {
        Reply(anyhow::Result<LocalReply>),
        Answer(String),
    }
    let (tx, rx) = std::sync::mpsc::channel::<Input>();
    {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stream);
            loop {
                let mut line = String::new();
                let reply = match reader.read_line(&mut line) {
                    Ok(0) => Err(anyhow::anyhow!("the daemon closed the connection")),
                    Ok(_) => {
                        serde_json::from_str::<LocalReply>(line.trim_end()).map_err(Into::into)
                    }
                    Err(e) => Err(e.into()),
                };
                let end = reply.is_err();
                if tx.send(Input::Reply(reply)).is_err() || end {
                    return;
                }
            }
        });
    }
    loop {
        let Ok(input) = rx.recv() else {
            anyhow::bail!("the daemon closed the connection");
        };
        match input {
            Input::Answer(answer) => {
                let ok = matches!(answer.trim(), "y" | "Y" | "yes");
                // A late answer may find the pairing already over: its reply still comes.
                let _ = send(&mut w, &LocalRequest::PairConfirm { ok });
                if ok {
                    // The device is added once its user has confirmed too.
                    println!("Waiting for the device to confirm… (Ctrl-C cancels)");
                }
            }
            Input::Reply(reply) => match reply? {
                LocalReply::PairTicket { link, expires_in } => {
                    let qr = qrcode::QrCode::new(link.as_bytes())
                        .map_err(|e| anyhow::anyhow!("cannot make a QR code: {e}"))?;
                    let art = qr
                        .render::<qrcode::render::unicode::Dense1x2>()
                        .dark_color(qrcode::render::unicode::Dense1x2::Light)
                        .light_color(qrcode::render::unicode::Dense1x2::Dark)
                        .build();
                    println!(
                        "Scan this with the Denrei app (valid for {} minutes):\n\n{art}\n",
                        expires_in / 60
                    );
                    println!("Or open this link on the device:\n{link}\n");
                    println!("Waiting for a device…");
                }
                LocalReply::PairCandidate { name, model, words } => {
                    let (name, model) = (printable(&name), printable(&model));
                    println!("\nDevice: {name} ({model})");
                    println!("Words:  {}\n", words.join(" "));
                    print!("Do the same six words show on the device? [y/N] ");
                    std::io::stdout().flush()?;
                    let tx = tx.clone();
                    std::thread::spawn(move || {
                        let mut answer = String::new();
                        let _ = std::io::stdin().read_line(&mut answer);
                        let _ = tx.send(Input::Answer(answer));
                    });
                }
                LocalReply::PairDone { ok, message, .. } => {
                    let message = printable(&message);
                    if ok {
                        println!("{message}");
                        return Ok(ExitCode::SUCCESS);
                    }
                    eprintln!("\ndenrei: {message}");
                    return Ok(ExitCode::FAILURE);
                }
                _ => {}
            },
        }
    }
}

async fn shutdown_signal() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("signal handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}

/// Connects to the daemon's socket, checking that it is served by this user.
fn connect_daemon(paths: &Paths) -> anyhow::Result<UnixStream> {
    let stream = UnixStream::connect(&paths.socket).with_context(|| {
        format!(
            "the Denrei daemon is not running ({})",
            paths.socket.display()
        )
    })?;
    if denrei_daemon::control::peer_uid(&stream) != Some(denrei_daemon::control::my_uid()) {
        anyhow::bail!("{} is served by another user", paths.socket.display());
    }
    Ok(stream)
}

fn cli_request(
    paths: &Paths,
    cmd: &str,
    args: Value,
) -> anyhow::Result<(Option<Value>, Option<String>)> {
    cli_request_waiting(paths, cmd, args, Duration::from_secs(10))
}

/// A CLI request whose answer may take up to `timeout`.
fn cli_request_waiting(
    paths: &Paths,
    cmd: &str,
    args: Value,
    timeout: Duration,
) -> anyhow::Result<(Option<Value>, Option<String>)> {
    let stream = connect_daemon(paths)?;
    stream.set_read_timeout(Some(timeout))?;
    let mut w = stream.try_clone()?;
    let mut line = serde_json::to_vec(&LocalRequest::Cli {
        cmd: cmd.to_owned(),
        args,
    })?;
    line.push(b'\n');
    w.write_all(&line)?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply)?;
    match serde_json::from_str::<LocalReply>(reply.trim_end())
        .context("bad reply from the daemon")?
    {
        LocalReply::Result { output, message } => Ok((output, message)),
        _ => anyhow::bail!("unexpected reply from the daemon"),
    }
}

fn doctor(paths: &Paths) -> ExitCode {
    let mut ok = true;
    let mut check = |name: &str, result: Result<String, String>| match result {
        Ok(detail) => println!("ok    {name}: {detail}"),
        Err(detail) => {
            ok = false;
            println!("FAIL  {name}: {detail}");
        }
    };
    check(
        "config",
        Config::load(&paths.config_file)
            .map(|_| paths.config_file.display().to_string())
            .map_err(|e| format!("{e:#}")),
    );
    let ping = cli_request(paths, "ping", json!({}));
    check(
        "daemon",
        ping.as_ref()
            .map(|(out, _)| {
                let v = out
                    .as_ref()
                    .and_then(|o| o.get("version").and_then(Value::as_str))
                    .unwrap_or_default();
                format!("running {v} at {}", paths.socket.display())
            })
            .map_err(|e| format!("{e:#}; start it with `denrei daemon`")),
    );
    // Only the user may use denrei's directories and files. A signed build keeps the host
    // keys in the keychain: files left there are moved in at the daemon's next start.
    let signed = matches!(
        denrei_daemon::codesign::own(),
        denrei_daemon::codesign::Signature::Team { .. }
    );
    for (name, result) in paths.mode_report(!signed) {
        check(&name, result);
    }
    if signed
        && ["host_sign.pem", "host_box.pem"]
            .iter()
            .any(|f| std::fs::symlink_metadata(paths.data.join(f)).is_ok())
    {
        println!(
            "WARN  host keys: still in files in {}; the daemon moves them into the keychain at its start",
            paths.data.display()
        );
    }
    // Who may pair and make the app's requests. An unsigned build (cargo) has no app to
    // check peers against: a warning, not a failure.
    if let Ok((Some(out), _)) = &ping
        && let Some(detail) = out.pointer("/peers/detail").and_then(Value::as_str)
    {
        match out.pointer("/peers/check").and_then(Value::as_str) {
            Some("app") => check("control socket", Ok(detail.to_owned())),
            Some("unavailable") => check("control socket", Err(detail.to_owned())),
            _ => println!("WARN  control socket: {detail}"),
        }
    }
    if Config::load(&paths.config_file).is_ok_and(|c| c.transport.local) {
        check(
            "local path",
            local_port(paths)
                .map(|port| format!("listening on TCP port {port}"))
                .map_err(|e| format!("{e:#}; see the daemon log")),
        );
    }
    // Not a failure: without it, the local path still works.
    if let Ok((Some(out), message)) = cli_request(paths, "internet", json!({})) {
        let message = message.unwrap_or_default();
        let enabled = out.get("enabled").and_then(Value::as_bool) == Some(true);
        let last = out
            .pointer("/last/result")
            .and_then(Value::as_str)
            .unwrap_or("connected");
        // The running daemon's word, not the file's: a change waits for a restart.
        if out.get("reason").and_then(Value::as_str) == Some("local network only") {
            println!(
                "ok    internet path: off; this Mac uses the local network only (transport.internet)"
            );
        } else if enabled
            && last == "connected"
            && out.get("no_address").and_then(Value::as_bool) != Some(true)
        {
            println!("ok    internet path: {message}");
        } else if enabled {
            println!("WARN  internet path: {message}");
        } else {
            println!("WARN  internet path: {message}; only the local path works");
        }
    }
    // Not failures: what the daemon noted of devices since it started.
    if let Ok((Some(out), _)) = cli_request(paths, "status", json!({})) {
        use denrei_daemon::engine::TooOld;
        for o in out
            .get("outdated")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let name = o.get("device").and_then(Value::as_str);
            let too_old = o
                .get("too_old")
                .and_then(Value::as_str)
                .and_then(TooOld::parse);
            if let (Some(name), Some(too_old)) = (name, too_old) {
                println!("WARN  device revisions: {}", too_old.describe(name));
            }
        }
    }
    for (name, args) in [("claude", ["--version"]), ("codex", ["--version"])] {
        let r = std::process::Command::new(name).args(args).output();
        match r {
            Ok(o) if o.status.success() => println!(
                "ok    {name}: {}",
                String::from_utf8_lossy(&o.stdout).trim()
            ),
            _ => println!("-     {name}: not found on PATH"),
        }
    }
    // Not failures: a plugin of denrei's that is still there does nothing.
    for p in denrei_daemon::plugins::installed(&denrei_daemon::launch::Locations::from_env()) {
        println!("WARN  {}: {}", p.name(), p.describe());
    }
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn end_takes_a_session_or_all_of_them_said_so() {
        let parse = |args: &[&str]| match Cli::try_parse_from(args).map(|c| c.command) {
            Ok(Cmd::End(EndArgs { session, all })) => Some((session, all)),
            _ => None,
        };
        assert_eq!(
            parse(&["denrei", "end", "claude:u"]),
            Some((Some("claude:u".into()), false))
        );
        assert_eq!(parse(&["denrei", "end", "--all"]), Some((None, true)));
        // Its other name, and never all of them unsaid.
        assert_eq!(
            parse(&["denrei", "off", "u"]),
            Some((Some("u".into()), false))
        );
        for args in [
            &["denrei", "end"][..],
            &["denrei", "off"],
            &["denrei", "end", "u", "--all"],
        ] {
            assert_eq!(parse(args), None, "{args:?}");
        }
    }

    #[test]
    fn resume_takes_a_conversation_and_an_interrupt() {
        let parse = |args: &[&str]| match Cli::try_parse_from(args).map(|c| c.command) {
            Ok(Cmd::Resume {
                conversation,
                interrupt,
            }) => Some((conversation, interrupt)),
            _ => None,
        };
        assert_eq!(parse(&["denrei", "resume"]), Some((None, false)));
        assert_eq!(
            parse(&["denrei", "resume", "2"]),
            Some((Some("2".into()), false))
        );
        assert_eq!(
            parse(&["denrei", "resume", "--interrupt", "claude:u"]),
            Some((Some("claude:u".into()), true))
        );
        assert_eq!(parse(&["denrei", "resume", "1", "2"]), None);
    }
}
