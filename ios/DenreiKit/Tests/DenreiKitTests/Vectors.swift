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

    let keys: [Key]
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
