//! The instance's thread: it waits on every attempt's sockets, a wake-up handle and the
//! earliest timer (kqueue, through mio), and takes commands from a bounded queue.
//!
//! The command queue's mutex also guards the instance's `closing` flag. A call checks the
//! flag and enqueues under that one lock, and shutdown sets the flag under it, so a command is
//! either admitted before the cutoff, and then processed during shutdown, or refused with
//! `closed`. Every attempt ends with exactly one `closed` event, so no admitted command is
//! lost without one. `close` and `consumed` don't use the queue: they set a flag or add to a
//! counter on the attempt, which the thread reads before the next command and before every
//! batch of datagrams.
//!
//! An attempt's events wait until `begin` has handed its id to the caller: `begin` sets the
//! attempt's `published` flag after that and wakes the thread, and the thread holds the
//! attempt's events until it sees the flag. An id `begin` never returned gets no event.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::net::SocketAddr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use denrei_proto::local::MAX_FRAME;
use mio::{Events, Interest, Poll, Token, Waker};

use crate::attempt::{Attempt, Ctx, Setup, Sock};
use crate::config::Config;
use crate::guard::Budget;
use crate::portmap::{self, Mapping};
use crate::{AttemptId, Error, Event, EventKind, Ice, Reason, Role, dns, iface, net};

/// Commands waiting for the thread.
pub const COMMAND_QUEUE: usize = 1024;
const WAKER: Token = Token(0);
/// Datagrams read from one socket before the others get a turn.
const READ_BURST: usize = 64;
const DNS_TIMEOUT: Duration = Duration::from_millis(1800);

static NEXT_ATTEMPT: AtomicU64 = AtomicU64::new(1);

pub(crate) type Sink = Box<dyn FnMut(Event) + Send>;

pub(crate) enum Cmd {
    Begin {
        id: AttemptId,
        role: Role,
        open_by: Instant,
    },
    Apply {
        id: AttemptId,
        ice: Ice,
        open_by: Instant,
    },
    Send {
        id: AttemptId,
        frame: Vec<u8>,
    },
    SetInterfaces(Vec<String>),
    #[cfg(test)]
    Probe(Box<dyn FnOnce(&mut Worker) + Send>),
}

impl Cmd {
    fn begins(&self) -> Option<AttemptId> {
        match self {
            Cmd::Begin { id, .. } => Some(*id),
            _ => None,
        }
    }
}

/// What a call can see of an attempt without the thread.
#[derive(Debug, Default)]
pub(crate) struct AttemptFlags {
    pub close: AtomicBool,
    pub open: AtomicBool,
    pub applied: AtomicBool,
    /// Frames the caller has consumed that the thread hasn't applied yet.
    pub consumed: AtomicU64,
    /// `begin` has handed the id to its caller: the attempt's events may go out.
    pub published: AtomicBool,
    /// `begin`'s handoff unwound: the caller may not have the id. The attempt closes, and
    /// none of its events is delivered. Set before `published`.
    pub abandoned: AtomicBool,
}

/// Publishes an attempt when `begin`'s handoff returns, and abandons it when the handoff
/// unwinds, so the thread never waits on an attempt nobody will publish.
struct Publication<'a> {
    waker: &'a Waker,
    flags: Arc<AttemptFlags>,
    handed_over: bool,
}

impl Drop for Publication<'_> {
    fn drop(&mut self) {
        if !self.handed_over {
            self.flags.abandoned.store(true, Ordering::Release);
            self.flags.close.store(true, Ordering::Release);
        }
        self.flags.published.store(true, Ordering::Release);
        let _ = self.waker.wake();
    }
}

struct Queue {
    closing: bool,
    cmds: VecDeque<Cmd>,
}

/// The part of an instance that calls share with its thread.
pub(crate) struct Shared {
    queue: Mutex<Queue>,
    waker: Arc<Waker>,
    poisoned: AtomicBool,
    /// `closing`, readable without the lock: set with it, under it.
    closing_now: AtomicBool,
    attempts: Mutex<HashMap<AttemptId, Arc<AttemptFlags>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic never leaves these maps half-updated; poisoning is tracked separately.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn check(&self) -> Result<(), Error> {
        if lock(&self.queue).closing {
            return Err(Error::Closed);
        }
        if self.poisoned.load(Ordering::Acquire) {
            return Err(Error::Poisoned);
        }
        Ok(())
    }

    /// Checks `closing` and enqueues under the same lock.
    fn admit(&self, cmd: Cmd) -> Result<(), Error> {
        self.admit_with(cmd, || {})
    }

    /// `admit`, running `then` under the lock once the command is accepted.
    fn admit_with(&self, cmd: Cmd, then: impl FnOnce()) -> Result<(), Error> {
        let mut q = lock(&self.queue);
        if q.closing {
            return Err(Error::Closed);
        }
        if self.poisoned.load(Ordering::Acquire) {
            return Err(Error::Poisoned);
        }
        if q.cmds.len() >= COMMAND_QUEUE {
            return Err(Error::Busy);
        }
        then();
        q.cmds.push_back(cmd);
        drop(q);
        let _ = self.waker.wake();
        Ok(())
    }

    fn flags(&self, id: AttemptId) -> Result<Arc<AttemptFlags>, Error> {
        lock(&self.attempts).get(&id).cloned().ok_or(Error::Closed)
    }

    /// Whether calls on the attempt can act: the instance is live and the attempt open.
    pub fn known(&self, id: AttemptId) -> Result<(), Error> {
        self.check()?;
        self.flags(id).map(|_| ())
    }

    /// Starts an attempt. `publish` hands the id to the caller; the thread delivers no event
    /// for the attempt before it has returned. The attempt becomes known to calls and to
    /// shutdown in the same step as its admission, under the queue's lock, so an attempt is
    /// either admitted, and then gets its `closed`, or refused and never seen.
    pub fn begin(
        &self,
        role: Role,
        open_within: Duration,
        publish: impl FnOnce(AttemptId),
    ) -> Result<AttemptId, Error> {
        self.check()?;
        let now = Instant::now();
        let open_by = now
            .checked_add(open_within)
            .unwrap_or(now + Duration::from_secs(86_400));
        let id = NEXT_ATTEMPT.fetch_add(1, Ordering::Relaxed);
        let flags: Arc<AttemptFlags> = Arc::default();
        self.admit_with(Cmd::Begin { id, role, open_by }, || {
            lock(&self.attempts).insert(id, flags.clone());
        })?;
        let mut p = Publication {
            waker: &self.waker,
            flags,
            handed_over: false,
        };
        publish(id);
        p.handed_over = true;
        drop(p);
        Ok(id)
    }

    pub fn apply_remote(
        &self,
        id: AttemptId,
        ice: &Ice,
        open_within: Duration,
    ) -> Result<(), Error> {
        self.check()?;
        let now = Instant::now();
        let open_by = now
            .checked_add(open_within)
            .unwrap_or(now + Duration::from_secs(86_400));
        ice.validate().map_err(|_| Error::Invalid)?;
        let f = self.flags(id)?;
        if f.applied.swap(true, Ordering::AcqRel) {
            return Err(Error::Refused);
        }
        let r = self.admit(Cmd::Apply {
            id,
            ice: ice.clone(),
            open_by,
        });
        if r.is_err() {
            f.applied.store(false, Ordering::Release);
        }
        r
    }

    pub fn send(&self, id: AttemptId, frame: Vec<u8>) -> Result<(), Error> {
        self.check()?;
        if frame.len() > MAX_FRAME {
            return Err(Error::Invalid);
        }
        let f = self.flags(id)?;
        if !f.open.load(Ordering::Acquire) {
            return Err(Error::Refused);
        }
        self.admit(Cmd::Send { id, frame })
    }

    /// Adds to the attempt's counter: the thread applies it before it counts the next frame,
    /// without waiting behind the command queue. Works when the queue is full.
    pub fn consumed(&self, id: AttemptId, n: u32) -> Result<(), Error> {
        self.check()?;
        let f = self.flags(id)?;
        f.consumed.fetch_add(u64::from(n), Ordering::AcqRel);
        Ok(())
    }

    pub fn close(&self, id: AttemptId) -> Result<(), Error> {
        self.check()?;
        let f = self.flags(id)?;
        f.close.store(true, Ordering::Release);
        let _ = self.waker.wake();
        Ok(())
    }

    pub fn set_interfaces(&self, names: Vec<String>) -> Result<(), Error> {
        self.admit(Cmd::SetInterfaces(names))
    }

    /// Sets `closing` and wakes the thread. Returns at once; safe from the event callback.
    pub fn shutdown(&self) {
        let mut q = lock(&self.queue);
        q.closing = true;
        self.closing_now.store(true, Ordering::Release);
        drop(q);
        let _ = self.waker.wake();
    }

    #[cfg(test)]
    pub fn probe(&self, f: impl FnOnce(&mut Worker) + Send + 'static) -> Result<(), Error> {
        self.admit(Cmd::Probe(Box::new(f)))
    }

    fn pop(&self) -> Option<Cmd> {
        lock(&self.queue).cmds.pop_front()
    }

    fn is_closing(&self) -> bool {
        lock(&self.queue).closing
    }
}

/// Results from helper threads.
enum Internal {
    Resolved {
        attempt: AttemptId,
        sock: usize,
        addrs: Vec<SocketAddr>,
    },
    /// The default gateway, for a port mapping.
    Gateway {
        attempt: AttemptId,
        gateway: Option<std::net::Ipv4Addr>,
    },
}

pub(crate) struct Worker {
    shared: Arc<Shared>,
    config: Config,
    order: Vec<String>,
    poll: Poll,
    sink: Sink,
    pub(crate) attempts: HashMap<AttemptId, Attempt>,
    tokens: HashMap<Token, (AttemptId, usize)>,
    next_token: usize,
    pub(crate) budget: Budget,
    last_prune: Instant,
    out: Vec<Event>,
    /// Attempts whose `begin` hasn't returned yet, with the events held for them.
    unpublished: HashMap<AttemptId, (Arc<AttemptFlags>, Vec<Event>)>,
    /// Abandoned attempts whose `closed` hasn't been dropped yet.
    abandoned: HashSet<AttemptId>,
    internal_tx: mpsc::Sender<Internal>,
    internal_rx: mpsc::Receiver<Internal>,
    readable: Vec<Token>,
}

pub(crate) fn spawn(config: Config, sink: Sink) -> io::Result<Arc<Shared>> {
    let poll = Poll::new()?;
    let waker = Arc::new(Waker::new(poll.registry(), WAKER)?);
    let shared = Arc::new(Shared {
        queue: Mutex::new(Queue {
            closing: false,
            cmds: VecDeque::new(),
        }),
        waker,
        poisoned: AtomicBool::new(false),
        closing_now: AtomicBool::new(false),
        attempts: Mutex::new(HashMap::new()),
    });
    let (internal_tx, internal_rx) = mpsc::channel();
    let now = Instant::now();
    let mut w = Worker {
        shared: shared.clone(),
        config,
        order: Vec::new(),
        poll,
        sink,
        attempts: HashMap::new(),
        tokens: HashMap::new(),
        next_token: 1,
        budget: Budget::new(),
        last_prune: now,
        out: Vec::new(),
        unpublished: HashMap::new(),
        abandoned: HashSet::new(),
        internal_tx,
        internal_rx,
        readable: Vec::new(),
    };
    std::thread::Builder::new()
        .name("denrei-rtc".into())
        .spawn(move || w.main())?;
    Ok(shared)
}

impl Worker {
    fn main(&mut self) {
        if catch_unwind(AssertUnwindSafe(|| self.run())).is_err() {
            self.poisoned();
        }
        self.finish();
    }

    /// After a panic: every attempt closes with `internal`, and only shutdown still acts.
    fn poisoned(&mut self) {
        // Under the queue's lock, as admission checks it: every attempt `begin` admitted is in
        // the table now, and no later one will be.
        {
            let _q = lock(&self.shared.queue);
            self.shared.poisoned.store(true, Ordering::Release);
        }
        let ids: Vec<(AttemptId, Arc<AttemptFlags>)> =
            lock(&self.shared.attempts).drain().collect();
        let _ = catch_unwind(AssertUnwindSafe(|| self.attempts.clear()));
        self.tokens.clear();
        self.out.clear();
        for (id, flags) in ids {
            self.track(id, flags);
            self.dispatch(Event {
                attempt: id,
                kind: EventKind::Closed {
                    reason: Reason::Internal,
                    detail: "a panic in denrei-rtc".into(),
                },
            });
        }
        let mut events = Events::with_capacity(8);
        while !self.shared.is_closing() {
            if self
                .poll
                .poll(&mut events, Some(Duration::from_secs(1)))
                .is_err()
            {
                std::thread::sleep(Duration::from_millis(100));
            }
            self.release_published();
        }
        lock(&self.shared.queue).cmds.clear();
    }

    /// Hands one event to the sink. A panicking sink is contained.
    fn deliver(&mut self, e: Event) {
        let sink = &mut self.sink;
        let _ = catch_unwind(AssertUnwindSafe(|| sink(e)));
    }

    /// Holds the attempt's events until `begin` has returned its id.
    fn track(&mut self, id: AttemptId, flags: Arc<AttemptFlags>) {
        // An abandoned attempt is tracked too, though already settled: its events are dropped.
        if !flags.published.load(Ordering::Acquire) || flags.abandoned.load(Ordering::Acquire) {
            self.unpublished
                .entry(id)
                .or_insert_with(|| (flags, Vec::new()));
        }
    }

    /// Delivers an event now, holds it while its attempt is unpublished, or drops it for an
    /// abandoned attempt.
    fn dispatch(&mut self, e: Event) {
        if self.abandoned.contains(&e.attempt) {
            if matches!(e.kind, EventKind::Closed { .. }) {
                self.abandoned.remove(&e.attempt);
            }
            return;
        }
        if let Some((flags, held)) = self.unpublished.get_mut(&e.attempt) {
            if !flags.published.load(Ordering::Acquire) {
                held.push(e);
                return;
            }
            self.settle(e.attempt);
            return self.dispatch(e);
        }
        self.deliver(e);
    }

    /// An unpublished attempt is published or abandoned now: its held events go out in order,
    /// or are dropped with every later one up to its `closed`.
    fn settle(&mut self, id: AttemptId) {
        let Some((flags, held)) = self.unpublished.remove(&id) else {
            return;
        };
        if flags.abandoned.load(Ordering::Acquire) {
            if !held
                .iter()
                .any(|e| matches!(e.kind, EventKind::Closed { .. }))
            {
                self.abandoned.insert(id);
            }
            return;
        }
        for e in held {
            self.deliver(e);
        }
    }

    /// Settles every attempt that is published or abandoned now.
    fn release_published(&mut self) {
        let ready: Vec<AttemptId> = self
            .unpublished
            .iter()
            .filter(|(_, (f, _))| f.published.load(Ordering::Acquire))
            .map(|(id, _)| *id)
            .collect();
        for id in ready {
            self.settle(id);
        }
    }

    fn flush(&mut self) {
        // Closed attempts leave the call-visible table before their `closed` is delivered.
        let closed: Vec<AttemptId> = self
            .attempts
            .iter()
            .filter(|(_, a)| a.closed)
            .map(|(id, _)| *id)
            .collect();
        for id in closed {
            if let Some(a) = self.attempts.remove(&id) {
                for s in &a.socks {
                    self.tokens.remove(&s.token);
                }
            }
            lock(&self.shared.attempts).remove(&id);
        }
        // Events go out only from here: after the table is updated, and never under a lock.
        self.release_published();
        let out = std::mem::take(&mut self.out);
        for e in out {
            self.dispatch(e);
        }
    }

    fn run(&mut self) {
        let mut events = Events::with_capacity(256);
        let mut buf = vec![0u8; 65536];
        loop {
            loop {
                if self.shared.is_closing() {
                    return;
                }
                self.check_close_flags();
                let Some(cmd) = self.shared.pop() else { break };
                self.command(cmd);
                self.flush();
            }
            while let Ok(i) = self.internal_rx.try_recv() {
                self.internal(i);
            }
            self.timers();
            self.flush();
            let timeout = if self.readable.is_empty() {
                self.next_deadline()
                    .map(|d| d.saturating_duration_since(Instant::now()))
            } else {
                Some(Duration::ZERO)
            };
            if let Err(e) = self.poll.poll(&mut events, timeout)
                && e.kind() != io::ErrorKind::Interrupted
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            for ev in events.iter() {
                if ev.token() != WAKER && !self.readable.contains(&ev.token()) {
                    self.readable.push(ev.token());
                }
            }
            self.read_sockets(&mut buf);
            self.flush();
        }
    }

    /// Ends the instance: commands admitted before the cutoff are processed as shutdown, every
    /// attempt closes with `local`, and `released` is the last event.
    fn finish(&mut self) {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            while let Some(cmd) = self.shared.pop() {
                let Some(id) = cmd.begins().filter(|id| !self.attempts.contains_key(id)) else {
                    continue;
                };
                let flags = lock(&self.shared.attempts).remove(&id);
                if let Some(flags) = flags {
                    self.track(id, flags);
                    self.out.push(Event {
                        attempt: id,
                        kind: EventKind::Closed {
                            reason: Reason::Local,
                            detail: "the instance closed".into(),
                        },
                    });
                }
            }
            let ids: Vec<AttemptId> = self.attempts.keys().copied().collect();
            for id in ids {
                self.with_attempt(id, |a, ctx| {
                    a.close(ctx, Reason::Local, "the instance closed")
                });
            }
            self.flush();
        }));
        // Any attempt left (a panic above) still gets its one `closed`.
        let left: Vec<(AttemptId, Arc<AttemptFlags>)> =
            lock(&self.shared.attempts).drain().collect();
        for (id, flags) in left {
            self.track(id, flags);
            self.dispatch(Event {
                attempt: id,
                kind: EventKind::Closed {
                    reason: Reason::Local,
                    detail: "the instance closed".into(),
                },
            });
        }
        // Every attempt held here was admitted, so its `begin` is about to return.
        while !self.unpublished.is_empty() {
            self.release_published();
            if !self.unpublished.is_empty() {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        self.deliver(Event {
            attempt: 0,
            kind: EventKind::Released,
        });
    }

    /// Runs one step of an attempt at the current time, after its deadlines.
    pub(crate) fn with_attempt(&mut self, id: AttemptId, f: impl FnOnce(&mut Attempt, &mut Ctx)) {
        self.with_attempt_at(id, Instant::now(), f);
    }

    pub(crate) fn with_attempt_at(
        &mut self,
        id: AttemptId,
        now: Instant,
        f: impl FnOnce(&mut Attempt, &mut Ctx),
    ) {
        let Some(a) = self.attempts.get_mut(&id) else {
            return;
        };
        let mut ctx = Ctx {
            now,
            budget: &mut self.budget,
            out: &mut self.out,
            registry: self.poll.registry(),
        };
        // An explicit close, of the attempt or the instance, wins over a deadline that passes
        // while the thread gets to it: the reason is `local`.
        if a.flags.close.load(Ordering::Acquire) {
            return a.close(&mut ctx, Reason::Local, "closed by the caller");
        }
        if self.shared.closing_now.load(Ordering::Acquire) {
            return a.close(&mut ctx, Reason::Local, "the instance closed");
        }
        if a.expire(&mut ctx) {
            return;
        }
        f(a, &mut ctx);
    }

    fn check_close_flags(&mut self) {
        let ids: Vec<AttemptId> = self
            .attempts
            .iter()
            .filter(|(_, a)| !a.closed && a.flags.close.load(Ordering::Acquire))
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.with_attempt(id, |a, ctx| {
                a.close(ctx, Reason::Local, "closed by the caller")
            });
        }
        if !self.out.is_empty() {
            self.flush();
        }
    }

    fn command(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Begin { id, role, open_by } => self.begin(id, role, open_by),
            Cmd::Apply { id, ice, open_by } => {
                self.with_attempt(id, |a, ctx| a.apply_remote(ctx, ice, open_by));
            }
            Cmd::Send { id, frame } => self.with_attempt(id, |a, ctx| a.send(ctx, frame)),
            Cmd::SetInterfaces(names) => self.order = names,
            #[cfg(test)]
            Cmd::Probe(f) => f(self),
        }
    }

    fn begin(&mut self, id: AttemptId, role: Role, open_by: Instant) {
        let Some(flags) = lock(&self.shared.attempts).get(&id).cloned() else {
            return;
        };
        self.track(id, flags.clone());
        let closed = |reason, detail: String| Event {
            attempt: id,
            kind: EventKind::Closed { reason, detail },
        };
        if flags.close.load(Ordering::Acquire) {
            lock(&self.shared.attempts).remove(&id);
            self.out
                .push(closed(Reason::Local, "closed by the caller".into()));
            return;
        }
        #[cfg(test)]
        let (allow_any, controlling) = (
            self.config.test.allow_unsignaled_classes_for_tests
                || self.config.e2e_allows_any_class(),
            self.config.test.ice_controlling,
        );
        #[cfg(not(test))]
        let (allow_any, controlling) = (self.config.e2e_allows_any_class(), None);
        let all = iface::enumerate();
        let default_route = iface::default_route_addresses();
        let addrs = iface::select(
            &all,
            &iface::Selection {
                only: self.config.interfaces.as_deref(),
                order: &self.order,
                default_route: &default_route,
                allow_loopback: allow_any,
            },
        );
        let mut socks = Vec::new();
        for a in &addrs {
            let Ok(mut io) = net::bind(a.ip, a.index) else {
                continue;
            };
            let token = Token(self.next_token);
            if self
                .poll
                .registry()
                .register(&mut io, token, Interest::READABLE)
                .is_err()
            {
                continue;
            }
            match Sock::new(io, token, a.index) {
                Ok(s) => {
                    self.next_token += 1;
                    self.tokens.insert(token, (id, socks.len()));
                    socks.push(s);
                }
                Err(_) => continue,
            }
        }
        if socks.is_empty() {
            lock(&self.shared.attempts).remove(&id);
            self.out.push(closed(
                Reason::NoCandidates,
                "no usable local address".into(),
            ));
            return;
        }
        let now = Instant::now();
        let (mapping, map_socket) = self.mapping_for(&socks, &default_route, now);
        let mut a = Attempt::new(
            Setup {
                id,
                role,
                flags,
                open_by,
                socks,
                allow_any_class: allow_any,
                ice_controlling: controlling.unwrap_or(role == Role::Device),
                mapping,
                map_socket,
            },
            now,
        );
        // STUN servers: literals of the socket's family at once, the rest resolved per path.
        let mut immediate: Vec<(usize, Vec<SocketAddr>)> = Vec::new();
        let v4_ifaces: Vec<u32> = a
            .socks
            .iter()
            .filter(|s| s.local.is_ipv4())
            .map(|s| s.index)
            .collect();
        for (i, s) in a.socks.iter_mut().enumerate() {
            let v6 = s.local.is_ipv6();
            let v6_only_path = v6 && !v4_ifaces.contains(&s.index);
            let mut lits = Vec::new();
            for server in &self.config.stun {
                match (
                    dns::literal(&server.host, v6),
                    dns::literal(&server.host, !v6),
                ) {
                    (Some(ip), _) => lits.push(SocketAddr::new(ip, server.port)),
                    // An IPv6 literal is of no use to an IPv4 socket, nor an IPv4 literal to an
                    // IPv6 socket whose interface has IPv4 too.
                    (None, Some(_)) if !v6_only_path => {}
                    // A name, or an IPv4 literal on an IPv6-only path (synthesis on NAT64
                    // networks, best effort): resolved through the socket's interface.
                    _ => {
                        s.dns_pending += 1;
                        let tx = self.internal_tx.clone();
                        let waker = self.shared.waker.clone();
                        let (host, port, index) = (server.host.clone(), server.port, s.index);
                        let spawned = std::thread::Builder::new()
                            .name("denrei-rtc-dns".into())
                            .spawn(move || {
                                let addrs = dns::resolve(&host, port, index, v6, DNS_TIMEOUT);
                                let _ = tx.send(Internal::Resolved {
                                    attempt: id,
                                    sock: i,
                                    addrs,
                                });
                                let _ = waker.wake();
                            });
                        if spawned.is_err() {
                            s.dns_pending -= 1;
                        }
                    }
                }
            }
            immediate.push((i, lits));
        }
        self.attempts.insert(id, a);
        self.with_attempt(id, |a, ctx| a.start(ctx, immediate));
        if map_socket.is_some() {
            // Read off the worker: the routing table can be slow to answer.
            let tx = self.internal_tx.clone();
            let waker = self.shared.waker.clone();
            let spawned = std::thread::Builder::new()
                .name("denrei-rtc-gateway".into())
                .spawn(move || {
                    let gateway = portmap::default_gateway();
                    let _ = tx.send(Internal::Gateway {
                        attempt: id,
                        gateway,
                    });
                    let _ = waker.wake();
                });
            if spawned.is_err() {
                self.with_attempt(id, |a, ctx| a.gateway_found(ctx, None));
            }
        }
    }

    /// A port mapping for the IPv4 socket on the default route, when that is a private
    /// address (docs/spec/04-transport.md#port-mapping): the socket, whose mapping is asked
    /// for once the default gateway is known. Tests give the gateway, and get the mapping.
    #[allow(unused_variables)]
    fn mapping_for(
        &self,
        socks: &[Sock],
        default_route: &[std::net::IpAddr],
        now: Instant,
    ) -> (Option<Mapping>, Option<(usize, std::net::SocketAddrV4)>) {
        #[cfg(test)]
        if let Some(gateway) = self.config.test.port_mapping_gateway {
            let mapping = socks.iter().enumerate().find_map(|(i, s)| match s.local {
                SocketAddr::V4(local) => Some(Mapping::new(i, local, gateway, now)),
                SocketAddr::V6(_) => None,
            });
            return (mapping, None);
        }
        if !self.config.port_mapping {
            return (None, None);
        }
        let socket = socks.iter().enumerate().find_map(|(i, s)| match s.local {
            SocketAddr::V4(local)
                if local.ip().is_private()
                    && default_route.contains(&std::net::IpAddr::V4(*local.ip())) =>
            {
                Some((i, local))
            }
            _ => None,
        });
        (None, socket)
    }

    fn internal(&mut self, i: Internal) {
        match i {
            Internal::Resolved {
                attempt,
                sock,
                addrs,
            } => self.with_attempt(attempt, |a, ctx| a.dns_done(ctx, sock, addrs)),
            Internal::Gateway { attempt, gateway } => {
                self.with_attempt(attempt, |a, ctx| a.gateway_found(ctx, gateway))
            }
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        let mut d = self
            .attempts
            .values()
            .filter(|a| !a.closed)
            .map(Attempt::deadline)
            .min();
        let prune = self.last_prune + Budget::PRUNE_EVERY;
        d = Some(d.map_or(prune, |d| d.min(prune)));
        d
    }

    fn timers(&mut self) {
        let now = Instant::now();
        if now >= self.last_prune + Budget::PRUNE_EVERY {
            self.budget.prune(now);
            self.last_prune = now;
        }
        let due: Vec<AttemptId> = self
            .attempts
            .iter()
            .filter(|(_, a)| !a.closed && a.deadline() <= now)
            .map(|(id, _)| *id)
            .collect();
        for id in due {
            self.with_attempt(id, |a, ctx| a.on_timeout(ctx));
        }
    }

    fn read_sockets(&mut self, buf: &mut [u8]) {
        let tokens = std::mem::take(&mut self.readable);
        for token in tokens {
            // The caller's `close` acts before more input; `consumed` is applied per frame.
            self.check_close_flags();
            let Some(&(id, i)) = self.tokens.get(&token) else {
                continue;
            };
            let mut more = true;
            for _ in 0..READ_BURST {
                let Some(a) = self.attempts.get_mut(&id) else {
                    more = false;
                    break;
                };
                if a.closed || a.socks[i].dead {
                    more = false;
                    break;
                }
                match a.socks[i].io.recv_from(buf) {
                    Ok((n, from)) => {
                        let data = &buf[..n];
                        self.with_attempt(id, |a, ctx| a.input(ctx, i, from, data));
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        more = false;
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => {
                        let why = e.to_string();
                        self.with_attempt(id, |a, ctx| a.drop_socket(ctx, i, &why));
                        more = false;
                        break;
                    }
                }
            }
            if more {
                self.readable.push(token);
            }
            // Timers may have come due while reading a burst.
            if !self.out.is_empty() {
                self.flush();
            }
        }
    }
}
