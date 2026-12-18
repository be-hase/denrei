//! The bounds `denrei-rtc` enforces at the datagram layer, below str0m
//! (docs/spec/04-transport.md#ice, Bounds): destination classes, the pair cap, the tuple
//! check, the per-destination outbound budget, and which sources may reach DTLS. Every
//! datagram str0m emits or receives passes through here.

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::Hash;
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use denrei_proto::rtc::is_signaled_ip;

use crate::stun::{self, BINDING_ERROR, BINDING_REQUEST, BINDING_SUCCESS, TxId};

/// Distinct (local socket, remote address) tuples per attempt.
pub const MAX_PAIRS: usize = 16;
/// Outgoing datagrams per destination address per rolling minute. Once the channel is open,
/// DTLS records are outside it; STUN always counts.
pub const BUDGET_PER_MINUTE: u32 = 1280;
const BUDGET_WINDOW: Duration = Duration::from_secs(60);
/// Transactions remembered for the tuple check and for peer-reflexive answers.
const MAX_TRANSACTIONS: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Send,
    /// Dropped silently, as if lost.
    Drop(Dropped),
    /// The transmit would make a 17th pair: drop it and close the attempt with `protocol`.
    TooManyPairs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dropped {
    /// Outside the signaled classes, and not a peer-reflexive address.
    Class,
    /// Over the destination's budget.
    Budget,
}

/// A map that forgets its oldest entries beyond a fixed size.
#[derive(Debug)]
struct Recent<K, V> {
    map: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K: Hash + Eq + Copy, V> Recent<K, V> {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn insert(&mut self, k: K, v: V) {
        if self.map.insert(k, v).is_none() {
            self.order.push_back(k);
            if self.order.len() > MAX_TRANSACTIONS
                && let Some(old) = self.order.pop_front()
            {
                self.map.remove(&old);
            }
        }
    }

    fn get(&self, k: &K) -> Option<&V> {
        self.map.get(k)
    }
}

/// The rolling budget of one instance, per destination IP address, across its attempts. It is
/// exact: it keeps the send time of each datagram counted in the last minute, at most
/// [`BUDGET_PER_MINUTE`] per destination, so no 60-second window ever holds more.
#[derive(Debug, Default)]
pub struct Budget {
    /// Per destination: when each counted datagram went out, oldest first.
    windows: HashMap<IpAddr, VecDeque<Instant>>,
}

impl Budget {
    pub fn new() -> Self {
        Self::default()
    }

    /// Counts one datagram toward `ip`, or refuses it when the last minute is full: the
    /// window is (now - 60 s, now].
    pub fn allow(&mut self, ip: IpAddr, now: Instant) -> bool {
        let w = self.windows.entry(ip).or_default();
        while w.front().is_some_and(|&t| t + BUDGET_WINDOW <= now) {
            w.pop_front();
        }
        if w.len() >= BUDGET_PER_MINUTE as usize {
            return false;
        }
        w.push_back(now);
        true
    }

    /// Forgets destinations with nothing in the last minute.
    pub fn prune(&mut self, now: Instant) {
        self.windows
            .retain(|_, w| w.back().is_some_and(|&t| t + BUDGET_WINDOW > now));
    }

    pub const PRUNE_EVERY: Duration = Duration::from_secs(10);
}

/// The per-attempt state of the datagram-layer checks.
#[derive(Debug)]
pub struct Guard {
    allow_any_class: bool,
    pairs: HashSet<(SocketAddr, SocketAddr)>,
    /// str0m's Binding requests: transaction id -> (local socket, destination).
    requests: Recent<TxId, (SocketAddr, SocketAddr)>,
    /// Binding requests received: transaction id -> (local socket, source).
    incoming: Recent<TxId, (SocketAddr, SocketAddr)>,
    /// Addresses outside the signaled classes that sent an authenticated Binding request.
    peer_reflexive: HashSet<SocketAddr>,
    /// (local socket, remote address) tuples that completed an authenticated check: a Binding
    /// request or success response that str0m's agent accepted, with its integrity. Only
    /// these may send this attempt anything but STUN.
    validated: HashSet<(SocketAddr, SocketAddr)>,
    /// The attempt's channel is open: DTLS records are outside the budget.
    pub open: bool,
    /// A Binding response passed the tuple check (for the `not_connected` detail).
    pub answered: bool,
}

impl Guard {
    pub fn new(allow_any_class: bool) -> Self {
        Self {
            allow_any_class,
            pairs: HashSet::new(),
            requests: Recent::new(),
            incoming: Recent::new(),
            peer_reflexive: HashSet::new(),
            validated: HashSet::new(),
            open: false,
            answered: false,
        }
    }

    fn signaled(&self, ip: IpAddr) -> bool {
        self.allow_any_class || is_signaled_ip(ip)
    }

    /// Decides on one transmit from str0m, from socket `local` to `remote`.
    pub fn outbound(
        &mut self,
        local: SocketAddr,
        remote: SocketAddr,
        data: &[u8],
        now: Instant,
        budget: &mut Budget,
    ) -> Verdict {
        let head = stun::header(data);
        if !self.signaled(remote.ip()) && !self.peer_reflexive.contains(&remote) {
            // The answer to an authenticated check goes back to the address that sent it. str0m
            // answers only checks that carry the attempt's credentials, so its success response
            // to a request we saw from `remote` on this socket marks `remote` peer-reflexive.
            let answer = matches!(head, Some((BINDING_SUCCESS, id))
                if self.incoming.get(&id) == Some(&(local, remote)));
            if !answer {
                return Verdict::Drop(Dropped::Class);
            }
            self.peer_reflexive.insert(remote);
        }
        if !self.pairs.contains(&(local, remote)) {
            if self.pairs.len() >= MAX_PAIRS {
                return Verdict::TooManyPairs;
            }
            self.pairs.insert((local, remote));
        }
        if let Some((BINDING_REQUEST, id)) = head {
            self.requests.insert(id, (local, remote));
        }
        // Once the channel is open, DTLS goes only over a pair str0m nominated after
        // authenticated checks, so DTLS records are outside the budget. STUN never is.
        let exempt = self.open && head.is_none() && stun::is_dtls(data);
        if !exempt && !budget.allow(remote.ip(), now) {
            return Verdict::Drop(Dropped::Budget);
        }
        Verdict::Send
    }

    /// Whether a datagram received on socket `local` from `remote` may reach str0m. STUN that
    /// passes still needs str0m's acceptance; anything else (DTLS) passes only from a validated
    /// tuple, so a datagram from any other source can't reach the DTLS session, whose
    /// plaintext alerts before the handshake ends are unauthenticated.
    pub fn inbound(&mut self, local: SocketAddr, remote: SocketAddr, data: &[u8]) -> bool {
        match stun::header(data) {
            Some((BINDING_SUCCESS | BINDING_ERROR, id)) => {
                // The tuple check (RFC 8445, 7.2.5.2.1).
                if self.requests.get(&id) != Some(&(local, remote)) {
                    return false;
                }
                self.answered = true;
                true
            }
            Some((BINDING_REQUEST, id)) => {
                self.incoming.insert(id, (local, remote));
                true
            }
            Some(_) => true,
            None => self.validated.contains(&(local, remote)),
        }
    }

    /// str0m's agent accepted a Binding request or success response from `remote` on socket
    /// `local`, which checks its `MESSAGE-INTEGRITY`.
    pub fn authenticated(&mut self, local: SocketAddr, remote: SocketAddr) {
        self.validated.insert((local, remote));
    }

    #[cfg(test)]
    pub fn test_validated(&self, local: SocketAddr, remote: SocketAddr) -> bool {
        self.validated.contains(&(local, remote))
    }

    #[cfg(test)]
    pub fn pair_count(&self) -> usize {
        self.pairs.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stun::binding_request;

    fn a(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    fn success(id: TxId) -> Vec<u8> {
        crate::stun::binding_success(id, a("8.8.8.8:1"))
    }

    #[test]
    fn pair_cap() {
        let now = Instant::now();
        let mut b = Budget::new();
        let mut g = Guard::new(false);
        let local = a("8.8.4.4:5000");
        let req = binding_request([1; 12]);
        for i in 0..MAX_PAIRS {
            let r = SocketAddr::new("1.1.1.1".parse().unwrap(), 1000 + i as u16);
            assert_eq!(g.outbound(local, r, &req, now, &mut b), Verdict::Send);
            // A known tuple is not a new pair.
            assert_eq!(g.outbound(local, r, &req, now, &mut b), Verdict::Send);
        }
        assert_eq!(
            g.outbound(local, a("1.1.1.1:999"), &req, now, &mut b),
            Verdict::TooManyPairs
        );
        // Another socket to a known address is a new tuple too.
        assert_eq!(
            g.outbound(a("8.8.4.4:5001"), a("1.1.1.1:1000"), &req, now, &mut b),
            Verdict::TooManyPairs
        );
        assert_eq!(g.pair_count(), MAX_PAIRS);
    }

    #[test]
    fn budget_is_per_destination_and_rolls() {
        let t0 = Instant::now();
        let mut b = Budget::new();
        let ip: IpAddr = "1.1.1.1".parse().unwrap();
        for _ in 0..BUDGET_PER_MINUTE {
            assert!(b.allow(ip, t0));
        }
        assert!(!b.allow(ip, t0 + Duration::from_secs(59)));
        assert!(b.allow("1.0.0.1".parse().unwrap(), t0));
        assert!(b.allow(ip, t0 + Duration::from_secs(60)));
        b.prune(t0 + Duration::from_secs(200));
        assert!(b.windows.is_empty());
    }

    #[test]
    fn budget_has_no_boundary_burst() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut b = Budget::new();
        let ip: IpAddr = "1.1.1.1".parse().unwrap();
        for _ in 0..BUDGET_PER_MINUTE {
            assert!(b.allow(ip, ms(999)));
        }
        // A minute after the start of the second the burst went out in, but not after the
        // burst itself: still full.
        assert!(!b.allow(ip, ms(60_000)));
        assert!(!b.allow(ip, ms(60_998)));
        // A minute after the burst, all of it has left the window.
        for _ in 0..BUDGET_PER_MINUTE {
            assert!(b.allow(ip, ms(60_999)));
        }
        assert!(!b.allow(ip, ms(61_000)));
        // Spread out: never more than the limit in any 60 s.
        let mut b = Budget::new();
        let mut sent: Vec<u64> = Vec::new();
        for t in (0..180_000).step_by(7) {
            if b.allow(ip, ms(t)) {
                sent.push(t);
            }
        }
        for (i, &t) in sent.iter().enumerate() {
            let in_window = sent[i..].iter().take_while(|&&u| u < t + 60_000).count();
            assert!(in_window <= BUDGET_PER_MINUTE as usize, "at {t} ms");
        }
        assert!(sent.len() >= 3 * BUDGET_PER_MINUTE as usize);
    }

    #[test]
    fn budget_covers_every_datagram_until_open_and_stun_after() {
        let now = Instant::now();
        let mut b = Budget::new();
        let mut g = Guard::new(false);
        let (l, r) = (a("8.8.4.4:5000"), a("1.1.1.1:6000"));
        let dtls = [22u8, 0xfe, 0xfd, 0, 0];
        for _ in 0..BUDGET_PER_MINUTE {
            assert_eq!(g.outbound(l, r, &dtls, now, &mut b), Verdict::Send);
        }
        let resp = success([3; 12]);
        for data in [&dtls[..], &binding_request([2; 12]), &resp] {
            assert_eq!(
                g.outbound(l, r, data, now, &mut b),
                Verdict::Drop(Dropped::Budget)
            );
        }
        g.open = true;
        // DTLS records are exempt once open, on any pair str0m uses for them.
        assert_eq!(g.outbound(l, r, &dtls, now, &mut b), Verdict::Send);
        assert_eq!(
            g.outbound(a("8.8.4.4:5001"), r, &dtls, now, &mut b),
            Verdict::Send
        );
        // STUN stays under the budget.
        assert_eq!(
            g.outbound(l, r, &binding_request([4; 12]), now, &mut b),
            Verdict::Drop(Dropped::Budget)
        );
    }

    #[test]
    fn tuple_check() {
        let now = Instant::now();
        let mut b = Budget::new();
        let mut g = Guard::new(false);
        let (l1, l2) = (a("8.8.4.4:5000"), a("8.8.4.4:5001"));
        let (r1, r2) = (a("1.1.1.1:6000"), a("1.1.1.1:6001"));
        let id = [5; 12];
        assert_eq!(
            g.outbound(l1, r1, &binding_request(id), now, &mut b),
            Verdict::Send
        );
        let resp = success(id);
        assert!(!g.inbound(l1, r2, &resp), "another source");
        assert!(!g.inbound(l2, r1, &resp), "another socket");
        assert!(!g.inbound(l1, r1, &success([6; 12])), "unknown transaction");
        assert!(!g.answered);
        assert!(g.inbound(l1, r1, &resp));
        assert!(g.answered);
    }

    #[test]
    fn only_validated_tuples_reach_dtls() {
        let mut g = Guard::new(false);
        let (l1, l2) = (a("8.8.4.4:5000"), a("8.8.4.4:5001"));
        let (r1, r2) = (a("1.1.1.1:6000"), a("1.1.1.1:6001"));
        let alert = [21u8, 0xfe, 0xfd, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 2, 40];
        assert!(!g.inbound(l1, r1, &alert));
        g.authenticated(l1, r1);
        assert!(g.inbound(l1, r1, &alert));
        assert!(!g.inbound(l1, r2, &alert), "another source");
        assert!(!g.inbound(l2, r1, &alert), "another socket");
        // DTLS all the same with STUN's cookie in place.
        let mut disguised = alert.to_vec();
        disguised.resize(20, 0);
        disguised[4..8].copy_from_slice(&binding_request([1; 12])[4..8]);
        assert!(!g.inbound(l2, r2, &disguised));
        // STUN goes on to str0m's own checks.
        assert!(g.inbound(l2, r2, &binding_request([1; 12])));
    }

    #[test]
    fn unsignaled_destinations_only_as_peer_reflexive() {
        let now = Instant::now();
        let mut b = Budget::new();
        let mut g = Guard::new(false);
        let l = a("8.8.4.4:5000");
        let lan = a("192.168.1.20:7000");
        let id = [7; 12];
        assert_eq!(
            g.outbound(l, lan, &binding_request([8; 12]), now, &mut b),
            Verdict::Drop(Dropped::Class)
        );
        // An answer to a request nobody sent from there is not allowed either.
        assert_eq!(
            g.outbound(l, lan, &success(id), now, &mut b),
            Verdict::Drop(Dropped::Class)
        );
        // The request arrives on another socket: still no.
        assert!(g.inbound(a("8.8.4.4:5001"), lan, &binding_request(id)));
        assert_eq!(
            g.outbound(l, lan, &success(id), now, &mut b),
            Verdict::Drop(Dropped::Class)
        );
        // From that address on this socket, and str0m answers it: peer-reflexive from now on.
        assert!(g.inbound(l, lan, &binding_request(id)));
        assert_eq!(g.outbound(l, lan, &success(id), now, &mut b), Verdict::Send);
        assert_eq!(
            g.outbound(l, lan, &binding_request([9; 12]), now, &mut b),
            Verdict::Send
        );
        assert_eq!(
            g.outbound(
                l,
                a("192.168.1.20:7001"),
                &binding_request([9; 12]),
                now,
                &mut b
            ),
            Verdict::Drop(Dropped::Class)
        );
        // Tests may lift the classes; nothing else does.
        let mut t = Guard::new(true);
        assert_eq!(
            t.outbound(l, lan, &binding_request([8; 12]), now, &mut b),
            Verdict::Send
        );
    }
}
