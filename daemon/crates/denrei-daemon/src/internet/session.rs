//! The data channel of an open attempt as a transport for [`PeerTask`], next to TCP.
//!
//! Frames from the channel go into the peer's bounded queue, and each is reported consumed
//! to `denrei-rtc` only once it is there; a peer that doesn't keep up stops the consuming, and
//! `denrei-rtc` ends an attempt whose peer goes on sending. Frames to the channel are queued
//! on the attempt while fewer than [`SEND_WINDOW`] wait for SCTP; a frame whose writing
//! commits something counts as written once SCTP has it whole.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use denrei_rtc::AttemptId;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, timeout, timeout_at};

use super::Backend;
use crate::channels::Moved;
use crate::link::{Expect, HANDSHAKE_TIMEOUT, LinkCtx, Out, PEER_QUEUE, PeerTask};

/// A channel that hears nothing for this long is closed (as on the local path).
pub(super) const SILENCE: Duration = Duration::from_secs(45);
/// Time to hand one frame to SCTP.
pub(super) const WRITE_TIMEOUT: Duration = Duration::from_secs(20);
/// Frames queued on the attempt and not yet handed to SCTP, at most: well below the
/// attempt's own queue, which closes the attempt when it fills.
pub(super) const SEND_WINDOW: u64 = 128;
/// `denrei-rtc`'s command queue was full: try again this soon.
const BUSY_RETRY: Duration = Duration::from_millis(5);

/// Runs the channel of attempt `id` until it ends, then closes the attempt.
pub(super) async fn run(
    ctx: Arc<LinkCtx>,
    rtc: Arc<dyn Backend>,
    id: AttemptId,
    expect: Expect,
    frames: mpsc::UnboundedReceiver<Vec<u8>>,
    written: watch::Receiver<u64>,
) {
    /// Closes the attempt however the task ends, aborted included.
    struct CloseOnDrop(Arc<dyn Backend>, AttemptId);
    impl Drop for CloseOnDrop {
        fn drop(&mut self) {
            self.0.close(self.1);
        }
    }
    let _close = CloseOnDrop(rtc.clone(), id);

    let (in_tx, in_rx) = mpsc::channel(PEER_QUEUE);
    let (out_tx, out_rx) = mpsc::channel(PEER_QUEUE);
    let moved = Moved::default();
    let peer = PeerTask {
        ctx,
        out: out_tx,
        moved: moved.clone(),
        // The handshake must finish within 5 s of `open`.
        deadline: Instant::now() + HANDSHAKE_TIMEOUT,
        unauthenticated: None,
        register: None,
        expect: Some(expect),
    };
    // When the attempt closes its frames end, and the peer sees the end of input.
    let reader = async {
        match forward(rtc.as_ref(), id, frames, in_tx).await {
            Ok(()) => std::future::pending::<anyhow::Error>().await,
            Err(e) => e,
        }
    };
    let session = async {
        let mut writer = std::pin::pin!(write_frames(rtc.as_ref(), id, out_rx, written, moved));
        tokio::select! {
            r = peer.run(in_rx) => {
                // What the peer queued last (a refusal, a final answer) still goes out.
                let _ = timeout(WRITE_TIMEOUT, &mut writer).await;
                r
            }
            r = &mut writer => r.and(Err(anyhow::anyhow!("the attempt closed"))),
        }
    };
    tokio::select! {
        r = session => if let Err(e) = r {
            tracing::debug!(attempt = id, error = %format!("{e:#}"), "internet connection ended");
        },
        e = reader => {
            tracing::debug!(attempt = id, error = %format!("{e:#}"), "internet connection read failed");
        }
    }
}

/// Moves frames into the peer's queue, reporting each consumed once it is there. Fails
/// when nothing was heard for [`SILENCE`].
async fn forward(
    rtc: &dyn Backend,
    id: AttemptId,
    mut frames: mpsc::UnboundedReceiver<Vec<u8>>,
    tx: mpsc::Sender<Vec<u8>>,
) -> anyhow::Result<()> {
    loop {
        let frame = timeout(SILENCE, frames.recv())
            .await
            .with_context(|| format!("silent for {}s", SILENCE.as_secs()))?;
        let Some(frame) = frame else {
            return Ok(());
        };
        if tx.send(frame).await.is_err() {
            return Ok(());
        }
        let _ = rtc.consumed(id, 1);
    }
}

/// Waits until SCTP has taken frames up to `upto`. Fails when the attempt closed.
pub(super) async fn written_up_to(
    written: &mut watch::Receiver<u64>,
    upto: u64,
) -> anyhow::Result<()> {
    loop {
        if *written.borrow_and_update() >= upto {
            return Ok(());
        }
        written
            .changed()
            .await
            .map_err(|_| anyhow::anyhow!("the attempt closed"))?;
    }
}

/// Queues one frame on the attempt, retrying while `denrei-rtc`'s command queue is full.
pub(super) async fn queue(
    rtc: &dyn Backend,
    id: AttemptId,
    frame: Vec<u8>,
    by: Instant,
    moved: &Moved,
) -> anyhow::Result<()> {
    loop {
        // A frame for a channel that moved away isn't sent any more.
        if moved.is_set() {
            return Ok(());
        }
        match rtc.send(id, frame.clone()) {
            Ok(()) => return Ok(()),
            Err(denrei_rtc::Error::Busy) if Instant::now() < by => {
                tokio::time::sleep(BUSY_RETRY).await;
            }
            Err(e) => bail!("cannot send on the attempt: {e}"),
        }
    }
}

async fn write_frames(
    rtc: &dyn Backend,
    id: AttemptId,
    mut rx: mpsc::Receiver<Out>,
    mut written: watch::Receiver<u64>,
    moved: Moved,
) -> anyhow::Result<()> {
    let mut queued: u64 = 0;
    while let Some(out) = rx.recv().await {
        // The channel moved to another transport: what is still queued is dropped.
        if moved.is_set() {
            break;
        }
        match out {
            Out::Frame(frame) => {
                let by = Instant::now() + WRITE_TIMEOUT;
                let room = written_up_to(&mut written, (queued + 1).saturating_sub(SEND_WINDOW));
                timeout_at(by, room).await.context("a write stalled")??;
                if moved.is_set() {
                    break;
                }
                queue(rtc, id, frame, by, &moved).await?;
                queued += 1;
            }
            Out::Commit {
                frame,
                deadline,
                then,
                done,
            } => {
                // Its sender gave up: dropping `then` undoes what it would commit, and the
                // attempt closes rather than send the frame.
                anyhow::ensure!(
                    !done.is_closed() && Instant::now() < deadline,
                    "a final answer was not written in time"
                );
                let room = written_up_to(&mut written, (queued + 1).saturating_sub(SEND_WINDOW));
                timeout_at(deadline, room)
                    .await
                    .context("a final answer stalled")??;
                queue(rtc, id, frame, deadline, &moved).await?;
                queued += 1;
                timeout_at(deadline, written_up_to(&mut written, queued))
                    .await
                    .context("a final answer stalled")??;
                then();
                let _ = done.send(());
            }
        }
    }
    // The last frames reach SCTP before the attempt closes, unless the channel moved away.
    if !moved.is_set() {
        let _ = timeout(WRITE_TIMEOUT, written_up_to(&mut written, queued)).await;
    }
    Ok(())
}
