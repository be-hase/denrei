//! Why something with a Mac didn't work, as the app is told: a code and its values, which the
//! app puts in the user's words.

use denrei_proto::ProtoError;
use denrei_proto::revision::{Fit, Revisions, fit};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum Fail {
    /// No candidate for the Mac showed up on the local network in time.
    NotFound,
    NotConnected,
    /// Taken back by the app before it went out.
    Cancelled,
    /// The Mac closed the connection.
    Disconnected,
    Timeout {
        what: String,
    },
    Network {
        why: String,
    },
    /// The handshake was aborted. Cleartext: anyone on the network can send one, so it is
    /// shown at most, and never acted on.
    Aborted {
        why: String,
    },
    /// A handshake, record or frame check failed.
    Channel {
        why: String,
    },
    Unexpected {
        why: String,
    },
    /// The Mac's answer to a pairing request; `detail` is its text by code.
    PairingRefused {
        why: Option<String>,
        message: String,
        detail: Option<serde_json::Value>,
    },
    /// The pairing link was used up by an attempt that failed.
    CodeSpent,
    /// The Mac takes the pairing link no more: it was used, or its time is over.
    CodeClosed,
    /// Pairing was given up while the two sides were connecting.
    PairingInterrupted,
    /// Not a pairing link this version can use.
    BadLink {
        why: String,
    },
    /// The Mac removed this device, in its own authenticated words.
    Unpaired {
        enrollment: Option<i64>,
    },
    Closed,
    NoAnswer,
    NoDirectPath {
        detail: String,
    },
    /// `503`: the Mac isn't connected to the relay.
    RelayOffline,
    RelayLimited {
        retry_after: u64,
    },
    Relay {
        why: String,
    },
    /// `app` or `mac`: which side is too old for the other.
    Outdated {
        side: &'static str,
    },
    MacRefused {
        message: String,
        detail: Option<serde_json::Value>,
    },
    HubUnreachable,
    HubBusy,
    /// The hub removed this device; the Mac behind it hasn't.
    HubRemoved,
    /// The link to the hub was turned off during the attempt.
    HubUnlinked,
    /// The Mac turned the attempt down: too many others.
    MacBusy,
    /// Nothing left to find the Mac by.
    PairAgain,
    /// New details of the Mac couldn't be stored.
    Unstored,
}

impl Fail {
    pub(crate) fn unexpected(why: impl Into<String>) -> Self {
        Self::Unexpected { why: why.into() }
    }

    pub(crate) fn network(why: impl ToString) -> Self {
        Self::Network {
            why: why.to_string(),
        }
    }

    pub(crate) fn timeout(what: &str) -> Self {
        Self::Timeout { what: what.into() }
    }

    /// The Mac's own word that no other path or candidate can change.
    pub(crate) fn settles(&self) -> bool {
        matches!(self, Self::Unpaired { .. } | Self::Outdated { .. })
    }

    /// What doesn't fit between this build and a Mac speaking `peer`.
    pub(crate) fn outdated(peer: Revisions) -> Option<Self> {
        match fit(Revisions::ours(), peer) {
            Fit::Speaks(_) => None,
            Fit::PeerTooOld => Some(Self::Outdated { side: "mac" }),
            Fit::PeerTooNew => Some(Self::Outdated { side: "app" }),
        }
    }
}

impl From<ProtoError> for Fail {
    fn from(e: ProtoError) -> Self {
        match e {
            ProtoError::Aborted(why) => Self::Aborted { why },
            e => Self::Channel { why: e.to_string() },
        }
    }
}
