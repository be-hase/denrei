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
    bool,
    Option<SocketAddrV4>,
    bool,
    Option<Ipv4Addr>,
    Option<(u16, u32, Instant)>,
);
fn changing(m: &Mapping) -> Changing {
    (
        m.state.clone(),
        m.proto,
        m.asked,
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
        granted: kani::any::<bool>().then(any_v4),
        refused: kani::any(),
        pmp_ip: kani::any::<bool>().then(|| Ipv4Addr::from(kani::any::<[u8; 4]>())),
        pmp_port: kani::any::<bool>().then(|| (kani::any(), kani::any(), any_instant())),
    };
    kani::assume(holds(&m));
    m
}

/// What holds of a mapping between calls: renewed by its expiry, and NAT-PMP's port and
/// lifetime aren't zero.
fn holds(m: &Mapping) -> bool {
    let times = match m.state {
        State::Mapped {
            renew_at, expires, ..
        } => renew_at <= expires,
        _ => true,
    };
    times
        && m.pmp_port
            .is_none_or(|(port, life, _)| port != 0 && life != 0)
}

/// Any datagram up to 64 bytes (a PCP answer has 60), from any IPv4 address, on any socket,
/// whatever state the mapping is in and at any time.
#[kani::proof]
#[kani::unwind(17)]
fn any_answer() {
    let mut m = any_mapping();
    let (state, proto, refused) = (m.state.clone(), m.proto, m.refused);
    let before = changing(&m);
    let (nonce, internal) = (m.nonce, m.internal);
    let (pmp_ip, pmp_port) = (m.pmp_ip, m.pmp_port);
    let bytes: [u8; 64] = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= 64);
    let d = &bytes[..len];
    let (sock, from, now) = (kani::any(), SocketAddr::V4(any_v4()), any_instant());
    let ours = sock == m.sock && from == m.gateway;
    let outcome = m.input(sock, from, d, now);
    assert!(holds(&m) && m.nonce == nonce && m.internal == internal);
    if m.proto != proto {
        // NAT-PMP is turned to only while PCP is being asked, by an answer that says
        // version not supported, in either protocol's form.
        assert!(proto == Proto::Pcp && matches!(state, State::Asking { .. }));
        let pcp = d[0] == 2 && len >= 24 && d[1] >= 0x80 && d[3] == 1;
        let pmp = d[0] == 0 && len >= 8 && matches!(d[1], 0 | 128 | 129) && d[2..4] == [0, 1];
        assert!(outcome == Outcome::Partial && (pcp || pmp));
        kani::cover!(pcp);
        kani::cover!(pmp);
    }
    // Nothing from elsewhere, for another protocol, or after giving up, changes anything.
    if !ours || state == State::Failed || len == 0 || (d[0] == 2 && proto == Proto::NatPmp) {
        assert!(outcome == Outcome::Ignored && changing(&m) == before);
    }
    match outcome {
        Outcome::Ignored => {
            assert!(m.state == state && m.proto == proto);
            assert!(m.granted == before.3 && m.refused == refused);
            kani::cover!(!ours);
            kani::cover!(ours && len == 60 && d[0] == 2);
            // A late grant, after a refusal.
            kani::cover!(refused && pmp_ip.is_some() && m.pmp_port != pmp_port);
            kani::cover!(ours && refused && len == 60 && d[..4] == [2, 0x81, 0, 0]);
        }
        Outcome::Partial => {
            assert!(ours && m.granted == before.3 && m.refused == refused);
            // A mapping that holds isn't asked for again before its time.
            assert!(m.state == state || matches!(state, State::Asking { .. }));
            kani::cover!(proto == Proto::Pcp && m.proto == Proto::NatPmp);
            kani::cover!(proto == Proto::NatPmp && m.pmp_port.is_some());
        }
        Outcome::Failed => {
            assert!(ours);
            match (&state, &m.state) {
                // A refused renewal keeps what is mapped until it expires.
                (
                    State::Mapped {
                        external, expires, ..
                    },
                    State::Mapped {
                        external: still,
                        renew_at,
                        expires: until,
                    },
                ) => {
                    assert!(still == external && until == expires && renew_at == until);
                    assert!(m.refused);
                    kani::cover!(d[0] == 2);
                    kani::cover!(d[0] == 0);
                }
                // Only a NAT-PMP grant that has lapsed already ends a mapping.
                (State::Mapped { .. }, after) => {
                    let (_, life, at) = m.pmp_port.unwrap();
                    assert!(*after == State::Failed && d[0] == 0 && !refused);
                    assert!(at + Duration::from_secs(life.into()) <= now);
                }
                (_, after) => {
                    assert!(*after == State::Failed);
                    kani::cover!();
                }
            }
        }
        Outcome::Mapped(external) => {
            assert!(ours && !refused && external.port() != 0);
            assert!(m.external() == Some(external) && m.granted == Some(external));
            if d[0] == 2 {
                assert!(proto == Proto::Pcp);
                // The answer to our own request: its nonce, protocol and port.
                assert!(len >= 60 && d[1] == 0x81 && d[3] == 0);
                assert!(d[24..36] == nonce && d[36] == 17);
                assert!(d[40..42] == internal.port().to_be_bytes());
                assert!(d[42..44] == external.port().to_be_bytes());
                assert!(d[44..54] == [0; 10] && d[54..56] == [255; 2]);
                assert!(d[56..60] == external.ip().octets());
                kani::cover!(len == 60);
            } else {
                assert!(d[0] == 0 && proto == Proto::NatPmp);
                assert!(m.pmp_ip == Some(*external.ip()));
                kani::cover!(len == 12);
                kani::cover!(len == 16);
            }
            let State::Mapped {
                renew_at, expires, ..
            } = m.state
            else {
                unreachable!()
            };
            assert!(now < expires && renew_at <= expires);
            // The lifetime granted counts from the answer that granted it.
            let word = |i: usize| u32::from_be_bytes(*d[i..].first_chunk().unwrap());
            let (life, at) = match (d[0], len) {
                (2, _) => (word(4), now),
                (_, l) if l >= 16 && d[1] == 129 => (word(12), now),
                _ => {
                    let (port, life, at) = pmp_port.unwrap();
                    assert!(port == external.port());
                    (life, at)
                }
            };
            assert!(expires == at + Duration::from_secs(life.into()));
        }
    }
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
