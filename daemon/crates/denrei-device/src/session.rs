//! The channel's exchanges on a new transport: the handshake, and a resumption
//! (docs/spec/06-security.md#channel-resumption).

use std::sync::Arc;
use std::time::Duration;

use denrei_proto::ProtoError;
use denrei_proto::handshake::{
    Channel, DeviceAuth, DeviceHandshake, DeviceResume, Ephemeral, Mode,
};
use denrei_proto::ids::{Id, id_of};
use denrei_proto::rng::OsRng;
use p256::ecdsa::VerifyingKey;
use rand_core::Rng;
use tokio::sync::Mutex;
use tokio::time::{Instant, timeout_at};

use crate::Keys;
use crate::fail::Fail;
use crate::pipe::Pipe;

pub(crate) const HANDSHAKE: Duration = Duration::from_secs(5);

/// A channel without a transport, to be resumed. The candidates of a race share it: one
/// resumption runs at a time.
pub(crate) type Kept = Arc<Mutex<Option<Channel>>>;

/// What a candidate transport gave.
pub(crate) enum Made {
    /// A new channel, before `hello`.
    New(Pipe, Box<Channel>),
    /// The kept channel moved to it; the records from this seq on are to go again.
    Resumed(Pipe, u64),
}

async fn answer(pipe: &mut Pipe, deadline: Instant) -> Result<Vec<u8>, Fail> {
    timeout_at(deadline, pipe.recv())
        .await
        .map_err(|_| Fail::timeout("the Mac's handshake"))?
}

/// How a resumption failed.
pub(crate) enum NotResumed {
    /// The Mac doesn't keep the channel: a handshake may follow on the same transport.
    Refused,
    /// The channel can't go on.
    Over(Fail),
    /// The channel stays, for another transport. `switched`: `r3` went out, so the one it was
    /// on no longer carries it.
    Failed { why: Fail, switched: bool },
}

pub(crate) async fn resume(
    channel: &Channel,
    device: Id,
    pipe: &mut Pipe,
    deadline: Instant,
) -> Result<u64, NotResumed> {
    let failed = |switched| move |why| NotResumed::Failed { why, switched };
    let mut n_d = [0u8; 32];
    OsRng.fill_bytes(&mut n_d);
    let (start, r1) = DeviceResume::start(channel, device, n_d);
    pipe.send(r1).await.map_err(failed(false))?;
    let r2 = answer(pipe, deadline).await.map_err(failed(false))?;
    let (r3, next, confirm) = match start.finish(channel, &r2) {
        Ok(r) => r,
        Err(ProtoError::Aborted(_)) => return Err(NotResumed::Refused),
        Err(e @ ProtoError::ResumePoint) => return Err(NotResumed::Over(e.into())),
        Err(e) => return Err(failed(false)(e.into())),
    };
    pipe.send(r3).await.map_err(failed(true))?;
    let r4 = answer(pipe, deadline).await.map_err(failed(true))?;
    confirm
        .check(channel, &r4)
        .map_err(|e| failed(true)(e.into()))?;
    Ok(next)
}

pub(crate) async fn handshake(
    mode: Mode,
    host: VerifyingKey,
    keys: &Keys,
    ticket: Option<&[u8; 32]>,
    pipe: &mut Pipe,
    deadline: Instant,
) -> Result<Box<Channel>, Fail> {
    let (hs, m1) = DeviceHandshake::start(mode, host, keys.id(), Ephemeral::random(&mut OsRng));
    pipe.send(m1).await?;
    let m2 = answer(pipe, deadline).await?;
    let auth = match ticket {
        Some(t) => DeviceAuth::Ticket(t),
        None => DeviceAuth::Key(&*keys.signer),
    };
    // The key store may take a while.
    let (m3, channel) = tokio::task::block_in_place(|| hs.finish(&m2, auth))?;
    pipe.send(m3).await?;
    Ok(Box::new(channel))
}

/// Resumes the kept channel over `pipe` if there is one, and otherwise, or once the Mac has
/// refused it, makes a new one within the same 5 s.
pub(crate) async fn establish(
    host: VerifyingKey,
    keys: &Keys,
    mut pipe: Pipe,
    kept: &Kept,
) -> Result<Made, Fail> {
    let deadline = Instant::now() + HANDSHAKE;
    {
        let mut kept = timeout_at(deadline, kept.lock())
            .await
            .map_err(|_| Fail::timeout("the Mac's resumption"))?;
        if let Some(channel) = kept.as_ref() {
            match resume(channel, id_of(&keys.signer.public()), &mut pipe, deadline).await {
                Ok(next) => return Ok(Made::Resumed(pipe, next)),
                Err(NotResumed::Refused) => *kept = None,
                Err(NotResumed::Over(why)) => {
                    *kept = None;
                    return Err(why);
                }
                Err(NotResumed::Failed { why, .. }) => return Err(why),
            }
        }
    }
    let channel = handshake(Mode::Device, host, keys, None, &mut pipe, deadline).await?;
    Ok(Made::New(pipe, channel))
}
