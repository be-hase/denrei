//! One attempt: its sockets, its gathering, one str0m session through the direct API, the
//! datagram-layer bounds, fragmentation and the attempt's timers.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use denrei_proto::rtc::{self as wire, Candidate as Compact, CandidateType, Ice, Reassembler};
use str0m::channel::{ChannelConfig, ChannelId, Reliability};
use str0m::crypto::{self, Fingerprint};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, CandidateKind, IceConnectionState, IceCreds, Input, Output, RtcConfig};

use crate::guard::{Budget, Guard, Verdict};
use crate::net::{SendError, classify};
use crate::portmap::{self, Mapping};
use crate::stun::{self, TxId};
use crate::worker::AttemptFlags;
use crate::{AttemptId, Event, EventKind, Reason, Role};

/// The data channel's label. It is negotiated out of band on SCTP stream id 0.
pub const LABEL: &str = "denrei/1";
/// Both SCTP message limits.
pub const MAX_MESSAGE_SIZE: u32 = 65536;
/// SCTP's buffered amount is capped here...
pub const MAX_BUFFERED: usize = 512 * 1024;
/// ...and the channel's buffered-amount-low threshold set here.
pub const LOW_THRESHOLD: usize = 256 * 1024;
/// Frames queued on an attempt that SCTP hasn't taken yet, as on the local path.
pub const SEND_QUEUE: usize = 256;
/// Frames delivered and not yet consumed.
pub const MAX_UNCONSUMED_FRAMES: usize = 256;
pub const MAX_UNCONSUMED_BYTES: usize = 4 * 1024 * 1024;
/// Gathering ends this long after `begin` at the latest.
pub const GATHER_LIMIT: Duration = Duration::from_secs(2);
/// After the first server-reflexive candidate (a STUN server's answer that maps elsewhere
/// than the socket, or the router's mapping), gathering waits at most this much longer for
/// the other sockets and the mapping. What is still missing by then is usually a router that
/// doesn't map or a server that doesn't answer, whose retransmits would hold the answer back.
pub const GATHER_GRACE: Duration = Duration::from_millis(300);
/// The gatherer's retransmits, after the first request.
const GATHER_RETRANSMITS: [Duration; 3] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_millis(1000),
];
/// Server-reflexive mappings are refreshed this often while the device waits for the answer.
pub const KEEPALIVE: Duration = Duration::from_secs(10);
/// A path lost after open must be back within this.
pub const RECONNECT_LIMIT: Duration = Duration::from_secs(10);
/// Consecutive failed sends toward every destination that drop a socket. A destination
/// that fails this many times in a row also leaves str0m's pairs.
const MAX_SEND_FAILURES: u32 = 5;
/// A destination that failed on a socket is tried again this often; the datagrams in between
/// aren't sent, and each still counts as a failed send.
const RETRY_FAILED: Duration = Duration::from_secs(1);
/// Candidates taken from the peer, and the pairs they may make.
const MAX_REMOTE: usize = wire::MAX_CANDIDATES;
const MAX_PAIRS: usize = crate::guard::MAX_PAIRS;
const UFRAG_CHARS: usize = 8;
const PWD_CHARS: usize = 24;

/// A random string of ice-chars from the OS random source: 64 symbols, 6 bits each.
fn ice_string(n: usize) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).expect("the OS random source is available");
    b.iter()
        .map(|x| ALPHABET[(x & 63) as usize] as char)
        .collect()
}

/// What an attempt needs from its worker for one step.
pub(crate) struct Ctx<'a> {
    pub now: Instant,
    pub budget: &'a mut Budget,
    pub out: &'a mut Vec<Event>,
    pub registry: &'a mio::Registry,
}

pub(crate) struct Sock {
    pub io: mio::net::UdpSocket,
    pub token: mio::Token,
    pub local: SocketAddr,
    pub index: u32,
    /// The mapping a STUN server reported, if it differs from `local`.
    srflx: Option<SocketAddr>,
    /// The server whose answer gave the mapping (the keepalive's destination).
    srflx_server: Option<SocketAddr>,
    /// The external address the router mapped for this socket, if signaled.
    mapped: Option<SocketAddr>,
    answered: bool,
    /// Server addresses of this socket's family, once resolved.
    servers: Vec<SocketAddr>,
    pub dns_pending: usize,
    /// Failed sends in a row, per destination.
    failures: HashMap<SocketAddr, u32>,
    /// Destinations an error marked as failed on this socket, with the last real try.
    failed: HashMap<SocketAddr, Instant>,
    last_error: String,
    pub dead: bool,
}

impl Sock {
    pub fn new(io: mio::net::UdpSocket, token: mio::Token, index: u32) -> io::Result<Sock> {
        let local = io.local_addr()?;
        Ok(Sock {
            io,
            token,
            local,
            index,
            srflx: None,
            srflx_server: None,
            mapped: None,
            answered: false,
            servers: Vec::new(),
            dns_pending: 0,
            failures: HashMap::new(),
            failed: HashMap::new(),
            last_error: String::new(),
            dead: false,
        })
    }

    fn gathered(&self) -> bool {
        self.dead || self.answered || (self.dns_pending == 0 && self.servers.is_empty())
    }
}

/// One gatherer transaction.
struct GatherTx {
    sock: usize,
    server: SocketAddr,
    sent: usize,
    next: Option<Instant>,
}

pub(crate) struct Attempt {
    pub id: AttemptId,
    role: Role,
    pub flags: Arc<AttemptFlags>,
    rtc: str0m::Rtc,
    chan: Option<ChannelId>,
    pub socks: Vec<Sock>,
    guard: Guard,
    allow_any_class: bool,
    open_by: Instant,
    rtc_timeout: Instant,
    local_ice: (String, String, [u8; 32]),
    remote: Vec<Compact>,
    /// The peer's password, for the integrity of its responses.
    remote_pwd: Option<String>,
    /// Every remote address str0m has sent to, peer-reflexive ones included.
    str0m_dests: HashSet<SocketAddr>,
    /// Remote addresses whose candidates str0m was told to drop.
    forgotten: HashSet<SocketAddr>,
    remote_applied: bool,
    gather_until: Option<Instant>,
    /// Every socket has its literal STUN servers and its resolutions under way: only then can
    /// gathering be complete.
    gather_started: bool,
    gather_tx: HashMap<TxId, GatherTx>,
    /// The router's port mapping for one IPv4 socket, while asked for or held.
    mapping: Option<Mapping>,
    /// The socket to map, while the default gateway is being looked up.
    map_pending: Option<(usize, std::net::SocketAddrV4)>,
    keepalive_at: Option<Instant>,
    disconnected_at: Option<Instant>,
    reasm: Reassembler,
    queue: VecDeque<Vec<u8>>,
    offset: usize,
    written: u64,
    unconsumed: VecDeque<usize>,
    unconsumed_bytes: usize,
    last_dtls: Option<(SocketAddr, SocketAddr)>,
    open: bool,
    pub closed: bool,
}

/// Settings an attempt starts with.
pub(crate) struct Setup {
    pub id: AttemptId,
    pub role: Role,
    pub flags: Arc<AttemptFlags>,
    pub open_by: Instant,
    pub socks: Vec<Sock>,
    pub allow_any_class: bool,
    pub ice_controlling: bool,
    pub mapping: Option<Mapping>,
    /// A socket to map once the default gateway is known ([`Attempt::gateway_found`]).
    pub map_socket: Option<(usize, std::net::SocketAddrV4)>,
}

impl Attempt {
    pub fn new(s: Setup, now: Instant) -> Attempt {
        let cert = crypto::from_feature_flags()
            .dtls_provider
            .generate_certificate()
            .expect("certificate generation");
        let creds = IceCreds {
            ufrag: ice_string(UFRAG_CHARS),
            pass: ice_string(PWD_CHARS),
        };
        let mut cfg = RtcConfig::new()
            .set_crypto_provider(Arc::new(crypto::from_feature_flags()))
            .set_local_ice_credentials(creds.clone())
            .set_dtls_cert(cert)
            .set_fingerprint_verification(true)
            .set_sctp_max_message_size(MAX_MESSAGE_SIZE)
            .set_sctp_max_buffered_amount(MAX_BUFFERED)
            .clear_codecs();
        cfg.set_initial_stun_rto(Duration::from_millis(250));
        cfg.set_max_stun_rto(Duration::from_secs(3));
        cfg.set_max_stun_retransmits(9);
        let mut rtc = cfg.build(now);
        let fp = rtc.direct_api().local_dtls_fingerprint().clone();
        assert_eq!(fp.hash_func, "sha-256");
        let fp: [u8; 32] = fp.bytes.as_slice().try_into().expect("32-byte SHA-256");
        rtc.direct_api().set_ice_controlling(s.ice_controlling);
        for sock in &s.socks {
            if let Ok(c) = Candidate::host(sock.local, "udp") {
                rtc.add_local_candidate(c);
            }
        }
        Attempt {
            id: s.id,
            role: s.role,
            flags: s.flags,
            rtc,
            chan: None,
            socks: s.socks,
            guard: Guard::new(s.allow_any_class),
            allow_any_class: s.allow_any_class,
            open_by: s.open_by,
            rtc_timeout: now,
            local_ice: (creds.ufrag, creds.pass, fp),
            remote: Vec::new(),
            remote_pwd: None,
            str0m_dests: HashSet::new(),
            forgotten: HashSet::new(),
            remote_applied: false,
            gather_until: Some(now + GATHER_LIMIT),
            gather_started: false,
            gather_tx: HashMap::new(),
            mapping: s.mapping,
            map_pending: s.map_socket,
            keepalive_at: None,
            disconnected_at: None,
            reasm: Reassembler::default(),
            queue: VecDeque::new(),
            offset: 0,
            written: 0,
            unconsumed: VecDeque::new(),
            unconsumed_bytes: 0,
            last_dtls: None,
            open: false,
            closed: false,
        }
    }

    /// No event follows an attempt's `closed`.
    fn emit(&self, ctx: &mut Ctx, kind: EventKind) {
        if self.closed && !matches!(kind, EventKind::Closed { .. }) {
            return;
        }
        ctx.out.push(Event {
            attempt: self.id,
            kind,
        });
    }

    pub fn close(&mut self, ctx: &mut Ctx, reason: Reason, detail: impl Into<String>) {
        if self.closed {
            return;
        }
        self.closed = true;
        // Tell the peer, best effort: SCTP shutdown and a DTLS close_notify, sent at once.
        if self.open && self.rtc.close().is_ok() {
            self.drain(ctx);
        }
        self.rtc.disconnect();
        self.unmap();
        for s in &mut self.socks {
            if !s.dead {
                let _ = ctx.registry.deregister(&mut s.io);
                s.dead = true;
            }
        }
        self.emit(
            ctx,
            EventKind::Closed {
                reason,
                detail: detail.into(),
            },
        );
    }

    // Gathering.

    /// Starts gathering with each socket's literal STUN servers; names are being resolved.
    pub fn start(&mut self, ctx: &mut Ctx, literals: Vec<(usize, Vec<SocketAddr>)>) {
        for (sock, addrs) in literals {
            self.add_servers(ctx, sock, addrs);
        }
        self.gather_started = true;
        self.map_step(ctx);
        self.gather_step(ctx);
    }

    /// Adds STUN server addresses for a socket; the next step sends to them.
    fn add_servers(&mut self, ctx: &mut Ctx, sock: usize, addrs: Vec<SocketAddr>) {
        let Some(s) = self.socks.get_mut(sock) else {
            return;
        };
        for a in addrs {
            if a.is_ipv6() != s.local.is_ipv6() || s.servers.contains(&a) {
                continue;
            }
            s.servers.push(a);
            if self.gather_until.is_some() && !s.answered && !s.dead {
                let txid = stun::random_txid();
                self.gather_tx.insert(
                    txid,
                    GatherTx {
                        sock,
                        server: a,
                        sent: 0,
                        next: Some(ctx.now),
                    },
                );
            }
        }
    }

    /// A resolution for socket `sock` finished: its servers are of that socket's family.
    pub fn dns_done(&mut self, ctx: &mut Ctx, sock: usize, addrs: Vec<SocketAddr>) {
        if let Some(s) = self.socks.get_mut(sock) {
            s.dns_pending = s.dns_pending.saturating_sub(1);
        }
        self.add_servers(ctx, sock, addrs);
        self.gather_step(ctx);
    }

    /// Sends what is due and ends gathering when it is complete.
    fn gather_step(&mut self, ctx: &mut Ctx) {
        let now = ctx.now;
        // Past the limit nothing more goes out, whoever calls.
        if !self.closed && self.gather_until.is_some_and(|until| now >= until) {
            self.finish_gathering(ctx);
            return;
        }
        let mut due: Vec<(TxId, usize, SocketAddr)> = Vec::new();
        for (id, tx) in self.gather_tx.iter_mut() {
            if tx.next.is_some_and(|t| t <= now) {
                due.push((*id, tx.sock, tx.server));
                tx.next = GATHER_RETRANSMITS.get(tx.sent).map(|d| now + *d);
                tx.sent += 1;
            }
        }
        for (id, sock, server) in due {
            self.send_stun(ctx, sock, server, &stun::binding_request(id));
        }
        let Some(until) = self.gather_until.filter(|_| !self.closed) else {
            return;
        };
        let mapping_pending =
            self.map_pending.is_some() || self.mapping.as_ref().is_some_and(Mapping::pending);
        if now >= until
            || (self.gather_started && !mapping_pending && self.socks.iter().all(Sock::gathered))
        {
            self.finish_gathering(ctx);
        }
    }

    /// A server-reflexive candidate came: gathering ends within `GATHER_GRACE`.
    fn shorten_gathering(&mut self, now: Instant) {
        if let Some(until) = self.gather_until {
            self.gather_until = Some(until.min(now + GATHER_GRACE));
        }
    }

    fn finish_gathering(&mut self, ctx: &mut Ctx) {
        self.gather_until = None;
        for tx in self.gather_tx.values_mut() {
            tx.next = None;
        }
        let ice = Ice {
            ufrag: self.local_ice.0.clone(),
            pwd: self.local_ice.1.clone(),
            fingerprint: self.local_ice.2,
            candidates: self.local_candidates(),
        };
        debug_assert!(ice.validate().is_ok());
        if self.role == Role::Device && !self.remote_applied {
            self.keepalive_at = Some(ctx.now + KEEPALIVE);
        }
        self.emit(ctx, EventKind::Gathered(ice.to_json()));
    }

    /// `ice.c`: one candidate per address family first (the server-reflexive one if there is
    /// one, otherwise the best global host one), then the others by priority, highest first.
    fn local_candidates(&mut self) -> Vec<String> {
        let mut all: Vec<Compact> = Vec::new();
        for s in self.socks.iter().filter(|s| !s.dead) {
            if (self.allow_any_class || wire::is_signaled_ip(s.local.ip()))
                && let Some(c) = Candidate::host(s.local, "udp")
                    .ok()
                    .and_then(|c| compact(&c))
            {
                all.push(c);
            }
            // The router's mapping before the STUN server's: it holds for any peer.
            for m in [s.mapped, s.srflx.filter(|m| Some(*m) != s.mapped)]
                .into_iter()
                .flatten()
            {
                if let Some(c) = Candidate::server_reflexive(m, s.local, "udp")
                    .ok()
                    .and_then(|c| compact(&c))
                {
                    all.push(c);
                }
            }
        }
        all.sort_by_key(|c| std::cmp::Reverse(c.priority));
        let mut first: Vec<Compact> = Vec::new();
        for v6 in [false, true] {
            let fam = |c: &&Compact| c.addr.is_ipv6() == v6;
            let pick = all
                .iter()
                .filter(fam)
                .find(|c| c.kind == CandidateType::Srflx)
                .or_else(|| all.iter().find(fam));
            if let Some(c) = pick {
                first.push(c.clone());
            }
        }
        let mut out: Vec<String> = first.iter().map(Compact::to_string).collect();
        for c in &all {
            if !first.contains(c) {
                out.push(c.to_string());
            }
        }
        out.truncate(wire::MAX_CANDIDATES);
        out
    }

    /// A datagram for one of the gatherer's transactions. Returns false if it isn't one.
    fn gatherer_input(
        &mut self,
        ctx: &mut Ctx,
        sock: usize,
        from: SocketAddr,
        data: &[u8],
    ) -> bool {
        let Some((_, id)) = stun::header(data) else {
            return false;
        };
        let Some(tx) = self.gather_tx.get(&id) else {
            return false;
        };
        if tx.sock != sock || tx.server != from {
            return true;
        }
        let Some(mapped) = stun::mapped_address(data, &id) else {
            return true;
        };
        if !(self.allow_any_class || wire::is_signaled_ip(mapped.ip())) {
            return true;
        }
        // Port 0 is no address, and str0m takes a mapped address only of its socket's family:
        // wait for another answer.
        if mapped.port() == 0 || mapped.is_ipv4() != self.socks[sock].local.is_ipv4() {
            return true;
        }
        if self.socks[sock].answered {
            return true;
        }
        // A mapping counts only while gathering lasts, by the clock when it is applied, not
        // when this step began. (Between this check and the end of the step, a few
        // microseconds can still pass; that is the residual window.)
        let now = ctx.now.max(Instant::now());
        match self.gather_until {
            Some(until) if now < until => {}
            Some(_) => {
                ctx.now = now;
                self.gather_step(ctx);
                return true;
            }
            None => return true,
        }
        let s = &mut self.socks[sock];
        s.answered = true;
        s.srflx_server = Some(from);
        if mapped != s.local {
            s.srflx = Some(mapped);
            if let Ok(c) = Candidate::server_reflexive(mapped, s.local, "udp") {
                self.rtc.add_local_candidate(c);
            }
            self.shorten_gathering(now);
        }
        for tx in self.gather_tx.values_mut().filter(|t| t.sock == sock) {
            tx.next = None;
        }
        self.gather_step(ctx);
        true
    }

    // Port mapping.

    /// Sends the mapping's requests that are due; a mapping that gave up lets gathering end,
    /// and one that lapsed takes its candidate out of str0m.
    fn map_step(&mut self, ctx: &mut Ctx) {
        let Some(m) = self.mapping.as_mut() else {
            return;
        };
        let (sock, gateway) = (m.sock, m.gateway);
        let datagrams = m.poll(ctx.now);
        let lapsed = !m.pending() && m.external().is_none();
        for d in datagrams {
            self.send_mapping(ctx, sock, gateway, &d);
        }
        if lapsed {
            self.retract_mapped(sock);
        }
    }

    /// The default gateway was looked up: the mapping is asked for, if gathering still lasts
    /// and the gateway's address is private.
    pub fn gateway_found(&mut self, ctx: &mut Ctx, gateway: Option<std::net::Ipv4Addr>) {
        let Some((sock, local)) = self.map_pending.take() else {
            return;
        };
        // An answer after gathering's limit comes too late to be signaled.
        let Some(until) = self.gather_until.filter(|_| !self.closed) else {
            return;
        };
        if ctx.now >= until {
            self.finish_gathering(ctx);
            return;
        }
        if let Some(g) = gateway.filter(std::net::Ipv4Addr::is_private)
            && !self.socks[sock].dead
        {
            let to = SocketAddr::new(g.into(), portmap::SERVER_PORT);
            self.mapping = Some(Mapping::new(sock, local, to, ctx.now));
            self.map_step(ctx);
        }
        self.gather_step(ctx);
    }

    /// A request to the router: under the budget, and apart from the socket's health. A
    /// request that can't be sent is as one lost; ICE's own sends judge the socket.
    fn send_mapping(&mut self, ctx: &mut Ctx, sock: usize, to: SocketAddr, data: &[u8]) {
        let s = &self.socks[sock];
        if s.dead || !ctx.budget.allow(to.ip(), Instant::now()) {
            return;
        }
        let _ = s.io.send_to(data, to);
    }

    /// The router's mapping for `sock` changed or lapsed: its candidate leaves str0m, unless
    /// the STUN server's mapping is the same address.
    fn retract_mapped(&mut self, sock: usize) {
        let s = &mut self.socks[sock];
        let Some(m) = s.mapped.take() else {
            return;
        };
        if s.srflx != Some(m)
            && let Ok(c) = Candidate::server_reflexive(m, s.local, "udp")
        {
            self.rtc.direct_api().invalidate_candidate(&c);
        }
    }

    /// A datagram from the router about the mapping. Returns false if it isn't one.
    fn mapping_input(&mut self, ctx: &mut Ctx, sock: usize, from: SocketAddr, data: &[u8]) -> bool {
        let Some(m) = self.mapping.as_mut() else {
            return false;
        };
        let now = ctx.now.max(Instant::now());
        match m.input(sock, from, data, now) {
            portmap::Outcome::Ignored => return false,
            portmap::Outcome::Mapped(external) => {
                let external = SocketAddr::V4(external);
                if self.socks[sock].mapped.is_some_and(|m| m != external) {
                    self.retract_mapped(sock);
                }
                let s = &mut self.socks[sock];
                // Signaled only while gathering lasts; a renewal to the same address keeps it.
                if self.gather_until.is_some_and(|until| now < until)
                    && s.mapped.is_none()
                    && external != s.local
                    && (self.allow_any_class || wire::is_signaled_ip(external.ip()))
                {
                    s.mapped = Some(external);
                    if let Ok(c) = Candidate::server_reflexive(external, s.local, "udp") {
                        self.rtc.add_local_candidate(c);
                    }
                    self.shorten_gathering(now);
                }
            }
            portmap::Outcome::Partial | portmap::Outcome::Failed => {}
        }
        // A switch to NAT-PMP asks again at once.
        self.map_step(ctx);
        if self.gather_until.is_some() {
            self.gather_step(ctx);
        }
        true
    }

    /// Deletes the mapping, best effort, while its socket can still send.
    fn unmap(&mut self) {
        let Some(m) = self.mapping.take() else {
            return;
        };
        if let Some(s) = self.socks.get(m.sock).filter(|s| !s.dead) {
            for d in m.delete() {
                let _ = s.io.send_to(&d, m.gateway);
            }
        }
    }

    fn send_keepalives(&mut self, ctx: &mut Ctx) {
        let targets: Vec<(usize, SocketAddr)> = self
            .socks
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.dead && s.srflx.is_some())
            .filter_map(|(i, s)| Some((i, s.srflx_server?)))
            .collect();
        for (sock, server) in targets {
            let id = stun::random_txid();
            self.gather_tx.insert(
                id,
                GatherTx {
                    sock,
                    server,
                    sent: GATHER_RETRANSMITS.len() + 1,
                    next: None,
                },
            );
            self.send_stun(ctx, sock, server, &stun::binding_request(id));
        }
    }

    // The peer's values.

    pub fn apply_remote(&mut self, ctx: &mut Ctx, ice: Ice, open_by: Instant) {
        self.open_by = self.open_by.min(open_by);
        self.remote_applied = true;
        self.keepalive_at = None;
        let device = self.role == Role::Device;
        self.remote_pwd = Some(ice.pwd.clone());
        let mut api = self.rtc.direct_api();
        api.set_remote_ice_credentials(IceCreds {
            ufrag: ice.ufrag.clone(),
            pass: ice.pwd.clone(),
        });
        api.set_remote_fingerprint(Fingerprint {
            hash_func: "sha-256".into(),
            bytes: ice.fingerprint.to_vec(),
        });
        // The DTLS and SCTP roles follow the attempt's direction, whatever ICE decides.
        if let Err(e) = api.start_dtls(device) {
            return self.close(ctx, Reason::Internal, format!("starting DTLS: {e}"));
        }
        api.start_sctp(device);
        let id = api.create_data_channel(ChannelConfig {
            label: LABEL.into(),
            ordered: true,
            reliability: Reliability::Reliable,
            negotiated: Some(0),
            protocol: String::new(),
        });
        self.chan = Some(id);
        let live = |v6: bool| {
            self.socks
                .iter()
                .filter(|s| !s.dead && s.local.is_ipv6() == v6)
                .count()
        };
        let (v4, v6) = (live(false), live(true));
        let mut pairs = 0;
        for c in ice
            .usable_candidates(self.allow_any_class)
            .into_iter()
            .take(MAX_REMOTE)
        {
            let n = if c.addr.is_ipv6() { v6 } else { v4 };
            if pairs + n > MAX_PAIRS {
                break;
            }
            pairs += n;
            self.rtc.add_remote_candidate(remote_candidate(&c));
            self.remote.push(c);
        }
        self.drain(ctx);
    }

    // Driving str0m.

    /// One datagram received on socket `sock`.
    pub fn input(&mut self, ctx: &mut Ctx, sock: usize, from: SocketAddr, data: &[u8]) {
        if self.closed
            || self.mapping_input(ctx, sock, from, data)
            || self.gatherer_input(ctx, sock, from, data)
        {
            return;
        }
        let local = self.socks[sock].local;
        if !self.guard.inbound(local, from, data) {
            return;
        }
        let Ok(contents) = data.try_into() else {
            return;
        };
        let input = Input::Receive(
            ctx.now,
            Receive {
                proto: Protocol::Udp,
                source: from,
                destination: local,
                contents,
            },
        );
        if let Some((kind, _)) = stun::header(data) {
            if !self.rtc.accepts(&input) {
                return;
            }
            // `accepts` takes any STUN from the nominated remote address without checking
            // it, so the tuple for DTLS is validated by our own check: MESSAGE-INTEGRITY with
            // our password for a request, the peer's for a success response, and FINGERPRINT.
            let key = match kind {
                stun::BINDING_REQUEST => Some(self.local_ice.1.as_str()),
                stun::BINDING_SUCCESS => self.remote_pwd.as_deref(),
                _ => None,
            };
            if key.is_some_and(|k| stun::verify(data, k.as_bytes())) {
                self.guard.authenticated(local, from);
            }
        }
        match self.rtc.handle_input(input) {
            Ok(()) => self.drain(ctx),
            Err(e) => self.fail(ctx, e),
        }
    }

    fn fail(&mut self, ctx: &mut Ctx, e: str0m::RtcError) {
        let detail = e.to_string();
        let reason = match &e {
            str0m::RtcError::RemoteSdp(m) if m.contains("fingerprint") => Reason::Fingerprint,
            _ => Reason::Protocol,
        };
        self.close(ctx, reason, detail);
    }

    /// Drains str0m's output until it returns a timeout.
    pub(crate) fn drain(&mut self, ctx: &mut Ctx) {
        loop {
            match self.rtc.poll_output() {
                Ok(Output::Timeout(t)) => {
                    self.rtc_timeout = t;
                    return;
                }
                Ok(Output::Transmit(t)) => {
                    self.transmit(ctx, t.source, t.destination, &t.contents);
                }
                Ok(Output::Event(e)) => {
                    if !self.closed {
                        self.on_event(ctx, e);
                    }
                }
                Err(e) => {
                    if !self.closed {
                        self.fail(ctx, e);
                    }
                    return;
                }
            }
            if !self.rtc.is_alive() {
                return;
            }
        }
    }

    fn transmit(&mut self, ctx: &mut Ctx, src: SocketAddr, dst: SocketAddr, data: &[u8]) {
        let Some(i) = self.socks.iter().position(|s| s.local == src && !s.dead) else {
            return;
        };
        // The budget counts each datagram at the time it is sent.
        match self
            .guard
            .outbound(src, dst, data, Instant::now(), ctx.budget)
        {
            Verdict::Send => {}
            Verdict::Drop(_) => return,
            Verdict::TooManyPairs => {
                return self.close(ctx, Reason::Protocol, "more than 16 candidate pairs");
            }
        }
        if stun::header(data).is_none() && stun::is_dtls(data) {
            self.last_dtls = Some((src, dst));
        }
        self.str0m_dests.insert(dst);
        self.send_raw(ctx, i, dst, data);
    }

    /// The gatherer's own requests: under the budget, not str0m's pairs.
    fn send_stun(&mut self, ctx: &mut Ctx, sock: usize, to: SocketAddr, data: &[u8]) {
        if self.socks[sock].dead || !ctx.budget.allow(to.ip(), Instant::now()) {
            return;
        }
        self.send_raw(ctx, sock, to, data);
    }

    fn send_raw(&mut self, ctx: &mut Ctx, i: usize, to: SocketAddr, data: &[u8]) {
        let now = ctx.now;
        let s = &mut self.socks[i];
        if s.failed.get(&to).is_some_and(|&t| now < t + RETRY_FAILED) {
            // Not sent: the destination failed on this socket. It counts as another failure.
            return self.send_failed(ctx, i, to);
        }
        match s.io.send_to(data, to) {
            Ok(_) => {
                s.failures.insert(to, 0);
                s.failed.remove(&to);
            }
            Err(e) => {
                let kind = classify(&e);
                s.last_error = e.to_string();
                if kind == SendError::Socket {
                    return self.drop_socket(ctx, i, &e.to_string());
                }
                if kind == SendError::Destination {
                    s.failed.insert(to, now);
                }
                self.send_failed(ctx, i, to);
            }
        }
    }

    /// Counts a failed send. 5 in a row toward a failed destination take its pairs out of
    /// str0m; 5 in a row toward every destination the socket tried drop the socket.
    fn send_failed(&mut self, ctx: &mut Ctx, i: usize, to: SocketAddr) {
        let s = &mut self.socks[i];
        let n = s.failures.entry(to).or_insert(0);
        *n += 1;
        if *n >= MAX_SEND_FAILURES && s.failed.contains_key(&to) {
            self.forget_if_unreachable(to);
        }
        let s = &self.socks[i];
        if s.failures.values().all(|&n| n >= MAX_SEND_FAILURES) {
            let why = format!("every destination failed: {}", s.last_error);
            self.drop_socket(ctx, i, &why);
        }
    }

    /// A destination's own errors stop it on a socket. Once no live socket of its family can
    /// reach it, str0m drops its candidate and every pair toward it, so ICE moves on at once
    /// instead of waiting for those checks to time out.
    fn forget_if_unreachable(&mut self, to: SocketAddr) {
        if self.forgotten.contains(&to) || !self.str0m_dests.contains(&to) {
            return;
        }
        let mut family = self
            .socks
            .iter()
            .filter(|s| !s.dead && s.local.is_ipv6() == to.is_ipv6())
            .peekable();
        // Without a live socket of its family, its pairs left with their local candidates.
        let unreachable = family.peek().is_some()
            && family.all(|s| {
                s.failed.contains_key(&to)
                    && s.failures.get(&to).is_some_and(|&n| n >= MAX_SEND_FAILURES)
            });
        if !unreachable {
            return;
        }
        self.forgotten.insert(to);
        // By address, whatever the candidate came from: signaled, or peer-reflexive as str0m
        // learned it. str0m matches a candidate by address, base, related address, type and
        // protocol, which these rebuild for each type; a peer-reflexive one it would learn
        // again from a later check is refused, since its address was discarded.
        for kind in [
            CandidateKind::Host,
            CandidateKind::ServerReflexive,
            CandidateKind::PeerReflexive,
        ] {
            let c =
                Candidate::from_parts("0".into(), 1, Protocol::Udp, 1, to, kind, None, None, None);
            self.rtc.direct_api().invalidate_candidate(&c);
        }
    }

    /// Drops a socket and its candidates; the others carry on.
    pub fn drop_socket(&mut self, ctx: &mut Ctx, i: usize, why: &str) {
        let s = &mut self.socks[i];
        if s.dead {
            return;
        }
        s.dead = true;
        let _ = ctx.registry.deregister(&mut s.io);
        let local = s.local;
        let reflexive = [s.srflx, s.mapped];
        if self.mapping.as_ref().is_some_and(|m| m.sock == i) {
            // Its socket can't renew it, nor delete it: it lapses at the end of its lifetime.
            self.mapping = None;
        }
        if self.map_pending.is_some_and(|(sock, _)| sock == i) {
            // Nothing to map on it, and gathering needn't wait for the gateway.
            self.map_pending = None;
        }
        let mut api = self.rtc.direct_api();
        if let Ok(c) = Candidate::host(local, "udp") {
            api.invalidate_candidate(&c);
        }
        for m in reflexive.into_iter().flatten() {
            if let Ok(c) = Candidate::server_reflexive(m, local, "udp") {
                api.invalidate_candidate(&c);
            }
        }
        // The sockets left may now have failed some destination between them.
        let remotes: Vec<SocketAddr> = self.str0m_dests.iter().copied().collect();
        for to in remotes {
            self.forget_if_unreachable(to);
        }
        if self.socks.iter().all(|s| s.dead) {
            self.close(
                ctx,
                Reason::NoCandidates,
                format!("no usable local socket ({why})"),
            );
        } else if self.gather_until.is_some() {
            self.gather_step(ctx);
        }
    }

    fn on_event(&mut self, ctx: &mut Ctx, e: str0m::Event) {
        use str0m::Event as E;
        // Deadlines hold at the time of processing: a channel that opens after `open_by`, or a
        // path back after the reconnect limit, comes too late, and so does the message that
        // would finish a frame after its 10 s. For the events that would open the channel,
        // clear the limit or finish a frame, the clock is read again here rather than taken
        // from the start of the step. (Between this check and the end of the step, a few
        // microseconds can still pass; that is the residual window.)
        if matches!(
            e,
            E::ChannelOpen(..)
                | E::ChannelData(..)
                | E::IceConnectionStateChange(
                    IceConnectionState::Connected | IceConnectionState::Completed
                )
        ) {
            ctx.now = ctx.now.max(Instant::now());
        }
        if self.expire(ctx) {
            return;
        }
        match e {
            E::IceConnectionStateChange(s) => match s {
                IceConnectionState::Connected | IceConnectionState::Completed => {
                    self.disconnected_at = None;
                }
                IceConnectionState::Disconnected if self.open => {
                    self.disconnected_at.get_or_insert(ctx.now);
                }
                _ => {}
            },
            E::ChannelOpen(id, _) if Some(id) == self.chan => {
                if let Some(mut ch) = self.rtc.channel(id) {
                    ch.set_buffered_amount_low_threshold(LOW_THRESHOLD);
                }
                self.open = true;
                self.guard.open = true;
                self.keepalive_at = None;
                self.flags.open.store(true, Ordering::Release);
                let path = self.path();
                self.emit(ctx, EventKind::Open(path));
            }
            E::ChannelData(d) if Some(d.id) == self.chan => self.on_message(ctx, &d.data),
            E::ChannelBufferedAmountLow(id) if Some(id) == self.chan => self.flush(ctx),
            E::ChannelClose(id) if Some(id) == self.chan => {
                self.close(ctx, Reason::PeerClosed, "the peer closed the channel");
            }
            E::Closed => self.close(ctx, Reason::PeerClosed, "the peer closed the session"),
            _ => {}
        }
    }

    /// The selected pair, as DTLS uses it.
    fn path(&self) -> String {
        let Some((l, r)) = self.last_dtls else {
            return String::new();
        };
        let mut local = format!("host {l}");
        if let Some(s) = self.socks.iter().find(|s| s.local == l) {
            if let Some(m) = s.srflx {
                local.push_str(&format!(" (srflx {m})"));
            }
            let held = self
                .mapping
                .as_ref()
                .filter(|m| self.socks.get(m.sock).is_some_and(|m| m.local == l))
                .and_then(Mapping::external);
            if let Some(m) = held {
                local.push_str(&format!(" (mapped {m})"));
            }
        }
        let kind = self
            .remote
            .iter()
            .find(|c| c.addr == r)
            .map_or("prflx", |c| c.kind.as_str());
        format!("{local} -> {kind} {r}")
    }

    // Frames.

    fn on_message(&mut self, ctx: &mut Ctx, data: &[u8]) {
        self.take_consumed();
        match self.reasm.push(data, ctx.now) {
            Err(e) => self.close(ctx, Reason::Protocol, e.to_string()),
            Ok(None) => {}
            Ok(Some(frame)) => {
                if self.unconsumed.len() >= MAX_UNCONSUMED_FRAMES
                    || self.unconsumed_bytes + frame.len() > MAX_UNCONSUMED_BYTES
                {
                    return self.close(
                        ctx,
                        Reason::Flooding,
                        "the peer sent more than the caller consumed",
                    );
                }
                self.unconsumed.push_back(frame.len());
                self.unconsumed_bytes += frame.len();
                self.emit(ctx, EventKind::Frame(frame));
            }
        }
    }

    /// Applies the caller's acknowledgements: `consumed` adds to a counter the thread reads
    /// before it counts each new frame, without waiting behind the command queue.
    fn take_consumed(&mut self) {
        let n = self.flags.consumed.swap(0, Ordering::AcqRel);
        for _ in 0..n {
            match self.unconsumed.pop_front() {
                Some(len) => self.unconsumed_bytes -= len,
                None => break,
            }
        }
    }

    pub fn send(&mut self, ctx: &mut Ctx, frame: Vec<u8>) {
        if self.closed || !self.open {
            return;
        }
        if self.queue.len() >= SEND_QUEUE {
            return self.close(ctx, Reason::SendQueueFull, "the send queue is full");
        }
        self.queue.push_back(frame);
        self.flush(ctx);
    }

    /// Hands queued frames to SCTP one message at a time, from the current offset.
    fn flush(&mut self, ctx: &mut Ctx) {
        let Some(id) = self.chan.filter(|_| self.open && !self.closed) else {
            return;
        };
        let before = self.written;
        let mut error = None;
        'frames: while let Some(frame) = self.queue.front() {
            loop {
                let (msg, next) = wire::message_at(frame, self.offset);
                let Some(mut ch) = self.rtc.channel(id) else {
                    error = Some("the channel is gone".to_string());
                    break 'frames;
                };
                match ch.write(true, &msg) {
                    Ok(true) => {}
                    Ok(false) => break 'frames,
                    Err(e) => {
                        error = Some(e.to_string());
                        break 'frames;
                    }
                }
                if next == frame.len() {
                    self.queue.pop_front();
                    self.offset = 0;
                    self.written += 1;
                    break;
                }
                self.offset = next;
            }
        }
        // SCTP has taken these frames: `written` goes out before anything the drain may end
        // the attempt with.
        if self.written != before {
            self.emit(ctx, EventKind::Written(self.written));
        }
        if let Some(e) = error {
            return self.close(ctx, Reason::Protocol, e);
        }
        self.drain(ctx);
    }

    // Timers.

    pub fn deadline(&self) -> Instant {
        let mut d = self.rtc_timeout;
        let mut at = |t: Option<Instant>| {
            if let Some(t) = t {
                d = d.min(t);
            }
        };
        at((!self.open).then_some(self.open_by));
        at(self.gather_until);
        at(self.gather_tx.values().filter_map(|t| t.next).min());
        at(self.mapping.as_ref().and_then(Mapping::deadline));
        at(self.keepalive_at);
        at(self.disconnected_at.map(|t| t + RECONNECT_LIMIT));
        at(self.reasm.deadline());
        d
    }

    /// Closes the attempt if one of its deadlines has passed at `ctx.now`. The worker calls it
    /// before every step, so input that comes after a deadline never counts.
    pub fn expire(&mut self, ctx: &mut Ctx) -> bool {
        let now = ctx.now;
        if self.closed {
            return true;
        }
        if !self.open && now >= self.open_by {
            let detail = self.not_connected_detail();
            self.close(ctx, Reason::NotConnected, detail);
        } else if self
            .disconnected_at
            .is_some_and(|t| now >= t + RECONNECT_LIMIT)
        {
            self.close(
                ctx,
                Reason::Disconnected,
                "the path didn't come back within 10 s",
            );
        } else if self.reasm.check(now).is_err() {
            self.close(
                ctx,
                Reason::Protocol,
                "a frame was left unfinished for 10 s",
            );
        }
        self.closed
    }

    pub fn on_timeout(&mut self, ctx: &mut Ctx) {
        let now = ctx.now;
        if self.expire(ctx) {
            return;
        }
        self.map_step(ctx);
        if self.gather_until.is_some() || self.gather_tx.values().any(|t| t.next.is_some()) {
            self.gather_step(ctx);
        }
        if self.keepalive_at.is_some_and(|t| now >= t) {
            self.keepalive_at = Some(now + KEEPALIVE);
            self.send_keepalives(ctx);
        }
        if now >= self.rtc_timeout && !self.closed {
            match self.rtc.handle_input(Input::Timeout(now)) {
                Ok(()) => self.drain(ctx),
                Err(e) => self.fail(ctx, e),
            }
        }
    }

    /// Which families (IPv4, IPv6) this side has live sockets in, and the peer candidates.
    fn families(&self) -> ((bool, bool), (bool, bool)) {
        let ours = |v6: bool| {
            self.socks
                .iter()
                .any(|s| !s.dead && s.local.is_ipv6() == v6)
        };
        let theirs = |v6: bool| self.remote.iter().any(|c| c.addr.is_ipv6() == v6);
        ((ours(false), ours(true)), (theirs(false), theirs(true)))
    }

    fn common_family(&self) -> bool {
        let ((o4, o6), (t4, t6)) = self.families();
        (o4 && t4) || (o6 && t6)
    }

    fn not_connected_detail(&self) -> String {
        if !self.remote_applied {
            return "the peer's candidates never arrived".into();
        }
        if !self.common_family() {
            let (ours, theirs) = self.families();
            let name = |(v4, v6): (bool, bool)| match (v4, v6) {
                (true, true) => "IPv4 and IPv6",
                (true, false) => "IPv4",
                (false, true) => "IPv6",
                (false, false) => "none",
            };
            return format!(
                "the two sides have no address family in common (this side {}, the peer {})",
                name(ours),
                name(theirs)
            );
        }
        if !self.guard.answered {
            return "no candidate pair answered".into();
        }
        "a candidate pair answered, but DTLS or SCTP didn't finish".into()
    }

    #[cfg(test)]
    pub fn test_rtc(&mut self) -> (&mut str0m::Rtc, Option<ChannelId>) {
        (&mut self.rtc, self.chan)
    }

    #[cfg(test)]
    pub fn test_open_by(&self) -> Instant {
        self.open_by
    }

    #[cfg(test)]
    pub fn test_keepalive_due(&self) -> Option<Instant> {
        self.keepalive_at
    }

    #[cfg(test)]
    pub fn test_event(&mut self, ctx: &mut Ctx, e: str0m::Event) {
        self.on_event(ctx, e);
    }

    #[cfg(test)]
    pub fn test_guard_mut(&mut self) -> &mut Guard {
        &mut self.guard
    }

    #[cfg(test)]
    pub fn test_failures(&self, sock: usize, to: SocketAddr) -> Option<u32> {
        self.socks[sock].failures.get(&to).copied()
    }

    #[cfg(test)]
    pub fn test_forgotten(&self, to: SocketAddr) -> bool {
        self.forgotten.contains(&to)
    }

    /// Marks `to` failed on socket `sock` and counts 5 failed sends toward it.
    #[cfg(test)]
    pub fn test_fail_destination(&mut self, ctx: &mut Ctx, sock: usize, to: SocketAddr) {
        self.socks[sock].failed.insert(to, ctx.now);
        for _ in 0..MAX_SEND_FAILURES {
            self.send_failed(ctx, sock, to);
        }
    }

    #[cfg(test)]
    pub fn test_validated(&self, sock: usize, from: SocketAddr) -> bool {
        self.guard.test_validated(self.socks[sock].local, from)
    }

    /// One data channel message, as received at `ctx.now`.
    #[cfg(test)]
    pub fn test_message(&mut self, ctx: &mut Ctx, data: &[u8]) {
        self.on_message(ctx, data);
    }

    #[cfg(test)]
    pub fn test_local_ufrag(&self) -> &str {
        &self.local_ice.0
    }

    #[cfg(test)]
    pub fn test_nominated(&self) -> Option<(SocketAddr, SocketAddr)> {
        self.last_dtls
    }
}

/// A signaled candidate as str0m takes it, and as it is matched again to drop it.
fn remote_candidate(c: &Compact) -> Candidate {
    let kind = match c.kind {
        CandidateType::Host => CandidateKind::Host,
        CandidateType::Srflx => CandidateKind::ServerReflexive,
    };
    Candidate::from_parts(
        c.foundation.clone(),
        1,
        Protocol::Udp,
        c.priority,
        c.addr,
        kind,
        None,
        None,
        None,
    )
}

/// The compact form of a str0m candidate: its foundation and priority as str0m computes them.
fn compact(c: &Candidate) -> Option<Compact> {
    let sdp = c.to_sdp_string();
    let foundation = sdp
        .strip_prefix("candidate:")?
        .split(' ')
        .next()?
        .to_owned();
    let kind = match c.kind() {
        CandidateKind::Host => CandidateType::Host,
        CandidateKind::ServerReflexive => CandidateType::Srflx,
        _ => return None,
    };
    let out = Compact {
        foundation,
        component: 1,
        priority: c.prio(),
        addr: c.addr(),
        kind,
    };
    Compact::parse(&out.to_string()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sctp_cap_and_threshold_invariant() {
        // A refusal is always followed by a crossing below the threshold.
        assert!(MAX_BUFFERED - LOW_THRESHOLD > MAX_MESSAGE_SIZE as usize);
        assert_eq!(MAX_MESSAGE_SIZE as usize, wire::MAX_MESSAGE);
    }

    #[test]
    fn credentials_are_random_ice_chars_within_limits() {
        let a = ice_string(UFRAG_CHARS);
        let b = ice_string(PWD_CHARS);
        assert!(wire::UFRAG_LEN.contains(&a.len()) && wire::PWD_LEN.contains(&b.len()));
        assert!(a.bytes().chain(b.bytes()).all(wire::is_ice_char));
        assert_ne!(ice_string(PWD_CHARS), b);
    }

    #[test]
    fn compact_candidates() {
        let h = Candidate::host("8.8.8.8:5000".parse().unwrap(), "udp").unwrap();
        let c = compact(&h).unwrap();
        assert_eq!(c.kind, CandidateType::Host);
        assert_eq!(c.priority, h.prio());
        let r = Candidate::server_reflexive(
            "8.8.4.4:6000".parse().unwrap(),
            "192.168.1.2:5000".parse().unwrap(),
            "udp",
        )
        .unwrap();
        let c = compact(&r).unwrap();
        // No related address: a private base never appears in signaling.
        assert_eq!(c.to_string().split(' ').count(), 6);
        assert!(c.to_string().ends_with(" 8.8.4.4 6000 srflx"));
    }
}
