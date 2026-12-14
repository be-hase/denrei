//! Relay framing and control messages (docs/spec/04-transport.md#framing-over-the-relay).
//!
//! ```text
//! u8  kind     1 = data (handshake or record, opaque to the relay), 2 = control (JSON)
//! u8  flags    bit 0: the peer is pairing
//! 16B peer     on the daemon's connection: the device connection this frame is for or from
//! ... payload
//! ```

use serde::{Deserialize, Serialize};

use crate::ProtoError;

pub const KIND_DATA: u8 = 1;
pub const KIND_CONTROL: u8 = 2;
pub const FLAG_PAIRING: u8 = 1;
pub const MAX_PAYLOAD: usize = 512 * 1024;

/// A connection id assigned by the relay to each device connection.
pub type PeerId = [u8; 16];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: u8,
    pub flags: u8,
    pub peer: PeerId,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn data(peer: PeerId, payload: Vec<u8>) -> Self {
        Self {
            kind: KIND_DATA,
            flags: 0,
            peer,
            payload,
        }
    }

    pub fn control(peer: PeerId, msg: &Control) -> Self {
        Self {
            kind: KIND_CONTROL,
            flags: 0,
            peer,
            payload: serde_json::to_vec(msg).expect("serializable"),
        }
    }

    /// Callers keep payloads within `MAX_PAYLOAD`: records are at most 256 KiB plus 33 bytes.
    pub fn encode(&self) -> Vec<u8> {
        debug_assert!(self.payload.len() <= MAX_PAYLOAD);
        let mut out = Vec::with_capacity(18 + self.payload.len());
        out.push(self.kind);
        out.push(self.flags);
        out.extend_from_slice(&self.peer);
        out.extend_from_slice(&self.payload);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtoError> {
        if bytes.len() < 18 {
            return Err(ProtoError::Malformed("frame"));
        }
        if bytes.len() - 18 > MAX_PAYLOAD {
            return Err(ProtoError::TooLarge);
        }
        if !matches!(bytes[0], KIND_DATA | KIND_CONTROL) {
            return Err(ProtoError::Malformed("frame kind"));
        }
        Ok(Self {
            kind: bytes[0],
            flags: bytes[1],
            peer: bytes[2..18].try_into().expect("16 bytes"),
            payload: bytes[18..].to_vec(),
        })
    }

    pub fn control_msg(&self) -> Result<Control, ProtoError> {
        if self.kind != KIND_CONTROL {
            return Err(ProtoError::Malformed("not a control frame"));
        }
        serde_json::from_slice(&self.payload).map_err(|_| ProtoError::Malformed("control"))
    }
}

/// Control messages between the relay and an endpoint. Binary values are base64url, ids
/// are lowercase base32.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Control {
    /// Relay → endpoint, right after the upgrade.
    Challenge { c: String },
    /// Endpoint → relay. `key` (uncompressed SEC1) is sent by the host only.
    Auth {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        sig: String,
    },
    /// Device → relay on `/pair`: the pairing ticket hash, SHA-256(T), base64url.
    PairAuth { hash: String },
    /// Relay → endpoint: authenticated.
    Ready {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        peer: Option<String>,
    },
    /// Relay → daemon: a device connection came or went.
    Peer {
        peer: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<String>,
        online: bool,
        #[serde(default)]
        pairing: bool,
        /// For pairing connections: the hash of the ticket they presented (base64url).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ticket: Option<String>,
    },
    /// Relay → device: whether the daemon is connected.
    Host { online: bool },
    /// Daemon → relay: the signed device list (`list` is the exact signed JSON text).
    Devices { list: String, sig: String },
    /// Daemon → relay: open a pairing ticket (SHA-256 of the secret).
    PairOpen { hash: String, ttl: u64 },
    /// Daemon → relay: drop the open ticket and end its pairing connection. With `hash`,
    /// only that ticket's: a newer ticket stays.
    PairClose {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hash: Option<String>,
    },
    /// Daemon → relay: close this peer's connection.
    Kick { peer: String },
    /// Relay → endpoint: the frame couldn't be delivered, or a request failed.
    Error {
        code: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        peer: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// Relay → endpoint: request accepted.
    Ack {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        what: Option<String>,
        /// For `devices`: the list version the relay holds now.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<u64>,
        /// For `devices`: SHA-256 of the list text the relay holds, base64url.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        digest: Option<String>,
    },
}

/// The device list the host signs and uploads.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DeviceList {
    pub version: u64,
    pub host: String,
    pub devices: Vec<DeviceEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DeviceEntry {
    pub id: String,
    /// Uncompressed SEC1 signing key, base64url.
    pub key: String,
    #[serde(default)]
    pub revoked: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_round_trip() {
        let f = Frame {
            kind: KIND_DATA,
            flags: FLAG_PAIRING,
            peer: [3; 16],
            payload: vec![1, 2, 3],
        };
        assert_eq!(Frame::decode(&f.encode()).unwrap(), f);
        let c = Frame::control(
            [0; 16],
            &Control::Peer {
                peer: "p".into(),
                device: None,
                online: true,
                pairing: false,
                ticket: None,
            },
        );
        assert_eq!(
            String::from_utf8(c.payload.clone()).unwrap(),
            r#"{"t":"peer","peer":"p","online":true,"pairing":false}"#
        );
        assert!(matches!(
            c.control_msg().unwrap(),
            Control::Peer { online: true, .. }
        ));
        assert!(Frame::decode(&[1, 0]).is_err());
    }
}
