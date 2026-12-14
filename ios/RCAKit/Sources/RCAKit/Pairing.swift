import CryptoKit
import Foundation

/// A pairing link, from the QR code `rca pair` shows (docs/spec/06-security.md#pairing):
///
///     rca://pair?v=1&relay=<relay URL>&host=<host_id>&hk=<host signing key>&t=<ticket>
public struct PairingLink: Sendable {
    public enum ParseError: Error, Equatable, Sendable, CustomStringConvertible {
        case notAPairingLink
        case unsupportedVersion
        case missing(String)
        case invalid(String)
        /// `host` is not the id of `hk`.
        case hostMismatch

        public var description: String {
            switch self {
            case .notAPairingLink: "not an rca pairing link"
            case .unsupportedVersion: "unsupported pairing link version (update the app)"
            case .missing(let field): "the link has no \(field)"
            case .invalid(let field): "the link has an invalid \(field)"
            case .hostMismatch: "the host id does not match its key"
            }
        }
    }

    public let relay: String
    public let hostID: KeyID
    /// The host's signing key, pinned from here on.
    public let hostKey: P256.Signing.PublicKey
    /// The 32-byte ticket secret `T`.
    public let ticket: Data

    public init(_ text: String) throws(ParseError) {
        guard let parts = URLComponents(string: text.trimmingCharacters(in: .whitespacesAndNewlines)),
              parts.scheme?.lowercased() == "rca", parts.host == "pair"
        else { throw .notAPairingLink }
        var query: [String: String] = [:]
        for item in parts.queryItems ?? [] {
            guard query[item.name] == nil else { throw .invalid(item.name) }
            query[item.name] = item.value ?? ""
        }
        func field(_ name: String) throws(ParseError) -> String {
            guard let value = query[name], !value.isEmpty else { throw .missing(name) }
            return value
        }
        guard try field("v") == "1" else { throw .unsupportedVersion }
        relay = try field("relay")
        do {
            _ = try RelayEndpoint.url(relay, path: "/")
        } catch {
            throw .invalid("relay")
        }
        do {
            hostKey = try P256.Signing.PublicKey(sec1: Base64URL.decode(try field("hk")))
        } catch {
            throw error as? ParseError ?? .invalid("hk")
        }
        do {
            hostID = try KeyID(text: try field("host"))
        } catch {
            throw error as? ParseError ?? .invalid("host")
        }
        guard hostID == KeyID(publicKey: hostKey) else { throw .hostMismatch }
        do {
            ticket = try Base64URL.decode(try field("t"))
        } catch {
            throw error as? ParseError ?? .invalid("t")
        }
        guard ticket.count == 32 else { throw .invalid("t") }
    }
}

/// The device's keys, as the client uses them. The signing key may live in the Secure
/// Enclave and the box key in the Keychain; only the box public key is needed here.
public struct DeviceKeys: Sendable {
    public let signer: any MessageSigner
    /// The public key the host seals pushes to.
    public let boxKey: P256.KeyAgreement.PublicKey

    public init(signer: any MessageSigner, boxKey: P256.KeyAgreement.PublicKey) {
        self.signer = signer
        self.boxKey = boxKey
    }

    public var id: KeyID { KeyID(publicKey: signer.publicKey) }
}

/// Device keys held in memory, for tools and tests. Codable as base64url raw private keys,
/// so whoever stores them must keep the result secret.
public struct SoftwareDeviceKeys: Codable, Sendable {
    public let signing: P256.Signing.PrivateKey
    public let box: P256.KeyAgreement.PrivateKey

    public init(signing: P256.Signing.PrivateKey = .init(), box: P256.KeyAgreement.PrivateKey = .init()) {
        self.signing = signing
        self.box = box
    }

    public var deviceKeys: DeviceKeys { DeviceKeys(signer: signing, boxKey: box.publicKey) }

    private enum CodingKeys: String, CodingKey {
        case signing = "sign_secret"
        case box = "box_secret"
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        signing = try .init(rawRepresentation: Base64URL.decode(c.decode(String.self, forKey: .signing)))
        box = try .init(rawRepresentation: Base64URL.decode(c.decode(String.self, forKey: .box)))
    }

    public func encode(to encoder: any Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(Base64URL.encode(signing.rawRepresentation), forKey: .signing)
        try c.encode(Base64URL.encode(box.rawRepresentation), forKey: .box)
    }
}

/// A host this device is paired with: what it needs to connect again.
public struct PairedHost: Codable, Sendable {
    public let relay: String
    /// The host id, always the id of `key`.
    public let id: KeyID
    /// The host's signing key, pinned at pairing.
    public let key: P256.Signing.PublicKey
    /// A display name, which the user may change.
    public var name: String
    /// The key sealed commands are encrypted to.
    public let boxKey: P256.KeyAgreement.PublicKey

    public init(relay: String, key: P256.Signing.PublicKey, name: String, boxKey: P256.KeyAgreement.PublicKey) {
        self.relay = relay
        id = KeyID(publicKey: key)
        self.key = key
        self.name = name
        self.boxKey = boxKey
    }

    private enum CodingKeys: String, CodingKey {
        case relay, id, key, name
        case boxKey = "box_key"
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        relay = try c.decode(String.self, forKey: .relay)
        id = try KeyID(text: c.decode(String.self, forKey: .id))
        key = try .init(sec1: Base64URL.decode(c.decode(String.self, forKey: .key)))
        name = try c.decode(String.self, forKey: .name)
        boxKey = try .init(x963Representation: Base64URL.decode(c.decode(String.self, forKey: .boxKey)))
        guard KeyID(publicKey: key) == id else {
            throw DecodingError.dataCorruptedError(forKey: .id, in: c, debugDescription: "id does not match key")
        }
    }

    public func encode(to encoder: any Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(relay, forKey: .relay)
        try c.encode(id.text, forKey: .id)
        try c.encode(Base64URL.encode(key.sec1), forKey: .key)
        try c.encode(name, forKey: .name)
        try c.encode(Base64URL.encode(boxKey.x963Representation), forKey: .boxKey)
    }
}

/// Pairing a new device from a link:
///
///     let pairing = try await Pairing.start(link, keys: keys, name: "My iPhone", model: "iPhone18,1")
///     show(pairing.words)                  // the user compares them with the Mac's
///     let host = try await pairing.outcome()
///
/// `start` connects to the relay with the ticket, runs the pairing handshake (the host key
/// from the link is pinned) and sends the device's keys with a proof of possession. The
/// daemon answers once the user confirms the words at the Mac (up to 5 minutes). Dropping
/// the pairing closes its connection.
public struct Pairing: Sendable {
    /// The six fingerprint words, the same as those shown at the Mac.
    public let words: [String]
    public let link: PairingLink
    let session: ChannelSession

    public static func start(
        _ link: PairingLink, keys: DeviceKeys, name: String, model: String
    ) async throws(ConnectionError) -> Pairing {
        let url = try RelayEndpoint.url(link.relay, path: "/v1/hosts/\(link.hostID)/pair")
        return try await start(link, keys: keys, name: name, model: model, over: WebSocketTransport(url: url))
    }

    static func start(
        _ link: PairingLink, keys: DeviceKeys, name: String, model: String, over transport: any RelayTransport
    ) async throws(ConnectionError) -> Pairing {
        do throws(ConnectionError) {
            try await withDeadline(transport, .seconds(15), "the relay") { () async throws(ConnectionError) in
                transport.send(Control.pairAuth(hash: Base64URL.encode(sha256(link.ticket))))
                try await transport.awaitReady()
            }
            let session = try await ChannelSession.open(
                over: transport, mode: .pairing, hostKey: link.hostKey, deviceID: keys.id, auth: .ticket(link.ticket))
            let proof: Data
            do throws(RCAError) { proof = try PairingProof.make(signer: keys.signer, th3: session.th3) } catch { throw .channel(error) }
            try await session.send(PairRequest(
                name: name, model: model, signKey: Base64URL.encode(keys.signer.publicKey.sec1),
                boxKey: Base64URL.encode(keys.boxKey.x963Representation), proof: Base64URL.encode(proof)))
            try transport.checkCancellation()
            return Pairing(words: session.fingerprint, link: link, session: session)
        } catch {
            transport.close(error)
            throw error
        }
    }

    /// Waits for the daemon's answer, then closes the pairing connection.
    public func outcome() async throws(ConnectionError) -> PairedHost {
        defer { Task { [session] in await session.close() } }
        var messages = session.messages.makeAsyncIterator()
        guard let json = try await messages.next() else { throw .closed }
        let response: PairResponse
        do { response = try JSONDecoder().decode(PairResponse.self, from: json) } catch {
            throw .unexpected("expected paired from the daemon")
        }
        guard response.ok, let host = response.host else {
            throw .pairingRefused(response.message ?? "the daemon refused")
        }
        guard host.id == link.hostID.text else { throw .unexpected("the daemon answered with another host id") }
        let boxKey: P256.KeyAgreement.PublicKey
        do {
            boxKey = try .init(x963Representation: Base64URL.decode(host.boxKey))
        } catch {
            throw .unexpected("the daemon's box key is invalid")
        }
        return PairedHost(relay: link.relay, key: link.hostKey, name: host.name, boxKey: boxKey)
    }

    /// Gives up: closes the pairing connection.
    public func cancel() async {
        await session.close()
    }
}
