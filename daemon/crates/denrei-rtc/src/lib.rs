//! The internet path of denrei: WebRTC data channels on str0m, below frames
//! (docs/spec/04-transport.md#denrei-rtc, docs/adr/0012-webrtc-with-str0m.md).
//!
//! An [`Rtc`] instance runs its attempts on one thread. Each attempt owns its UDP sockets,
//! its gathering, one str0m session and its timers, and carries frames: the callers own the
//! signaling and the channel on top. The daemon uses this crate directly; the iOS app links it
//! as a static library through the C ABI in [`ffi`] (`include/denrei_rtc.h`).

mod attempt;
mod config;
mod dns;
pub mod ffi;
mod guard;
mod iface;
mod net;
mod portmap;
mod stun;
mod worker;

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

pub use config::{Config, DEFAULT_STUN, StunServer};
pub use denrei_proto::rtc::Ice;

use worker::Shared;

/// Which side of the attempt this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// ICE controlling at start, DTLS and SCTP client.
    Device,
    /// ICE controlled at start, DTLS and SCTP server.
    Host,
}

/// An attempt's id: never reused within the process.
pub type AttemptId = u64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub attempt: AttemptId,
    pub kind: EventKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventKind {
    /// Gathering ended: the compact `ice` object, as JSON.
    Gathered(String),
    /// The data channel is open; the selected pair, for status and diagnostics.
    Open(String),
    /// One reassembled frame payload.
    Frame(Vec<u8>),
    /// The first `n` frames queued on the attempt have been handed to SCTP whole.
    Written(u64),
    /// The attempt ended. Nothing follows for it.
    Closed { reason: Reason, detail: String },
    /// The instance stopped (attempt 0). Its last event.
    Released,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    NotConnected,
    Fingerprint,
    Disconnected,
    PeerClosed,
    Protocol,
    Flooding,
    SendQueueFull,
    NoCandidates,
    Internal,
    Local,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::NotConnected => "not_connected",
            Reason::Fingerprint => "fingerprint",
            Reason::Disconnected => "disconnected",
            Reason::PeerClosed => "peer_closed",
            Reason::Protocol => "protocol",
            Reason::Flooding => "flooding",
            Reason::SendQueueFull => "send_queue_full",
            Reason::NoCandidates => "no_candidates",
            Reason::Internal => "internal",
            Reason::Local => "local",
        }
    }
}

/// Why a call changed nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// The instance is closing, or the attempt is closed or unknown.
    #[error("closed")]
    Closed,
    /// The command queue is full.
    #[error("busy")]
    Busy,
    /// The argument breaks a limit: a malformed `ice`, a frame above 512 KiB.
    #[error("invalid argument")]
    Invalid,
    /// The call doesn't fit the attempt's state: a second `apply_remote`, `send` before open.
    #[error("refused in this state")]
    Refused,
    /// A panic stopped the instance; only dropping it still acts.
    #[error("poisoned")]
    Poisoned,
}

/// One `denrei-rtc` instance and its thread. Dropping it closes every attempt (`local`) and
/// stops the thread, which then delivers [`EventKind::Released`].
pub struct Rtc {
    shared: Arc<Shared>,
}

impl Rtc {
    /// Starts an instance whose events arrive on the returned channel.
    pub fn new(config: Config) -> std::io::Result<(Rtc, mpsc::Receiver<Event>)> {
        let (tx, rx) = mpsc::channel();
        let rtc = Rtc::with_sink(config, move |e| {
            let _ = tx.send(e);
        })?;
        Ok((rtc, rx))
    }

    /// Starts an instance that hands every event to `sink`, on the instance's thread.
    pub fn with_sink(
        config: Config,
        sink: impl FnMut(Event) + Send + 'static,
    ) -> std::io::Result<Rtc> {
        Ok(Rtc {
            shared: worker::spawn(config, Box::new(sink))?,
        })
    }

    #[cfg(test)]
    pub(crate) fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    /// Starts an attempt and returns its id. The attempt closes with `not_connected` unless its
    /// channel opens within `open_within`.
    ///
    /// The id is published as the call returns: the instance's thread may deliver an event for
    /// it a moment before the calling thread has the return value. That is invisible to a
    /// caller that reads [`Rtc::new`]'s channel on the same thread; a caller whose sink or
    /// reader runs elsewhere and routes events by id uses [`Rtc::begin_with`], which hands
    /// over the id before any event.
    pub fn begin(&self, role: Role, open_within: Duration) -> Result<AttemptId, Error> {
        self.begin_with(role, open_within, |_| {})
    }

    /// [`Rtc::begin`], handing the id to `publish` first: no event for the attempt reaches the
    /// sink until `publish` has returned, as the C ABI's `out_attempt` is written first.
    /// `publish` runs on the calling thread, under no lock of the instance. If it panics, the
    /// attempt is abandoned: it closes (`local`), no event for it is delivered, and the panic
    /// goes on to the caller.
    pub fn begin_with(
        &self,
        role: Role,
        open_within: Duration,
        publish: impl FnOnce(AttemptId),
    ) -> Result<AttemptId, Error> {
        self.shared.begin(role, open_within, publish)
    }

    /// Applies the peer's `ice` (checked against the limits of 05-protocol) and starts ICE,
    /// DTLS and SCTP. `open_within` can only make the deadline earlier. Once per attempt.
    pub fn apply_remote(
        &self,
        attempt: AttemptId,
        ice: &Ice,
        open_within: Duration,
    ) -> Result<(), Error> {
        self.shared.apply_remote(attempt, ice, open_within)
    }

    /// Queues one frame payload (at most 512 KiB) on an open attempt.
    pub fn send(&self, attempt: AttemptId, frame: Vec<u8>) -> Result<(), Error> {
        self.shared.send(attempt, frame)
    }

    /// The caller has taken the next `n` frames delivered on the attempt.
    pub fn consumed(&self, attempt: AttemptId, n: u32) -> Result<(), Error> {
        self.shared.consumed(attempt, n)
    }

    /// Closes the attempt (`local`). Works when the command queue is full.
    pub fn close(&self, attempt: AttemptId) -> Result<(), Error> {
        self.shared.close(attempt)
    }

    /// Interface names in the order the platform prefers them (on iOS, `NWPathMonitor`'s),
    /// for later attempts.
    pub fn set_interfaces(&self, names: Vec<String>) -> Result<(), Error> {
        self.shared.set_interfaces(names)
    }
}

impl Drop for Rtc {
    fn drop(&mut self) {
        self.shared.shutdown();
    }
}
