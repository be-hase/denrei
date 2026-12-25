//! The app-server a Codex side chat runs on: one of the daemon's own, a `codex app-server` on
//! its pipes, with the side chat's limits as its command line, which no configuration file
//! overrides. So its configuration can be read back (`config/read` says nothing of a thread's
//! own), and what the side chat runs ends with it, whatever it was doing.

use std::future::Future;
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;

use denrei_proto::{Agent, Text};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::launch::Bins;
use crate::owned::codex::{Conn, Connector};

/// How long the app-server has to exit once its input is closed.
#[cfg(not(test))]
const EXIT_WAIT: Duration = Duration::from_secs(3);
#[cfg(test)]
const EXIT_WAIT: Duration = Duration::from_millis(300);

pub struct Server {
    pub bins: Bins,
}

impl Connector for Server {
    fn connect(&self, cwd: String) -> Pin<Box<dyn Future<Output = Result<Conn, Text>> + Send>> {
        let bin = self.bins.get(Agent::Codex);
        Box::pin(async move {
            let Some(bin) = bin else {
                return Err(Text::command_not_found("codex"));
            };
            let mut cmd = tokio::process::Command::new(&bin);
            cmd.arg("app-server")
                .args(super::codex::arguments())
                .current_dir(&cwd)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .process_group(0);
            crate::agent_env::give(&mut cmd);
            crate::paths::user_umask(&mut cmd);
            let mut child = cmd
                .spawn()
                .map_err(|e| Text::plain(format!("codex: {e}")))?;
            let (Some(mut input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
                return Err(Text::it_failed());
            };
            let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
            let (in_tx, in_rx) = mpsc::unbounded_channel::<String>();
            // Not killed as this is dropped (the daemon stops): its input closes then, on which
            // it ends its commands, which are in groups of their own, and exits.
            tokio::spawn(async move {
                let mut lines = BufReader::new(output).lines();
                loop {
                    tokio::select! {
                        l = lines.next_line() => match l {
                            Ok(Some(l)) => {
                                if in_tx.send(l).is_err() {
                                    break;
                                }
                            }
                            _ => break,
                        },
                        m = out_rx.recv() => {
                            let Some(mut m) = m else { break };
                            m.push('\n');
                            if input.write_all(m.as_bytes()).await.is_err() {
                                break;
                            }
                        }
                    }
                }
                drop(in_tx);
                drop(input);
                if tokio::time::timeout(EXIT_WAIT, child.wait()).await.is_err() {
                    tracing::warn!("a side chat's app-server didn't exit; ending it");
                    if let Some(pid) = child.id().and_then(|p| libc::pid_t::try_from(p).ok()) {
                        // SAFETY: killpg only sends a signal; the leader isn't reaped yet.
                        unsafe { libc::killpg(pid, libc::SIGKILL) };
                    }
                    let _ = child.wait().await;
                }
            });
            Ok(Conn {
                tx: out_tx,
                rx: in_rx,
            })
        })
    }
}
