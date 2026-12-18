//! Kani proofs of the answers of a router to PCP and NAT-PMP (docs/model/kani.md).

use super::*;

/// Any time within 136 years of one origin, to the nanosecond.
///
/// SAFETY: an `Instant` is whole numbers within their ranges, and zero is in them.
fn any_instant() -> Instant {
    let zero: Instant = unsafe { std::mem::zeroed() };
    let nanos: u32 = kani::any();
    kani::assume(nanos < 1_000_000_000);
    zero + Duration::new(kani::any::<u32>().into(), nanos)
}

/// Everything about a mapping that an answer may change.
type Changing = (
    State,
    Proto,
    (bool, bool),
    Option<SocketAddrV4>,
    bool,
    Option<Ipv4Addr>,
    Option<(u16, u32, Instant)>,
);
fn changing(m: &Mapping) -> Changing {
    (
        m.state.clone(),
        m.proto,
        (m.asked, m.waiting),
        m.granted,
        m.refused,
        m.pmp_ip,
        m.pmp_port,
    )
}

fn any_v4() -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::from(kani::any::<[u8; 4]>()), kani::any())
}

/// Any mapping for which [`holds`].
fn any_mapping() -> Mapping {
    let state = match kani::any::<u8>() {
        0 => State::Failed,
        1 => State::Asking {
            sent: kani::any(),
            next: any_instant(),
        },
        _ => State::Mapped {
            external: any_v4(),
            renew_at: any_instant(),
            expires: any_instant(),
        },
    };
    let m = Mapping {
        sock: kani::any(),
        gateway: SocketAddr::V4(any_v4()),
        internal: any_v4(),
        proto: if kani::any() {
            Proto::Pcp
        } else {
            Proto::NatPmp
        },
        nonce: kani::any(),
        state,
        asked: kani::any(),
        waiting: kani::any(),
        granted: kani::any::<bool>().then(any_v4),
        refused: kani::any(),
        pmp_ip: kani::any::<bool>().then(|| Ipv4Addr::from(kani::any::<[u8; 4]>())),
        pmp_port: kani::any::<bool>().then(|| (kani::any(), kani::any(), any_instant())),
    };
    kani::assume(holds(&m));
    m
}

/// What holds of a mapping between calls: renewed by its expiry, and what NAT-PMP answered
/// isn't zero.
fn holds(m: &Mapping) -> bool {
    let times = match m.state {
        State::Mapped {
            renew_at, expires, ..
        } => renew_at <= expires,
        _ => true,
    };
    times
        && m.pmp_ip.is_none_or(|ip| !ip.is_unspecified())
        && m.pmp_port
            .is_none_or(|(port, life, _)| port != 0 && life != 0)
}

/// What an answer of the gateway says.
enum Reply {
    /// Nothing about this mapping.
    Nothing,
    /// A part of a NAT-PMP mapping.
    Part,
    Refusal,
    /// Version not supported: ask in NAT-PMP.
    Unsupported,
    Grant(SocketAddrV4, u32, Instant),
}

/// [`Reply`] of `d`, written out from RFC 6887 and RFC 6886, and what NAT-PMP has answered
/// so far with it.
fn reply(
    d: &[u8],
    m: &Mapping,
    now: Instant,
) -> (Reply, Option<Ipv4Addr>, Option<(u16, u32, Instant)>) {
    let half = |i: usize| u16::from(d[i]) * 256 + u16::from(d[i + 1]);
    let word = |i: usize| u32::from(half(i)) * 65536 + u32::from(half(i + 2));
    let (mut ip, mut port) = (m.pmp_ip, m.pmp_port);
    let reply = match (m.proto, d.first()) {
        (Proto::Pcp, Some(1..)) => {
            // A whole MAP answer to this request, whatever its result.
            let mine = (60..=1100).contains(&d.len())
                && d.len() % 4 == 0
                && d[1] == 0x81
                && d[24..36] == m.nonce
                && d[36] == 17
                && half(40) == m.internal.port();
            if !mine {
                Reply::Nothing
            } else if d[3] == 1 {
                // "Version not supported", with the server's version, not ours.
                if d[0] == 2 {
                    Reply::Nothing
                } else {
                    Reply::Unsupported
                }
            } else if d[0] != 2 {
                Reply::Nothing
            } else {
                let v4 = word(44) == 0 && word(48) == 0 && word(52) == 0xffff;
                let usable = v4 && word(56) != 0 && half(42) != 0 && word(4) != 0;
                if d[3] == 0 && usable {
                    let ip = Ipv4Addr::new(d[56], d[57], d[58], d[59]);
                    Reply::Grant(SocketAddrV4::new(ip, half(42)), word(4), now)
                } else {
                    Reply::Refusal
                }
            }
        }
        (Proto::Pcp, Some(0)) if d.len() >= 8 && half(2) == 1 && matches!(d[1], 0 | 128 | 129) => {
            Reply::Unsupported
        }
        // Said of a PCP request before, not of one in NAT-PMP.
        (Proto::NatPmp, Some(0)) if d.len() >= 4 && half(2) == 1 => Reply::Nothing,
        (Proto::NatPmp, Some(0)) if d.len() >= 12 && d[1] == 128 => {
            if half(2) == 0 && word(8) != 0 {
                ip = Some(Ipv4Addr::new(d[8], d[9], d[10], d[11]));
                Reply::Part
            } else if ip.is_some() {
                // A renewal keeps the address it had.
                Reply::Nothing
            } else {
                Reply::Refusal
            }
        }
        (Proto::NatPmp, Some(0))
            if d.len() >= 16 && d[1] == 129 && half(8) == m.internal.port() =>
        {
            // A first grant under a minute can't be used.
            let least = if matches!(m.state, State::Asking { .. }) {
                60
            } else {
                1
            };
            if port.is_some() {
                // Late or repeated: the port granted since the last renewal stands.
                Reply::Nothing
            } else if half(2) == 0 && half(10) != 0 && word(12) >= least {
                port = Some((half(10), word(12), now));
                Reply::Part
            } else {
                Reply::Refusal
            }
        }
        _ => Reply::Nothing,
    };
    // NAT-PMP's two answers together are the grant, from when the port was granted.
    match (reply, ip, port) {
        (Reply::Part, Some(to), Some((p, life, at))) => {
            (Reply::Grant(SocketAddrV4::new(to, p), life, at), ip, port)
        }
        (r, ..) => (r, ip, port),
    }
}

/// Any datagram up to 64 bytes (a PCP answer has 60), from any IPv4 address, on any socket,
/// whatever state the mapping is in and at any time: the outcome and the mapping after it
/// are exactly those worked out here.
#[kani::proof]
#[kani::unwind(17)]
fn any_answer() {
    let mut m = any_mapping();
    let before = changing(&m);
    let fixed = (m.sock, m.gateway, m.internal, m.nonce);
    let bytes: [u8; 64] = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= 64);
    let d = &bytes[..len];
    let (sock, from, now) = (kani::any(), SocketAddr::V4(any_v4()), any_instant());
    let ours = sock == m.sock && from == m.gateway && m.state != State::Failed;
    let (reply, pmp_ip, pmp_port) = if ours {
        reply(d, &m, now)
    } else {
        (Reply::Nothing, m.pmp_ip, m.pmp_port)
    };
    let outcome = m.input(sock, from, d, now);
    assert!(holds(&m) && (m.sock, m.gateway, m.internal, m.nonce) == fixed);

    let (mut state, mut proto, (asked, mut waiting), mut granted, mut refused, ..) = before;
    let mapped = matches!(state, State::Mapped { .. });
    let expected = match reply {
        Reply::Nothing => Outcome::Ignored,
        Reply::Part => Outcome::Partial,
        Reply::Unsupported => {
            if matches!(state, State::Asking { .. }) {
                proto = Proto::NatPmp;
                state = State::Asking { sent: 0, next: now };
                kani::cover!(d[0] == 1 && len == 60);
                kani::cover!(d[0] == 0);
            }
            Outcome::Partial
        }
        // A late answer to a request sent before the grant.
        Reply::Refusal if mapped && !waiting => {
            kani::cover!(d[0] == 2);
            kani::cover!(d[0] == 0);
            Outcome::Ignored
        }
        Reply::Refusal => {
            // What is mapped holds until it expires, and isn't asked for again.
            state = match state {
                State::Mapped {
                    external, expires, ..
                } => {
                    refused = true;
                    kani::cover!(d[0] == 2);
                    kani::cover!(d[0] == 0);
                    State::Mapped {
                        external,
                        renew_at: expires,
                        expires,
                    }
                }
                _ => State::Failed,
            };
            Outcome::Failed
        }
        Reply::Grant(..) if refused => {
            kani::cover!(d[0] == 2);
            kani::cover!(d[0] == 0);
            Outcome::Ignored
        }
        Reply::Grant(external, life, at) => {
            granted = Some(external);
            waiting = false;
            let expires = at + Duration::from_secs(life.into());
            // A first grant under a minute isn't used, nor one that has lapsed.
            if (!mapped && life < 60) || expires <= now {
                state = State::Failed;
                kani::cover!(life >= 60);
                Outcome::Failed
            } else {
                // At half the lifetime, but a second after the grant at the least.
                let half = Duration::from_millis(u64::from(life) * 500);
                let renew_at = (at + half.max(Duration::from_secs(1))).min(expires);
                state = State::Mapped {
                    external,
                    renew_at,
                    expires,
                };
                kani::cover!(d[0] == 2 && len == 60);
                kani::cover!(d[0] == 0 && len == 12);
                kani::cover!(d[0] == 0 && len == 16 && mapped);
                Outcome::Mapped(external)
            }
        }
    };
    assert!(outcome == expected);
    let after = (
        state,
        proto,
        (asked, waiting),
        granted,
        refused,
        pmp_ip,
        pmp_port,
    );
    assert!(changing(&m) == after);
}

/// A renewal goes again later than now, and by the expiry.
#[kani::proof]
#[kani::unwind(3)]
fn retries_come_later() {
    let (now, expires) = (any_instant(), any_instant());
    kani::assume(now < expires);
    let at = retry_at(now, expires);
    assert!(now < at && at <= expires);
    kani::cover!(at == expires);
    kani::cover!(at == now + RENEW_RETRY);
}
