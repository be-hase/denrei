import Foundation

/// A relay frame (docs/spec/04-transport.md#framing-over-the-relay).
///
///     u8  kind     1 = data (handshake or record, opaque to the relay), 2 = control (JSON)
///     u8  flags    bit 0: the peer is pairing
///     16B peer     on the daemon's connection: the device connection this frame is for or from
///     ... payload
public struct Frame: Equatable, Sendable {
    public static let kindData: UInt8 = 1
    public static let kindControl: UInt8 = 2
    public static let flagPairing: UInt8 = 1
    public static let maxPayload = 512 * 1024
    static let headerLength = 18

    public var kind: UInt8
    public var flags: UInt8
    /// The relay's 16-byte id of a device connection (zero on a device's own connection).
    public var peer: Data
    public var payload: Data

    public init(kind: UInt8, flags: UInt8 = 0, peer: Data = Data(count: 16), payload: Data) {
        precondition(peer.count == 16, "peer ids are 16 bytes")
        self.kind = kind
        self.flags = flags
        self.peer = peer
        self.payload = payload
    }

    public static func data(_ payload: Data, peer: Data = Data(count: 16)) -> Frame {
        Frame(kind: kindData, peer: peer, payload: payload)
    }

    public static func control(_ message: Control, peer: Data = Data(count: 16)) throws -> Frame {
        Frame(kind: kindControl, peer: peer, payload: try JSONEncoder().encode(message))
    }

    /// Callers keep payloads within `maxPayload`: records are at most 256 KiB plus 33 bytes.
    public func encode() -> Data {
        assert(payload.count <= Self.maxPayload)
        return Data([kind, flags]) + peer + payload
    }

    public static func decode(_ bytes: Data) throws(RCAError) -> Frame {
        let bytes = [UInt8](bytes)
        guard bytes.count >= headerLength else { throw .malformed("frame") }
        guard bytes.count - headerLength <= maxPayload else { throw .tooLarge }
        guard bytes[0] == kindData || bytes[0] == kindControl else { throw .malformed("frame kind") }
        return Frame(
            kind: bytes[0], flags: bytes[1], peer: Data(bytes[2..<18]), payload: Data(bytes[headerLength...]))
    }

    public func controlMessage() throws(RCAError) -> Control {
        guard kind == Self.kindControl else { throw .malformed("not a control frame") }
        return try Control.decode(payload)
    }
}

/// Control messages between the relay and an endpoint, tagged by `t`. Binary values are
/// base64url, ids are lowercase base32.
public enum Control: Equatable, Sendable {
    /// Relay to endpoint, right after the upgrade.
    case challenge(c: String)
    /// Endpoint to relay. `key` (uncompressed SEC1) is sent by the host only.
    case auth(key: String?, sig: String)
    /// Device to relay on `/pair`: SHA-256 of the pairing ticket, base64url.
    case pairAuth(hash: String)
    /// Relay to endpoint: authenticated.
    case ready(peer: String?)
    /// Relay to daemon: a device connection came or went. A pairing connection carries the
    /// `ticket` it authenticated with (SHA-256 of the secret, base64url).
    case peer(peer: String, device: String?, online: Bool, pairing: Bool, ticket: String?)
    /// Relay to device: whether the daemon is connected.
    case host(online: Bool)
    /// Daemon to relay: the signed device list (`list` is the exact signed JSON text).
    case devices(list: String, sig: String)
    /// Daemon to relay: open a pairing ticket (SHA-256 of the secret).
    case pairOpen(hash: String, ttl: UInt64)
    /// Daemon to relay: drop the open ticket and end its pairing connection. With `hash`,
    /// only that ticket's: a newer ticket stays.
    case pairClose(hash: String?)
    /// Daemon to relay: close this peer's connection.
    case kick(peer: String)
    /// Relay to endpoint: the frame couldn't be delivered, or a request failed.
    case error(code: String, peer: String?, message: String?)
    /// Relay to endpoint: request accepted. For `devices`, `version` and `digest` (SHA-256 of
    /// the list text, base64url) describe the list the relay holds now.
    case ack(what: String?, version: UInt64?, digest: String?)
}

extension Control {
    /// Decodes a control payload as strictly as the daemon and the relay do: besides the
    /// type checks, a field this message has may appear only once.
    public static func decode(_ json: Data) throws(RCAError) -> Control {
        // UTF-8 only (Foundation would also take UTF-16, whose keys the scan below can't see).
        guard !json.contains(0), String(data: json, encoding: .utf8) != nil else {
            throw .malformed("control")
        }
        guard let msg = try? JSONDecoder().decode(Control.self, from: json),
              let keys = JSONKeys.topLevel(json)
        else { throw .malformed("control") }
        let repeated = (msg.fields + ["t"]).contains { field in
            keys.count { $0.elementsEqual(field.utf8) } > 1
        }
        guard !repeated else { throw .malformed("control") }
        return msg
    }

    /// The JSON fields of this kind of message, present or not.
    var fields: [String] {
        switch self {
        case .challenge: ["c"]
        case .auth: ["key", "sig"]
        case .pairAuth: ["hash"]
        case .ready: ["peer"]
        case .peer: ["peer", "device", "online", "pairing", "ticket"]
        case .host: ["online"]
        case .devices: ["list", "sig"]
        case .pairOpen: ["hash", "ttl"]
        case .pairClose: ["hash"]
        case .kick: ["peer"]
        case .error: ["code", "peer", "message"]
        case .ack: ["what", "version", "digest"]
        }
    }
}

/// The keys of a JSON object, for spotting duplicates, which `JSONDecoder` silently resolves.
enum JSONKeys {
    /// The unescaped UTF-8 keys of the top-level object, in order, or `nil` if the text isn't an
    /// object. Values are skipped, not validated: the caller decodes the text as well.
    static func topLevel(_ json: Data) -> [[UInt8]]? {
        let b = [UInt8](json)
        var i = 0
        while i < b.count, [0x20, 0x09, 0x0a, 0x0d].contains(b[i]) { i += 1 }
        guard i < b.count, b[i] == UInt8(ascii: "{") else { return nil }
        var keys: [[UInt8]] = []
        var depth = 0
        var expectKey = false
        while i < b.count {
            switch b[i] {
            case UInt8(ascii: "\""):
                let start = i
                i += 1
                while i < b.count, b[i] != UInt8(ascii: "\"") {
                    i += b[i] == UInt8(ascii: "\\") ? 2 : 1
                }
                guard i < b.count else { return nil }
                if depth == 1, expectKey {
                    guard let key = unescape(b[start...i]) else { return nil }
                    keys.append(key)
                    expectKey = false
                }
            case UInt8(ascii: "{"), UInt8(ascii: "["):
                depth += 1
                expectKey = depth == 1
            case UInt8(ascii: "}"), UInt8(ascii: "]"):
                depth -= 1
                if depth == 0 { return keys }
            case UInt8(ascii: ","):
                expectKey = depth == 1
            default:
                break
            }
            i += 1
        }
        return nil
    }

    /// A quoted JSON string's UTF-8 bytes.
    private static func unescape(_ quoted: ArraySlice<UInt8>) -> [UInt8]? {
        let inner = quoted.dropFirst().dropLast()
        guard inner.contains(UInt8(ascii: "\\")) else { return Array(inner) }
        return (try? JSONDecoder().decode(String.self, from: Data(quoted))).map { Array($0.utf8) }
    }
}

extension Control: Codable {
    private enum Key: String, CodingKey {
        case t, c, key, sig, hash, peer, device, online, pairing, ticket, list, ttl, code, message, what, version
        case digest
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: Key.self)
        func req<T: Decodable>(_ k: Key) throws -> T { try c.decode(T.self, forKey: k) }
        func opt<T: Decodable>(_ k: Key) throws -> T? { try c.decodeIfPresent(T.self, forKey: k) }
        // Absent means the default; `null` is a type error, as for serde's `#[serde(default)]`.
        func flag(_ k: Key) throws -> Bool { c.contains(k) ? try c.decode(Bool.self, forKey: k) : false }
        switch try c.decode(String.self, forKey: .t) {
        case "challenge": self = .challenge(c: try req(.c))
        case "auth": self = .auth(key: try opt(.key), sig: try req(.sig))
        case "pair_auth": self = .pairAuth(hash: try req(.hash))
        case "ready": self = .ready(peer: try opt(.peer))
        case "peer":
            self = .peer(peer: try req(.peer), device: try opt(.device), online: try req(.online),
                         pairing: try flag(.pairing), ticket: try opt(.ticket))
        case "host": self = .host(online: try req(.online))
        case "devices": self = .devices(list: try req(.list), sig: try req(.sig))
        case "pair_open": self = .pairOpen(hash: try req(.hash), ttl: try req(.ttl))
        case "pair_close": self = .pairClose(hash: try opt(.hash))
        case "kick": self = .kick(peer: try req(.peer))
        case "error": self = .error(code: try req(.code), peer: try opt(.peer), message: try opt(.message))
        case "ack": self = .ack(what: try opt(.what), version: try opt(.version), digest: try opt(.digest))
        case let t:
            throw DecodingError.dataCorruptedError(forKey: .t, in: c, debugDescription: "unknown control \(t)")
        }
    }

    public func encode(to encoder: any Encoder) throws {
        var c = encoder.container(keyedBy: Key.self)
        switch self {
        case .challenge(let v):
            try c.encode("challenge", forKey: .t)
            try c.encode(v, forKey: .c)
        case .auth(let key, let sig):
            try c.encode("auth", forKey: .t)
            try c.encodeIfPresent(key, forKey: .key)
            try c.encode(sig, forKey: .sig)
        case .pairAuth(let hash):
            try c.encode("pair_auth", forKey: .t)
            try c.encode(hash, forKey: .hash)
        case .ready(let peer):
            try c.encode("ready", forKey: .t)
            try c.encodeIfPresent(peer, forKey: .peer)
        case .peer(let peer, let device, let online, let pairing, let ticket):
            try c.encode("peer", forKey: .t)
            try c.encode(peer, forKey: .peer)
            try c.encodeIfPresent(device, forKey: .device)
            try c.encode(online, forKey: .online)
            try c.encode(pairing, forKey: .pairing)
            try c.encodeIfPresent(ticket, forKey: .ticket)
        case .host(let online):
            try c.encode("host", forKey: .t)
            try c.encode(online, forKey: .online)
        case .devices(let list, let sig):
            try c.encode("devices", forKey: .t)
            try c.encode(list, forKey: .list)
            try c.encode(sig, forKey: .sig)
        case .pairOpen(let hash, let ttl):
            try c.encode("pair_open", forKey: .t)
            try c.encode(hash, forKey: .hash)
            try c.encode(ttl, forKey: .ttl)
        case .pairClose(let hash):
            try c.encode("pair_close", forKey: .t)
            try c.encodeIfPresent(hash, forKey: .hash)
        case .kick(let peer):
            try c.encode("kick", forKey: .t)
            try c.encode(peer, forKey: .peer)
        case .error(let code, let peer, let message):
            try c.encode("error", forKey: .t)
            try c.encode(code, forKey: .code)
            try c.encodeIfPresent(peer, forKey: .peer)
            try c.encodeIfPresent(message, forKey: .message)
        case .ack(let what, let version, let digest):
            try c.encode("ack", forKey: .t)
            try c.encodeIfPresent(what, forKey: .what)
            try c.encodeIfPresent(version, forKey: .version)
            try c.encodeIfPresent(digest, forKey: .digest)
        }
    }
}

/// The device list the host signs and uploads.
public struct DeviceList: Codable, Equatable, Sendable {
    public var version: UInt64
    public var host: String
    public var devices: [Entry]

    public struct Entry: Codable, Equatable, Sendable {
        public var id: String
        /// Uncompressed SEC1 signing key, base64url.
        public var key: String
        public var revoked: Bool

        public init(id: String, key: String, revoked: Bool = false) {
            self.id = id
            self.key = key
            self.revoked = revoked
        }

        public init(from decoder: any Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            id = try c.decode(String.self, forKey: .id)
            key = try c.decode(String.self, forKey: .key)
            // Absent means false; `null` is rejected, as serde does.
            revoked = c.contains(.revoked) ? try c.decode(Bool.self, forKey: .revoked) : false
        }
    }

    /// The message the host signs: `"rca-devices/1" || host_id || list`, where `list` is the
    /// exact JSON text uploaded.
    public static func signedMessage(hostID: KeyID, list: String) -> Data {
        Data("rca-devices/1".utf8) + hostID.bytes + Data(list.utf8)
    }
}
