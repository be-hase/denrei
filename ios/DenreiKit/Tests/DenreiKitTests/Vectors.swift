import CryptoKit
import DenreiKit
import Foundation

/// The shared test vectors in `protocol/vectors/denrei-1.json`.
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

    struct Resumption: Decodable {
        struct Lost: Decodable {
            let dir: String
            let plaintext: Data
            let record: Data
        }

        struct Expect: Decodable {
            let record: Data
            let expect: String
            let closes: String
        }

        let lost: [Lost]
        let nD: Data
        let nH: Data
        let next_h: UInt64
        let next_d: UInt64
        let r1: Data
        let r2: Data
        let r3: Data
        let r4: Data
        let tr2: Data
        let macH: Data
        let macD: Data
        let macA: Data
        let resent_d2h: [Data]
        let resent_h2d: [Data]
        let gap_d2h: Expect
        let forged_gap_d2h: Expect
    }

    /// Answers to the device handshake's M1 that the device must accept or refuse, keys every
    /// receiver refuses, and a record reflected to its sender.
    struct Rejected: Decodable {
        struct Accept: Decodable {
            let m2: Data
            let th3: Data
            let why: String
        }

        struct Key: Decodable {
            let key: Data
            let why: String
        }

        struct BadEH: Decodable {
            let m2: Data
            let why: String
        }

        struct ChangedM1: Decodable {
            let field: String
            let m1: Data
            let m2: Data
        }

        struct Reject: Decodable {
            let bad_eH: [BadEH]
            let changed_m1: [ChangedM1]
            let other_host: Data
        }

        struct Reflected: Decodable {
            let record: Data
        }

        let accept: [Accept]
        let invalid_keys: [Key]
        let reflected_h2d: Reflected
        let reject: Reject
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
        let pairing_tag: String?
        let pairing_proof: Data?
        let resumption: Resumption?
        let rejected: Rejected?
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

    struct Local: Decodable {
        struct Tag: Decodable {
            let day: Int64
            let tag: String
        }

        struct Frame: Decodable {
            let payload: Data
            let frame: Data
        }

        let discovery_key: Data
        let tags: [Tag]
        let frames: [Frame]
        let max_frame: Int
        let invalid_headers: [Data]
    }

    let keys: [Key]
    let handshakes: [Handshake]
    let sealed: [Sealed]
    let local: Local
    /// Messages as the Mac and devices write them, by name.
    let messages: [String: JSONValue]

    /// One text of each code the Mac writes for the user, as it writes it.
    struct Text: Decodable {
        let english: String
        let detail: JSONValue
        /// Written only to the Mac app, on the control socket.
        let macAppOnly: Bool?

        enum CodingKeys: String, CodingKey {
            case english, detail
            case macAppOnly = "mac_app_only"
        }
    }

    let texts: [Text]

    /// How a side fits a peer by their revisions: `ours` and `peer` as messages give them,
    /// and `fit`, `{"speaks": n}`, `"peer_too_old"` or `"peer_too_new"`.
    struct Revision: Decodable {
        struct Side: Decodable {
            let rev: Int64?
            let minRev: Int64?

            enum CodingKeys: String, CodingKey {
                case rev
                case minRev = "min_rev"
            }
        }

        let ours: Side
        let peer: Side
        let fit: JSONValue
    }

    let revisions: [Revision]

    /// The notification objects.
    struct Notify: Decodable {
        struct Content: Decodable {
            let info: Data
            let json: String
            let message: String
            let notify_public: Data
            let notify_secret: Data
        }

        let address: DenreiKit.Signed
        let address_json: String
        let content: Content
        let gateway_public: Data
        let gateway_secret: Data
        let host_id: String
        let now: UInt64
        let token: Data
        let token_info: Data
    }

    let notify: Notify

    static let repoRoot = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()  // DenreiKitTests
        .deletingLastPathComponent()  // Tests
        .deletingLastPathComponent()  // DenreiKit
        .deletingLastPathComponent()  // ios
        .deletingLastPathComponent()

    static let shared: Vectors = {
        let url = repoRoot.appending(path: "protocol/vectors/denrei-1.json")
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
