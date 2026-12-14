//! The `rca` binary: daemon, hook client and CLI.

mod devclient;
mod devrelay;
mod hook;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context;
use clap::{Parser, Subcommand, ValueEnum};
use rca_daemon::config::Config;
use rca_daemon::control::{LocalReply, LocalRequest};
use rca_daemon::paths::Paths;
use rca_daemon::util::printable;
use rca_proto::Agent;
use serde_json::{Value, json};

#[derive(Parser)]
#[command(
    name = "rca",
    version,
    about = "Remote control for Claude Code and Codex sessions from your own devices"
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Clone, Copy, ValueEnum)]
enum AgentArg {
    Claude,
    Codex,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the daemon in the foreground.
    Daemon,
    /// Hook client, run by the agent plugins. Reads the hook input from stdin.
    Hook {
        #[arg(long, value_enum, default_value = "claude")]
        agent: AgentArg,
        /// Hook event name, e.g. Stop.
        event: String,
    },
    /// Show the daemon and its sessions.
    Status,
    /// Turn rc off for a session (by id or id suffix), or for all connected sessions.
    Off { session: Option<String> },
    /// Development client that stands in for the phone, over the local socket.
    DevClient {
        /// Show this many recent events of each session at start.
        #[arg(long, default_value_t = 20)]
        history: i64,
        /// Print every event as JSON.
        #[arg(long)]
        raw: bool,
        /// Connect over the relay as the paired dev device (see --pair).
        #[arg(long)]
        relay: bool,
        /// Pair this terminal as a device from a pairing link printed by rca pair, then exit.
        #[arg(long, value_name = "LINK")]
        pair: Option<String>,
        /// Device name to pair with.
        #[arg(long, default_value = "dev-client")]
        name: String,
    },
    /// Create the host keys and point the daemon at your relay.
    Init {
        /// Base URL of your relay, e.g. https://rca-relay.<you>.workers.dev
        #[arg(long)]
        relay: String,
    },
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
    let cli = Cli::parse();
    match cli.command {
        Cmd::Hook { agent, event } => {
            let agent = match agent {
                AgentArg::Claude => Agent::Claude,
                AgentArg::Codex => Agent::Codex,
            };
            ExitCode::from(hook::run(agent, &event) as u8)
        }
        other => match run(other) {
            Ok(code) => code,
            Err(e) => {
                eprintln!("rca: {e:#}");
                ExitCode::FAILURE
            }
        },
    }
}

fn runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?)
}

fn run(cmd: Cmd) -> anyhow::Result<ExitCode> {
    let paths = Paths::from_env();
    match cmd {
        Cmd::Daemon => {
            tracing_subscriber::fmt()
                .with_env_filter(
                    tracing_subscriber::EnvFilter::try_from_env("RCA_LOG")
                        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
                )
                .with_writer(std::io::stderr)
                .init();
            let cfg = Config::load(&paths.config_file)?;
            runtime()?.block_on(rca_daemon::run(&paths, cfg, shutdown_signal()))?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Status => {
            let (output, message) = cli_request(&paths, "status", json!({}))?;
            let _ = output;
            print!("{}", message.unwrap_or_default());
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Off { session } => {
            let (_, message) = cli_request(&paths, "off", json!({"session": session}))?;
            println!("{}", message.unwrap_or_default());
            Ok(ExitCode::SUCCESS)
        }
        Cmd::DevClient {
            history,
            raw,
            relay,
            pair,
            name,
        } => {
            if let Some(link) = pair {
                runtime()?.block_on(devrelay::pair(&paths.data, &link, &name))?;
                return Ok(ExitCode::SUCCESS);
            }
            let rt = runtime()?;
            let result = rt.block_on(devclient::run(devclient::Options {
                history,
                raw,
                relay,
            }));
            // Reading stdin blocks a runtime thread that never ends on its own: don't wait
            // for it when the connection ends first.
            rt.shutdown_background();
            result?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Init { relay } => init(&paths, &relay),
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
                eprintln!("rca: {text}");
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
        Cmd::Hook { .. } => unreachable!("handled in main"),
    }
}

/// `rca init --relay <url>`: host keys and the relay URL in the config.
fn init(paths: &Paths, relay: &str) -> anyhow::Result<ExitCode> {
    let url = url::Url::parse(relay).context("--relay must be a URL")?;
    anyhow::ensure!(
        matches!(url.scheme(), "https" | "http"),
        "--relay must be an https:// URL"
    );
    anyhow::ensure!(
        url.username().is_empty() && url.password().is_none(),
        "--relay must not contain credentials"
    );
    let relay = relay.trim_end_matches('/');
    rca_daemon::control::ensure_private_dir(&paths.data)?;
    let keys = match rca_daemon::keys::HostKeys::load(&paths.data)? {
        Some(k) => {
            println!("host keys already exist in {}", paths.data.display());
            k
        }
        None => {
            let k = rca_daemon::keys::HostKeys::create(&paths.data)?;
            println!("created host keys in {}", paths.data.display());
            k
        }
    };
    let cfg = Config::load(&paths.config_file)?;
    match cfg.relay_url.as_deref() {
        Some(existing) if existing.trim_end_matches('/') == relay => {}
        Some(existing) => anyhow::bail!(
            "{} already points at {existing}; edit relay.url there to change it",
            paths.config_file.display()
        ),
        None => {
            let text = std::fs::read_to_string(&paths.config_file).unwrap_or_default();
            anyhow::ensure!(
                !text.lines().any(|l| l.trim() == "[relay]"),
                "{} has a [relay] section without url; add url = \"{relay}\" there",
                paths.config_file.display()
            );
            if let Some(dir) = paths.config_file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let mut text = text;
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&format!("\n[relay]\nurl = \"{relay}\"\n"));
            Config::parse(&text).context("the updated config would be invalid")?;
            std::fs::write(&paths.config_file, text)?;
            println!("wrote relay.url to {}", paths.config_file.display());
        }
    }
    println!(
        "\nhost id: {id}\n\nAllow this host on your relay, then restart the daemon:\n\n    cd relay && echo {id} | npx wrangler secret put RCA_HOSTS\n",
        id = keys.id_text()
    );
    Ok(ExitCode::SUCCESS)
}

/// `rca pair`: shows the QR code and asks for the confirmation.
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
                        "Scan this with the rca app (valid for {} minutes):\n\n{art}\n",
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
                LocalReply::PairDone { ok, message } => {
                    let message = printable(&message);
                    if ok {
                        println!("{message}");
                        return Ok(ExitCode::SUCCESS);
                    }
                    eprintln!("\nrca: {message}");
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
    let stream = UnixStream::connect(&paths.socket)
        .with_context(|| format!("the rca daemon is not running ({})", paths.socket.display()))?;
    if rca_daemon::control::peer_uid(&stream) != Some(rca_daemon::control::my_uid()) {
        anyhow::bail!("{} is served by another user", paths.socket.display());
    }
    Ok(stream)
}

fn cli_request(
    paths: &Paths,
    cmd: &str,
    args: Value,
) -> anyhow::Result<(Option<Value>, Option<String>)> {
    let stream = connect_daemon(paths)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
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
    check(
        "daemon",
        cli_request(paths, "ping", json!({}))
            .map(|(out, _)| {
                let v = out
                    .and_then(|o| o.get("version").and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_default();
                format!("running {v} at {}", paths.socket.display())
            })
            .map_err(|e| format!("{e:#}; start it with `rca daemon`")),
    );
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
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    println!(
        "info  rca binary: {exe} (the plugin's hook launcher must find it: RCA_BIN, PATH, ~/.cargo/bin, ~/.local/bin, /opt/homebrew/bin or /usr/local/bin)"
    );
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
