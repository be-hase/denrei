import CryptoKit
import Foundation
import RCAKit

/// The shared test vectors in `protocol/vectors/rca-1.json`.
struct Vectors: Decodable {
    struct Key: Decodable {
        let label: String
        let secret: Data
        let `public`: Data
        let id_hex: Data
        let id: String
    }

    struct Record: Decodable {
        let dir: String
        let seq: UInt64
        let ack: UInt64
        let plaintext: Data
        let record: Data
    }

    struct Handshake: Decodable {
        let mode: UInt8
        let name: String
        let eD_secret: Data
        let nD: Data
        let eH_secret: Data
        let nH: Data
        let m1: Data
        let m2: Data
        let m3: Data
        let th2: Data
        let th3: Data
        let ecdh: Data
        let k_d2h: Data
        let k_h2d: Data
        let channel_id: Data
        let resume: Data
        let fingerprint: [String]
        let records: [Record]
        let ticket: Data?
        let ticket_hash: Data?
        let pairing_proof: Data?
    }

    struct Sealed: Decodable {
        let kind: String
        let info: Data
        let sender: String
        let recipient_box_secret: Data
        let recipient_box_public: Data
        let payload: Data
        let sealed: Data
    }

    struct Frame: Decodable {
        let kind: UInt8
        let flags: UInt8
        let peer: Data
        let payload: Data
        let frame: Data
    }

    struct Relay: Decodable {
        let challenge: Data
        let host_auth_message: Data
        let host_auth_sig: Data
        let device_auth_message: Data
        let device_auth_sig: Data
        let device_list: String
        let device_list_message: Data
        let device_list_sig: Data
        let frames: [Frame]
        let invalid_frames: [Data]
    }

    let keys: [Key]
    let handshakes: [Handshake]
    let sealed: [Sealed]
    let relay: Relay

    static let repoRoot = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()  // RCAKitTests
        .deletingLastPathComponent()  // Tests
        .deletingLastPathComponent()  // RCAKit
        .deletingLastPathComponent()  // ios
        .deletingLastPathComponent()

    static let shared: Vectors = {
        let url = repoRoot.appending(path: "protocol/vectors/rca-1.json")
        let decoder = JSONDecoder()
        decoder.dataDecodingStrategy = .custom { decoder in
            let text = try decoder.singleValueContainer().decode(String.self)
            guard let data = Data(hex: text) else {
                throw DecodingError.dataCorrupted(.init(codingPath: decoder.codingPath, debugDescription: "bad hex"))
            }
            return data
        }
        return try! decoder.decode(Vectors.self, from: Data(contentsOf: url))
    }()

    /// The signing key with this label ("host" or "device").
    func signingKey(_ label: String) -> P256.Signing.PrivateKey {
        try! P256.Signing.PrivateKey(rawRepresentation: keys.first { $0.label == label }!.secret)
    }
}

extension Data {
    init?(hex: String) {
        let chars = Array(hex.utf8)
        guard chars.count.isMultiple(of: 2) else { return nil }
        var out = Data(capacity: chars.count / 2)
        for i in stride(from: 0, to: chars.count, by: 2) {
            guard let b = UInt8(String(decoding: chars[i...i + 1], as: UTF8.self), radix: 16) else { return nil }
            out.append(b)
        }
        self = out
    }
}

/// Returns a fixed signature, so the host side can reproduce a vector's M2 exactly.
struct FixedSigner: MessageSigner {
    let publicKey: P256.Signing.PublicKey
    let signature: Data
    func sign(_ message: Data) throws -> Data { signature }
}
