//! The `rca` binary: daemon, hook client and CLI.

mod devclient;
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
        Cmd::DevClient { history, raw } => {
            runtime()?.block_on(devclient::run(devclient::Options { history, raw }))?;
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

async fn shutdown_signal() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("signal handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}

fn cli_request(
    paths: &Paths,
    cmd: &str,
    args: Value,
) -> anyhow::Result<(Option<Value>, Option<String>)> {
    let stream = UnixStream::connect(&paths.socket)
        .with_context(|| format!("the rca daemon is not running ({})", paths.socket.display()))?;
    if rca_daemon::control::peer_uid(&stream) != Some(rca_daemon::control::my_uid()) {
        anyhow::bail!("{} is served by another user", paths.socket.display());
    }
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
        LocalReply::Deliver { .. } => anyhow::bail!("unexpected reply from the daemon"),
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
