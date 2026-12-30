import CryptoKit
import Foundation

/// An image or a video sent with an instruction, or an image the agent read
/// (docs/spec/05-protocol.md#attachments).
public struct Attachment: Decodable, Sendable, Equatable, Hashable, Identifiable {
    /// The type of a video.
    public static let video = "video/mp4"

    /// 16 lowercase letters and digits.
    public var id: String
    /// `image/jpeg`, `image/png` or `video/mp4`.
    public var mime: String
    public var bytes: Int
    public var width: Int
    public var height: Int
    /// The daemon's JPEG preview (long edge at most 256 pixels), when it made one.
    public var thumb: Data?
    /// A video: how long it is.
    public var seconds: Int?

    public init(id: String, mime: String, bytes: Int, width: Int, height: Int, thumb: Data? = nil, seconds: Int? = nil) {
        self.id = id
        self.mime = mime
        self.bytes = bytes
        self.width = width
        self.height = height
        self.thumb = thumb
        self.seconds = seconds
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: JSONKey.self)
        id = try c.req("id")
        mime = c.get("mime", "")
        bytes = c.get("bytes", 0)
        width = c.get("width", 0)
        height = c.get("height", 0)
        thumb = (c.opt("thumb") as String?).flatMap { Data(base64Encoded: $0) }
        seconds = c.opt("seconds")
    }
}

/// Uploading and downloading attachments over a channel, in chunks
/// (docs/spec/05-protocol.md#attachments).
public enum AttachmentTransfer {
    /// The most bytes in one `attach.chunk` or `attach.get`.
    public static let chunkSize = 131_072
    /// The largest image the daemon takes.
    public static let maxBytes = 10_485_760
    /// The largest video read from a Mac; how large one sent to it may be is its own to say
    /// (`Welcome.Host.videoBytes`).
    public static let maxVideoBytes = 52_428_800
    /// The most pixels on a side the daemon takes.
    public static let maxSide = 8192
    /// The most attachments in one instruction.
    public static let maxPerMessage = 6

    /// Sends one command and gives its result, ok or not; throws only when no result came
    /// (the connection ended, a timeout).
    public typealias Send = @Sendable (Command.Op) async throws -> CommandResult

    public enum Failure: Error, Equatable, CustomStringConvertible {
        /// The daemon refused a step: `code` is its reason (`limit`, `checksum`, `bad_image`,
        /// `not_found`, …).
        case refused(code: String, message: MacText?)
        /// An answer that doesn't read as the protocol says.
        case badAnswer(String)
        /// The downloaded bytes don't match the SHA-256 the daemon gave.
        case checksum

        public var description: String {
            switch self {
            case let .refused(code, message): message?.english ?? code
            case .badAnswer(let what): "the Mac's answer didn't read as expected (\(what))"
            case .checksum: "the image didn't arrive intact"
            }
        }
    }

    /// Lowercase hex SHA-256, as `attach.begin` declares it.
    public static func sha256(_ data: Data) -> String {
        SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
    }

    /// Uploads `data` and ends the upload: its attachment object. It starts with
    /// `attach.begin`, so after a reconnect the same call resumes from what the daemon has
    /// (or, for one that ended, just ends it again). `progress` gets the bytes the daemon has.
    /// `busy` at the end is waited out a few times; `incomplete` and `storage` (the daemon lost
    /// what it had) begin again from where the daemon says.
    public static func upload(
        _ data: Data, mime: String, send: Send, progress: @Sendable (Int) -> Void = { _ in },
        pause: @Sendable (Int) async throws -> Void = { try await Task.sleep(for: .milliseconds(250 << $0)) }
    ) async throws -> Attachment {
        let sha = sha256(data)
        let span = 0...data.count
        var restarts = 0
        // An ok chunk that said more than was sent: asked again with attach.begin, a few times
        // in a row at most (a begin that confirms it starts the count again).
        var claimed: Int?
        var claims = 0
        /// The most the daemon has confirmed with attach.begin.
        var confirmed = -1
        upload: while true {
            let begun = try await send(.attachBegin(mime: mime, bytes: data.count, sha256: sha))
            let begin = try answer(begun)
            guard case .string(let id)? = begin["attachment_id"], var received = int(begin["received"]),
                  span.contains(received)
            else { throw Failure.badAnswer("attach.begin") }
            if let at = claimed, received >= at, received > confirmed { claims = 0 }
            confirmed = max(confirmed, received)
            claimed = nil
            progress(received)
            // Each chunk moves on, or the daemon says it has less (bad_offset, below what was
            // sent): from there, a few times at most.
            var resyncs = 0
            while received < data.count {
                let end = min(received + chunkSize, data.count)
                let r = try await send(.attachChunk(id: id, offset: received, data: data.subdata(in: received..<end)))
                let next: Int
                if !r.ok, r.code == "bad_offset" {
                    guard case .object(let d)? = r.data, let at = int(d["received"]), (0..<received).contains(at),
                          resyncs < 4
                    else { throw Failure.badAnswer("attach.chunk") }
                    resyncs += 1
                    next = at
                } else if !r.ok, r.code == "storage", restarts < 2 {
                    restarts += 1
                    continue upload
                } else {
                    // What it has now: more than before. More than was sent (the same bytes
                    // uploaded from elsewhere meanwhile) is asked again with attach.begin.
                    guard let at = int(try answer(r)["received"]), at > received, span.contains(at) else {
                        throw Failure.badAnswer("attach.chunk")
                    }
                    if at > end {
                        guard claims < 2 else { throw Failure.badAnswer("attach.chunk") }
                        claims += 1
                        claimed = at
                        continue upload
                    }
                    next = at
                }
                received = next
                progress(received)
            }
            var waits = 0
            while true {
                let ended = try await send(.attachEnd(id: id))
                if !ended.ok {
                    switch ended.code {
                    case "busy" where waits < 5:
                        try await pause(waits)
                        waits += 1
                        continue
                    case "incomplete" where restarts < 2, "storage" where restarts < 2:
                        restarts += 1
                        continue upload
                    default: break
                    }
                }
                guard case .object(let object)? = try answer(ended)["attachment"],
                      let attachment = try? JSONDecoder().decode(Attachment.self, from: JSONEncoder().encode(JSONValue.object(object)))
                else { throw Failure.badAnswer("attach.end") }
                return attachment
            }
        }
    }

    /// Downloads attachment `id` whole, and checks it against the SHA-256 the daemon gives.
    public static func download(
        _ id: String, send: Send, progress: @Sendable (Int, Int) -> Void = { _, _ in }
    ) async throws -> (data: Data, mime: String) {
        var data = Data()
        var total = -1
        var mime = ""
        var sha = ""
        repeat {
            // No longer wanted: the rest stays there.
            try Task.checkCancellation()
            let got = try answer(try await send(.attachGet(id: id, offset: data.count)))
            guard let bytes = int(got["bytes"]), bytes > 0, bytes <= maxVideoBytes, case .string(let piece)? = got["data"],
                  let chunk = Data(base64Encoded: piece), !chunk.isEmpty, int(got["offset"]) ?? data.count == data.count,
                  data.count + chunk.count <= bytes, total < 0 || bytes == total
            else { throw Failure.badAnswer("attach.get") }
            if total < 0 {
                total = bytes
                if case .string(let m)? = got["mime"] { mime = m }
                if case .string(let s)? = got["sha256"] { sha = s }
            }
            data.append(chunk)
            progress(data.count, total)
        } while data.count < total
        guard sha256(data) == sha.lowercased() else { throw Failure.checksum }
        return (data, mime)
    }

    /// The `data` of an ok result, or the refusal.
    private static func answer(_ r: CommandResult) throws -> [String: JSONValue] {
        guard r.ok else { throw Failure.refused(code: r.code ?? "refused", message: r.message) }
        guard case .object(let data)? = r.data else { return [:] }
        return data
    }

    private static func int(_ value: JSONValue?) -> Int? {
        if case .integer(let n)? = value { return Int(exactly: n) }
        return nil
    }
}

/// Words for speech recognition (docs/spec/05-protocol.md#vocabulary).
public struct Vocabulary: Sendable, Equatable {
    public var terms: [String]
    /// A limit cut the list short.
    public var partial: Bool

    public init(terms: [String] = [], partial: Bool = false) {
        self.terms = terms
        self.partial = partial
    }

    /// From a `vocab.get` result's `data`.
    public init(data: JSONValue?) {
        guard case .object(let d)? = data else {
            self.init()
            return
        }
        var terms: [String] = []
        if case .array(let all)? = d["terms"] {
            for case .string(let term) in all where !term.isEmpty { terms.append(term) }
        }
        self.init(terms: Array(terms.prefix(500)), partial: d["partial"] == .bool(true))
    }
}
