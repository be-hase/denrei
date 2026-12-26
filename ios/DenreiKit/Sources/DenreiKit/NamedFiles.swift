import Foundation

/// A file on the Mac that a reply names: a page or an image
/// (docs/spec/05-protocol.md#files-a-reply-names).
public struct NamedFile: Decodable, Sendable, Equatable, Hashable {
    /// What it opens as.
    public enum Kind: Sendable { case page, image }

    /// Absolute.
    public var path: String
    public var mime: String
    /// Its size when the reply was written.
    public var bytes: Int

    public init(path: String, mime: String, bytes: Int) {
        self.path = path
        self.mime = mime
        self.bytes = bytes
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: JSONKey.self)
        path = try c.req("path")
        mime = c.get("mime", "")
        bytes = c.get("bytes", 0)
    }

    public var name: String { (path as NSString).lastPathComponent }

    /// `nil` for a type this app can't open, which a newer Mac may name.
    public var kind: Kind? {
        switch mime {
        case "text/html", "image/svg+xml": .page
        case "image/png", "image/jpeg", "image/gif", "image/webp", "image/heic": .image
        default: nil
        }
    }

    /// One of a list: an entry that doesn't read is left out, not the list.
    struct Lenient: Decodable {
        var file: NamedFile?
        init(from decoder: any Decoder) throws { file = try? NamedFile(from: decoder) }
    }
}

/// Fetching the files that a reply names, part by part (`file.get`).
public enum FileTransfer {
    /// The largest file the daemon gives.
    public static let maxBytes = 20 * 1024 * 1024

    /// The file at `path`, which event `seq` of `session` names, whole; with `asset`, the one a
    /// page at `path` needs, by its path from the page's directory. One that changes on the way
    /// is read again from its start, a few times at most.
    public static func download(
        session: String, seq: Int64, path: String, asset: String? = nil, send: AttachmentTransfer.Send
    ) async throws -> (data: Data, mime: String) {
        var restarts = 0
        restart: while true {
            var data = Data()
            var version: String?
            while true {
                let r = try await send(.fileGet(session: session, seq: seq, path: path, asset: asset, offset: data.count))
                // Shorter than what is here already: it changed.
                if !r.ok, r.code == "bad_offset", !data.isEmpty, restarts < 3 {
                    restarts += 1
                    continue restart
                }
                guard r.ok else { throw AttachmentTransfer.Failure.refused(code: r.code ?? "refused", message: r.message) }
                guard case .object(let got)? = r.data, case .integer(let size)? = got["bytes"], let bytes = Int(exactly: size),
                      (0...maxBytes).contains(bytes), case .string(let of)? = got["version"],
                      case .string(let piece)? = got["data"], let part = Data(base64Encoded: piece)
                else { throw AttachmentTransfer.Failure.badAnswer("file.get") }
                if let version, version != of {
                    guard restarts < 3 else { throw AttachmentTransfer.Failure.badAnswer("file.get") }
                    restarts += 1
                    continue restart
                }
                version = of
                guard data.count + part.count <= bytes, !part.isEmpty || data.count == bytes else {
                    throw AttachmentTransfer.Failure.badAnswer("file.get")
                }
                data.append(part)
                if data.count == bytes {
                    var mime = ""
                    if case .string(let m)? = got["mime"] { mime = m }
                    return (data, mime)
                }
            }
        }
    }
}
