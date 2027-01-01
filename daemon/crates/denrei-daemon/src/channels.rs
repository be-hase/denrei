//! Channels kept for resumption (docs/spec/06-security.md#channel-resumption).
//!
//! Each device channel registers here when it is made. While it lives a device can move it
//! to another transport; without one it is kept for [`RESUME_WINDOW`]. Removing a channel's
//! entry ends the channel: its task sees its end signal and stops.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use denrei_proto::handshake::Channel;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

use crate::link::Out;

/// How long a channel without a transport is kept.
pub const RESUME_WINDOW: Duration = Duration::from_secs(600);
/// Channels of one device kept without a transport, at most.
pub const MAX_DETACHED: usize = 4;

/// Set on a connection when a resumption moves its channel to another: its writer then
/// writes nothing more, whatever is still queued for it.
#[derive(Debug, Clone, Default)]
pub struct Moved(Arc<AtomicBool>);

impl Moved {
    pub fn set(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_set(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// A transport handed to a channel by a resumption.
pub struct Attach {
    pub rx: mpsc::Receiver<Vec<u8>>,
    pub out: mpsc::Sender<Out>,
    /// Dropped when the channel lets the transport go.
    pub release: oneshot::Sender<()>,
    /// The connection's, set when a later resumption moves the channel on.
    pub moved: Moved,
    /// The resumption's deadline: a transport the channel's task takes up later is let go
    /// (the device gave it up), and the channel waits for another resumption.
    pub deadline: tokio::time::Instant,
    /// The device's `next_d`: where the records sent again start.
    pub next: u64,
    /// The resumption's `r4`, which the channel's task writes when it takes the transport,
    /// ahead of the records it sends again: once the device has it, the old transport is
    /// already let go.
    pub r4: Vec<u8>,
    /// The resumption's number; [`Channels::commit`] sets it.
    pub generation: u64,
}

/// What a resumption taken up too late leaves: see [`Channels::late`].
#[derive(Debug, PartialEq, Eq)]
pub enum Late {
    Superseded,
    Waiting(Instant),
}

/// Channel `id` is without a transport since `since`. When its device now has more than
/// [`MAX_DETACHED`] channels without one, the one that lost it first ends.
fn park(r: &mut Registry, id: &[u8; 16], since: Instant) {
    let Some(e) = r.by_id.get_mut(id) else {
        return;
    };
    e.detached_at = Some(since);
    let device = e.device.clone();
    let mut waiting: Vec<([u8; 16], Instant)> = r
        .by_id
        .iter()
        .filter(|(_, e)| e.device == device)
        .filter_map(|(k, e)| e.detached_at.map(|t| (*k, t)))
        .collect();
    if waiting.len() > MAX_DETACHED {
        waiting.sort_by_key(|(_, t)| *t);
        for (k, _) in waiting.iter().take(waiting.len() - MAX_DETACHED) {
            r.by_id.remove(k);
        }
    }
}

/// The kept channels of the daemon.
#[derive(Clone, Default)]
pub struct Channels(Arc<Mutex<Registry>>);

#[derive(Default)]
struct Registry {
    by_id: HashMap<[u8; 16], Entry>,
}

struct Entry {
    device: String,
    sign_key: Vec<u8>,
    added_at: i64,
    channel: Arc<Mutex<Channel>>,
    attach: mpsc::Sender<Attach>,
    /// Since when it has no transport.
    detached_at: Option<Instant>,
    /// A resumption moved it, and its task hasn't taken the new transport yet: the old one
    /// ending meanwhile doesn't detach it.
    adopting: bool,
    /// While adopting: since when it had no transport before the resumption, if it had
    /// none, so that a resumption taken up too late doesn't restart its window.
    detached_before: Option<Instant>,
    /// The number of the latest resumption answered, and of the latest that moved the
    /// channel: one answered before that can't move it any more.
    generation: u64,
    committed: u64,
    /// Dropped with the entry: the channel's end.
    _alive: watch::Sender<()>,
}

impl Entry {
    /// Since when it has had no transport, counting the time before a resumption that is
    /// on its way.
    fn waiting_since(&self) -> Option<Instant> {
        self.detached_at.or(self.detached_before)
    }
}

/// What a channel's task holds to be resumed, and to learn its end.
pub struct Membership {
    pub channels: Channels,
    pub id: [u8; 16],
    pub attach: mpsc::Receiver<Attach>,
    pub alive: watch::Receiver<()>,
}

impl Drop for Membership {
    fn drop(&mut self) {
        self.channels.remove(&self.id);
    }
}

/// The enrollment a channel was made with.
pub struct Enrollment<'a> {
    pub device: &'a str,
    pub sign_key: &'a [u8],
    pub added_at: i64,
}

impl Channels {
    fn lock(&self) -> MutexGuard<'_, Registry> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Keeps a new channel. Call it with the engine locked, right after the device was found
    /// still paired, as for [`crate::link::Register`].
    pub fn add(
        &self,
        id: [u8; 16],
        enrollment: Enrollment<'_>,
        channel: Arc<Mutex<Channel>>,
    ) -> Membership {
        let (attach_tx, attach) = mpsc::channel(4);
        let (alive_tx, alive) = watch::channel(());
        self.lock().by_id.insert(
            id,
            Entry {
                device: enrollment.device.to_owned(),
                sign_key: enrollment.sign_key.to_vec(),
                added_at: enrollment.added_at,
                channel,
                attach: attach_tx,
                detached_at: None,
                adopting: false,
                detached_before: None,
                generation: 0,
                committed: 0,
                _alive: alive_tx,
            },
        );
        Membership {
            channels: self.clone(),
            id,
            attach,
            alive,
        }
    }

    fn remove(&self, id: &[u8; 16]) {
        self.lock().by_id.remove(id);
    }

    /// A resumption of channel `id` starts, by the device `enrollment` names (still paired
    /// with it: call it with the engine locked): the channel and the number of this
    /// resumption. `None` if no such channel is kept; a channel of an earlier enrollment of
    /// the device ends.
    pub fn answer(
        &self,
        id: &[u8; 16],
        enrollment: Enrollment<'_>,
    ) -> Option<(Arc<Mutex<Channel>>, u64)> {
        let mut r = self.lock();
        let e = r.by_id.get_mut(id)?;
        if e.device != enrollment.device {
            return None;
        }
        if e.sign_key != enrollment.sign_key || e.added_at != enrollment.added_at {
            r.by_id.remove(id);
            return None;
        }
        if e.waiting_since()
            .is_some_and(|t| t.elapsed() > RESUME_WINDOW)
        {
            return None;
        }
        e.generation += 1;
        Some((e.channel.clone(), e.generation))
    }

    /// Hands channel `id`'s task the transport in `attach`, if no resumption answered after
    /// `generation` has moved it already, the channel is kept and within its window, and it
    /// was made with the device's current enrollment. Call it with the engine locked, after
    /// checking the device is still paired with `enrollment`. The task makes the move: it
    /// lets the old transport go, then writes `r4` and the records the device is missing
    /// ([`Channels::attached`]). Gives `attach` back when it wasn't handed over.
    pub fn commit(
        &self,
        id: &[u8; 16],
        generation: u64,
        enrollment: Enrollment<'_>,
        mut attach: Attach,
    ) -> Result<(), Attach> {
        attach.generation = generation;
        let mut r = self.lock();
        let Some(e) = r.by_id.get_mut(id) else {
            return Err(attach);
        };
        if generation <= e.committed
            || e.device != enrollment.device
            || e.sign_key != enrollment.sign_key
            || e.added_at != enrollment.added_at
            || e.waiting_since()
                .is_some_and(|t| t.elapsed() > RESUME_WINDOW)
        {
            return Err(attach);
        }
        if e.attach.capacity() == 0 || e.attach.is_closed() {
            return Err(attach);
        }
        match e.attach.try_send(attach) {
            Ok(()) => {
                // Kept from the first resumption on its way, if several are.
                e.detached_before = e.detached_before.or(e.detached_at.take());
                e.adopting = true;
                e.committed = generation;
                Ok(())
            }
            Err(mpsc::error::TrySendError::Full(a) | mpsc::error::TrySendError::Closed(a)) => {
                Err(a)
            }
        }
    }

    /// Channel `id`'s task takes the transport resumption `generation` moved it to:
    /// `Some(true)` if it is the latest, `Some(false)` if a later one moved the channel again
    /// (that transport is let go unused), `None` if the channel was ended meanwhile.
    pub fn attached(&self, id: &[u8; 16], generation: u64) -> Option<bool> {
        let mut r = self.lock();
        let e = r.by_id.get_mut(id)?;
        if generation < e.committed {
            return Some(false);
        }
        e.adopting = false;
        e.detached_before = None;
        e.detached_at = None;
        Some(true)
    }

    /// Channel `id`'s task took up resumption `generation` after its deadline: the device
    /// gave that transport up. Unless a later resumption is on its way (`Late::Superseded`:
    /// the task keeps its transport and takes that one next), the channel waits for
    /// another, without a transport since it lost the one it had (now, if `had_transport`)
    /// or since before the resumption. `None` if the channel was ended meanwhile.
    pub fn late(&self, id: &[u8; 16], generation: u64, had_transport: bool) -> Option<Late> {
        let mut r = self.lock();
        let e = r.by_id.get_mut(id)?;
        if generation < e.committed {
            return Some(Late::Superseded);
        }
        e.adopting = false;
        let since = match e.detached_before.take() {
            Some(t) if !had_transport => t,
            _ => Instant::now(),
        };
        park(&mut r, id, since);
        r.by_id.contains_key(id).then_some(Late::Waiting(since))
    }

    /// Channel `id` lost its transport. When the device now has more than
    /// [`MAX_DETACHED`] channels without one, the one that lost it first ends. False if
    /// the channel has a new transport on its way (the one that ended is an old one).
    pub fn detached(&self, id: &[u8; 16]) -> bool {
        let mut r = self.lock();
        let Some(e) = r.by_id.get_mut(id) else {
            return false;
        };
        if e.adopting {
            return false;
        }
        park(&mut r, id, Instant::now());
        true
    }

    /// Channel `id`'s window passed: it ends, unless a resumption moved it meanwhile.
    /// Returns whether it ended.
    pub fn expire(&self, id: &[u8; 16]) -> bool {
        let mut r = self.lock();
        match r.by_id.get(id) {
            Some(e) if e.detached_at.is_none() => false,
            _ => {
                r.by_id.remove(id);
                true
            }
        }
    }

    /// Ends channel `id` (it can't go on).
    pub fn end(&self, id: &[u8; 16]) {
        self.remove(id);
    }

    /// Ends every channel of `device`. Call it with the engine locked, right after the
    /// revocation.
    pub fn end_device(&self, device: &str) {
        self.lock().by_id.retain(|_, e| e.device != device);
    }

    /// Ends every channel (the daemon stops).
    pub fn end_all(&self) {
        self.lock().by_id.clear();
    }

    /// Kept channels, and how many of them have no transport.
    pub fn counts(&self) -> (usize, usize) {
        let r = self.lock();
        let detached = r.by_id.values().filter(|e| e.detached_at.is_some()).count();
        (r.by_id.len(), detached)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use denrei_proto::handshake::{
        DeviceAuth, DeviceHandshake, Ephemeral, HostCheck, HostHandshake, Mode,
    };
    use denrei_proto::ids::id_of;
    use denrei_proto::rng::OsRng;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::Generate;

    /// A device channel and its host side.
    pub(crate) fn channel_pair() -> (Channel, Channel) {
        let host = SigningKey::generate_from_rng(&mut OsRng);
        let device = SigningKey::generate_from_rng(&mut OsRng);
        let (d, m1) = DeviceHandshake::start(
            Mode::Device,
            *host.verifying_key(),
            id_of(device.verifying_key()),
            Ephemeral::random(&mut OsRng),
        );
        let (h, m2) = HostHandshake::respond(&host, &m1, Ephemeral::random(&mut OsRng)).unwrap();
        let (m3, dc) = d.finish(&m2, DeviceAuth::Key(&device)).unwrap();
        let hc = h
            .finish(&m3, HostCheck::Key(device.verifying_key()))
            .unwrap();
        (dc, hc)
    }

    fn enrollment(device: &str) -> Enrollment<'_> {
        Enrollment {
            device,
            sign_key: b"key",
            added_at: 1,
        }
    }

    fn attach() -> (Attach, oneshot::Receiver<()>) {
        let (_, rx) = mpsc::channel(1);
        let (out, _) = mpsc::channel(1);
        let (release, released) = oneshot::channel();
        (
            Attach {
                rx,
                out,
                release,
                moved: Moved::default(),
                deadline: tokio::time::Instant::now() + Duration::from_secs(5),
                next: 0,
                r4: Vec::new(),
                generation: 0,
            },
            released,
        )
    }

    /// A resumption taken up too late leaves the channel waiting with the window it had: a
    /// channel that had already lost its transport keeps the time it lost it.
    #[tokio::test]
    async fn a_late_resumption_keeps_the_window() {
        let channels = Channels::default();
        let (_, hc) = channel_pair();
        let _m = channels.add([1; 16], enrollment("d"), Arc::new(Mutex::new(hc)));
        let before = Instant::now();
        assert!(channels.detached(&[1; 16]));
        let after = Instant::now();
        let (_, g) = channels.answer(&[1; 16], enrollment("d")).unwrap();
        assert!(
            channels
                .commit(&[1; 16], g, enrollment("d"), attach().0)
                .is_ok()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
        let Some(Late::Waiting(since)) = channels.late(&[1; 16], g, false) else {
            panic!("waiting");
        };
        assert!(
            before <= since && since <= after,
            "the time it lost its transport"
        );
        assert_eq!(channels.counts(), (1, 1));
        // One that had a transport until then waits from now.
        let (_, g) = channels.answer(&[1; 16], enrollment("d")).unwrap();
        assert!(
            channels
                .commit(&[1; 16], g, enrollment("d"), attach().0)
                .is_ok()
        );
        let now = Instant::now();
        assert!(matches!(channels.late(&[1; 16], g, true), Some(Late::Waiting(t)) if t >= now));
    }

    #[tokio::test]
    async fn an_older_resumption_cant_move_a_channel_back() {
        let channels = Channels::default();
        let (_, hc) = channel_pair();
        let mut m = channels.add([1; 16], enrollment("d"), Arc::new(Mutex::new(hc)));
        assert!(channels.answer(&[1; 16], enrollment("other")).is_none());
        let (_, first) = channels.answer(&[1; 16], enrollment("d")).unwrap();
        let (_, second) = channels.answer(&[1; 16], enrollment("d")).unwrap();
        let changed = Enrollment {
            added_at: 2,
            ..enrollment("d")
        };
        assert!(
            channels
                .commit(&[1; 16], second, changed, attach().0)
                .is_err()
        );
        assert!(
            channels
                .commit(&[1; 16], second, enrollment("d"), attach().0)
                .is_ok()
        );
        assert!(m.attach.try_recv().is_ok());
        // The first one's late R3.
        assert!(
            channels
                .commit(&[1; 16], first, enrollment("d"), attach().0)
                .is_err()
        );
        // A later one still can.
        let (_, third) = channels.answer(&[1; 16], enrollment("d")).unwrap();
        assert!(
            channels
                .commit(&[1; 16], third, enrollment("d"), attach().0)
                .is_ok()
        );
    }

    #[tokio::test]
    async fn a_device_paired_again_cant_resume_its_old_channels() {
        let channels = Channels::default();
        let (_, hc) = channel_pair();
        let mut m = channels.add([1; 16], enrollment("d"), Arc::new(Mutex::new(hc)));
        let again = Enrollment {
            sign_key: b"new key",
            ..enrollment("d")
        };
        assert!(channels.answer(&[1; 16], again).is_none());
        assert!(m.alive.changed().await.is_err(), "ended");
        assert!(channels.answer(&[1; 16], enrollment("d")).is_none());
    }

    #[tokio::test]
    async fn the_old_transport_ending_after_a_move_leaves_the_channel_attached() {
        let channels = Channels::default();
        let (_, hc) = channel_pair();
        let mut m = channels.add([1; 16], enrollment("d"), Arc::new(Mutex::new(hc)));
        let (_, _g) = channels.answer(&[1; 16], enrollment("d")).unwrap();
        channels.detached(&[1; 16]);
        let (_, g) = channels.answer(&[1; 16], enrollment("d")).unwrap();
        assert!(
            channels
                .commit(&[1; 16], g, enrollment("d"), attach().0)
                .is_ok()
        );
        // The channel's task notices the old transport's end before it takes the new one.
        channels.detached(&[1; 16]);
        assert_eq!(channels.counts(), (1, 0));
        assert_eq!(m.attach.try_recv().unwrap().generation, g);
        assert_eq!(channels.attached(&[1; 16], g), Some(true));
        channels.detached(&[1; 16]);
        assert_eq!(channels.counts(), (1, 1));

        // Moved twice before the task takes either: the first is let go, and its end
        // doesn't count as the channel's.
        let (_, first) = channels.answer(&[1; 16], enrollment("d")).unwrap();
        assert!(
            channels
                .commit(&[1; 16], first, enrollment("d"), attach().0)
                .is_ok()
        );
        let (_, second) = channels.answer(&[1; 16], enrollment("d")).unwrap();
        assert!(
            channels
                .commit(&[1; 16], second, enrollment("d"), attach().0)
                .is_ok()
        );
        assert_eq!(channels.attached(&[1; 16], first), Some(false));
        channels.detached(&[1; 16]);
        assert_eq!(channels.counts(), (1, 0));
        assert_eq!(channels.attached(&[1; 16], second), Some(true));
        channels.end(&[1; 16]);
        assert_eq!(channels.attached(&[1; 16], second), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_channel_is_kept_for_its_window_then_ends() {
        let channels = Channels::default();
        let (_, hc) = channel_pair();
        let mut m = channels.add([1; 16], enrollment("d"), Arc::new(Mutex::new(hc)));
        // With a transport it doesn't expire.
        assert!(!channels.expire(&[1; 16]));
        channels.detached(&[1; 16]);
        tokio::time::advance(RESUME_WINDOW + Duration::from_secs(1)).await;
        assert!(channels.answer(&[1; 16], enrollment("d")).is_none());
        assert!(channels.expire(&[1; 16]));
        assert!(m.alive.changed().await.is_err(), "ended");
    }

    #[tokio::test]
    async fn revocation_and_the_detached_limit_end_channels() {
        let channels = Channels::default();
        let mut kept = Vec::new();
        for i in 0..=MAX_DETACHED as u8 {
            let (_, hc) = channel_pair();
            kept.push(channels.add([i; 16], enrollment("d"), Arc::new(Mutex::new(hc))));
            channels.detached(&[i; 16]);
        }
        // The first to lose its transport ended.
        assert!(kept[0].alive.changed().await.is_err());
        assert_eq!(channels.counts(), (MAX_DETACHED, MAX_DETACHED));
        let (_, hc) = channel_pair();
        let _other = channels.add([9; 16], enrollment("e"), Arc::new(Mutex::new(hc)));
        channels.end_device("d");
        assert_eq!(channels.counts(), (1, 0));
        assert!(kept[1].alive.changed().await.is_err());
    }
}
