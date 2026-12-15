import Foundation

/// What the share extension sends to a session (docs/spec/07-ios-app.md#targets): text and
/// links go into the device outbox as an instruction; one with images, which go only over a
/// channel, waits here with its images until the app has a channel to that Mac, uploads
/// them and sends it.
public struct SharedInstruction: Codable, Sendable, Identifiable, Equatable {
    public var id: String
    /// The host's id.
    public var host: String
    public var session: String
    public var text: String
    /// The prepared images' file names in the queue's folder, and their types.
    public var images: [SharedImage]
    /// When it was shared, ms since the Unix epoch.
    public var created: Int64

    public struct SharedImage: Codable, Sendable, Equatable {
        public var file: String
        public var mime: String
    }
}

/// The instructions with images that wait for the app, in the App Group.
public struct ShareQueue: Sendable {
    public let file: SharedFile<[SharedInstruction]>
    public let folder: URL
    /// At most this many wait; the user sends or discards them in the app.
    public static let maxEntries = 20

    public init(directory: URL) {
        file = SharedFile(url: directory.appending(path: "shared.json"))
        folder = directory.appending(path: "shared", directoryHint: .isDirectory)
    }

    public var entries: [SharedInstruction] { file.read() ?? [] }

    public enum Failure: Error, Equatable, CustomStringConvertible {
        case full
        case unwritable(String)

        public var description: String {
            switch self {
            case .full: "too many shared instructions wait"
            case .unwritable(let why): "cannot keep it: \(why)"
            }
        }
    }

    /// Keeps an instruction with its prepared images.
    @discardableResult
    public func add(
        host: String, session: String, text: String, images: [PreparedImage], nowMS: Int64 = Date.now.unixMilliseconds
    ) throws(Failure) -> SharedInstruction {
        let id = UUIDv7.make()
        var stored: [SharedInstruction.SharedImage] = []
        do {
            try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
            for (i, image) in images.prefix(AttachmentTransfer.maxPerMessage).enumerated() {
                let name = "\(id)-\(i)"
                #if os(iOS)
                try image.data.write(to: folder.appending(path: name), options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
                #else
                try image.data.write(to: folder.appending(path: name), options: .atomic)
                #endif
                stored.append(.init(file: name, mime: image.mime))
            }
            let entry = SharedInstruction(
                id: id, host: host, session: session, text: text, images: stored, created: nowMS)
            try file.update(initial: []) { list in
                guard list.count < Self.maxEntries else { throw Failure.full }
                list.append(entry)
                return (true, ())
            }
            return entry
        } catch {
            for image in stored { try? FileManager.default.removeItem(at: folder.appending(path: image.file)) }
            if let failure = error as? Failure { throw failure }
            throw .unwritable(String(describing: error))
        }
    }

    /// The bytes of one of its images.
    public func data(of image: SharedInstruction.SharedImage) -> Data? {
        guard !image.file.contains("/") else { return nil }
        return try? Data(contentsOf: folder.appending(path: image.file))
    }

    /// Sent, or discarded: it goes, with its images.
    public func remove(_ id: String) {
        let removed = try? file.update(initial: []) { list -> (save: Bool, result: SharedInstruction?) in
            guard let i = list.firstIndex(where: { $0.id == id }) else { return (false, nil) }
            return (true, list.remove(at: i))
        }
        for image in (removed ?? nil)?.images ?? [] {
            try? FileManager.default.removeItem(at: folder.appending(path: image.file))
        }
    }
}

/// The sessions the share extension offers, as the app last saw them: written by the app,
/// read by the extensions.
public struct SharedSessions: Codable, Sendable, Equatable {
    public struct Host: Codable, Sendable, Equatable {
        public var id: String
        public var name: String
        public var sessions: [Session]

        public init(id: String, name: String, sessions: [Session]) {
            self.id = id
            self.name = name
            self.sessions = sessions
        }
    }

    public struct Session: Codable, Sendable, Equatable {
        public var id: String
        public var agent: String
        public var label: String?
        /// The directory's last component.
        public var dir: String
        /// It is rc on: it takes instructions.
        public var rc: Bool
        public var needsYou: Bool
        /// Last activity, ms since the Unix epoch.
        public var active: Int64

        public init(id: String, agent: String, label: String?, dir: String, rc: Bool, needsYou: Bool, active: Int64) {
            self.id = id
            self.agent = agent
            self.label = label
            self.dir = dir
            self.rc = rc
            self.needsYou = needsYou
            self.active = active
        }
    }

    public var hosts: [Host]
    /// When the app wrote it, ms since the Unix epoch.
    public var updated: Int64

    public init(hosts: [Host], updated: Int64) {
        self.hosts = hosts
        self.updated = updated
    }

    /// Sessions that need you, over all hosts.
    public var needingYou: Int { hosts.reduce(0) { $0 + $1.sessions.count(where: \.needsYou) } }
}
