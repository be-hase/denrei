//! Protocol revisions (docs/spec/05-protocol.md#versions-and-compatibility).
//!
//! Each side says which revisions it speaks: `rev`, its own, and `min_rev`, the oldest one
//! it still speaks. The device sends them in `hello` and `pair`, the daemon in `welcome`,
//! `refused`, `pair.host` and `paired`. A channel speaks the lower of the two `rev`s, if
//! both sides speak it. Absent values are those of revision 1, which predates them.

use serde::{Deserialize, Serialize};

/// The revision this build speaks.
pub const REVISION: u32 = 1;

/// The oldest revision this build still speaks.
pub const MIN_REVISION: u32 = 1;

/// The revisions a side speaks, as its messages give them.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Revisions {
    /// Absent: 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<u32>,
    /// Absent: the same as `rev`. One above `rev` reads as `rev`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_rev: Option<u32>,
}

impl Revisions {
    /// This build's.
    pub fn ours() -> Self {
        Self {
            rev: Some(REVISION),
            min_rev: Some(MIN_REVISION),
        }
    }

    /// `rev` and `min_rev`, with absent values filled in.
    pub fn read(self) -> (u32, u32) {
        let rev = self.rev.unwrap_or(1);
        (rev, self.min_rev.unwrap_or(rev).min(rev))
    }
}

/// Whether two sides can talk, as one of them sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    /// They speak this revision on the channel: the lower of the two `rev`s.
    Speaks(u32),
    /// The peer's newest revision is older than the oldest one this side speaks.
    PeerTooOld,
    /// The oldest revision the peer speaks is newer than this side's own.
    PeerTooNew,
}

/// How a side speaking `ours` fits a peer speaking `peer`.
pub fn fit(ours: Revisions, peer: Revisions) -> Fit {
    let (rev, min) = ours.read();
    let (peer_rev, peer_min) = peer.read();
    if peer_rev < min {
        Fit::PeerTooOld
    } else if peer_min > rev {
        Fit::PeerTooNew
    } else {
        Fit::Speaks(rev.min(peer_rev))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn revs(rev: Option<u32>, min_rev: Option<u32>) -> Revisions {
        Revisions { rev, min_rev }
    }

    #[test]
    fn absent_values_are_revision_1() {
        assert_eq!(revs(None, None).read(), (1, 1));
        assert_eq!(revs(Some(3), None).read(), (3, 3));
        // A minimum above its own revision is the revision.
        assert_eq!(revs(Some(2), Some(5)).read(), (2, 2));
        assert_eq!(fit(Revisions::ours(), revs(None, None)), Fit::Speaks(1));
    }

    #[test]
    fn a_window_of_one_revision_each_way() {
        let at = |rev, min| revs(Some(rev), Some(min));
        // A side at 3 that still speaks 2.
        assert_eq!(fit(at(3, 2), at(2, 1)), Fit::Speaks(2));
        assert_eq!(fit(at(3, 2), at(4, 3)), Fit::Speaks(3));
        assert_eq!(fit(at(3, 2), at(1, 1)), Fit::PeerTooOld);
        assert_eq!(fit(at(3, 2), at(5, 4)), Fit::PeerTooNew);
        // This build and peers at 2 (speaking only 2) or 0.
        assert_eq!(fit(Revisions::ours(), at(2, 2)), Fit::PeerTooNew);
        assert_eq!(fit(Revisions::ours(), at(2, 1)), Fit::Speaks(1));
        assert_eq!(fit(Revisions::ours(), at(0, 0)), Fit::PeerTooOld);
    }
}
