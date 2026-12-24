import Foundation

/// What the share extension sends to a session (docs/spec/07-ios-app.md#share-extension):
/// text, links and images, waiting in the share extension's own group until the app takes
/// it. Without images the app moves it into the device outbox; with images, which go only
/// over a channel, it waits here until the app has a channel to that Mac, uploads them and
/// sends it.
public struct SharedInstruction: Codable, Sendable, Identifiable, Equatable {
    /// Also the instruction's `command_id`.
    public var id: String
    /// The host's id.
    public var host: String
    public var session: String
    public var text: String
    /// The prepared images' file names in the queue's folder, and their types.
    public var images: [SharedImage]
    /// When it was shared, ms since the Unix epoch.
    public var created: Int64
    /// The uploads it was handed to a channel with: from then on it is only ever sent again
    /// with these, so the Mac answers it as it did.
    public var sent: [String]?
    /// Why it won't be sent: it stays, without its images, until the user discards it.
    public var failure: String?

    public struct SharedImage: Codable, Sendable, Equatable {
        public var file: String
        public var mime: String
        public var bytes: Int?

        public init(file: String, mime: String, bytes: Int? = nil) {
            self.file = file
            self.mime = mime
            self.bytes = bytes
        }
    }
}

/// The instructions shared to sessions, waiting for the app.
public struct ShareQueue: Sendable {
    public let file: SharedFile<[SharedInstruction]>
    public let folder: URL
    /// At most this many wait (failures included); the user sends or discards them in the app.
    public static let maxEntries = 20
    /// The images of one share take at most this many bytes, prepared.
    public static let maxBytes = 40 * 1024 * 1024
    /// An image file no entry names (a share extension that ended while it worked) goes
    /// this long after it was written (ms).
    public static let strayAfter: Int64 = 3600 * 1000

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

    /// Writes one prepared image to the folder, before its instruction is kept: one at a
    /// time, so that no more than one is held in memory.
    public func stage(_ image: PreparedImage) throws(Failure) -> SharedInstruction.SharedImage {
        let name = UUIDv7.make()
        do {
            try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
            #if os(iOS)
            try image.data.write(to: folder.appending(path: name), options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
            #else
            try image.data.write(to: folder.appending(path: name), options: .atomic)
            #endif
        } catch {
            throw .unwritable(String(describing: error))
        }
        return .init(file: name, mime: image.mime, bytes: image.data.count)
    }

    /// Staged images not kept after all (the share was cancelled) go.
    public func unstage(_ images: [SharedInstruction.SharedImage]) {
        for image in images where !image.file.contains("/") {
            try? FileManager.default.removeItem(at: folder.appending(path: image.file))
        }
    }

    /// Keeps an instruction with its staged images. If it can't be kept they stay staged:
    /// the caller tries again or lets them go.
    @discardableResult
    public func add(
        host: String, session: String, text: String, staged: [SharedInstruction.SharedImage],
        nowMS: Int64 = Date.now.unixMilliseconds
    ) throws(Failure) -> SharedInstruction {
        let entry = SharedInstruction(
            id: UUIDv7.make(), host: host, session: session, text: text,
            images: Array(staged.prefix(AttachmentTransfer.maxPerMessage)), created: nowMS)
        do {
            try file.update(initial: []) { list in
                guard list.count < Self.maxEntries else { throw Failure.full }
                list.append(entry)
                return (true, ())
            }
            return entry
        } catch {
            if let failure = error as? Failure { throw failure }
            throw .unwritable(String(describing: error))
        }
    }

    /// Keeps an instruction with its prepared images (staged one by one).
    @discardableResult
    public func add(
        host: String, session: String, text: String, images: [PreparedImage], nowMS: Int64 = Date.now.unixMilliseconds
    ) throws(Failure) -> SharedInstruction {
        var staged: [SharedInstruction.SharedImage] = []
        do {
            for image in images.prefix(AttachmentTransfer.maxPerMessage) { staged.append(try stage(image)) }
        } catch {
            unstage(staged)
            throw error
        }
        do {
            return try add(host: host, session: session, text: text, staged: staged, nowMS: nowMS)
        } catch {
            unstage(staged)
            throw error
        }
    }

    /// The bytes of one of its images.
    public func data(of image: SharedInstruction.SharedImage) -> Data? {
        guard !image.file.contains("/") else { return nil }
        return try? Data(contentsOf: folder.appending(path: image.file))
    }

    /// Notes the uploads it is about to be handed to a channel with, before it is: false if
    /// that couldn't be stored (then it isn't sent now). Uploads noted before stay.
    public func sending(_ id: String, with uploads: [String]) -> Bool {
        let stored = try? file.update(initial: []) { list -> (save: Bool, result: Bool) in
            guard let i = list.firstIndex(where: { $0.id == id }), list[i].failure == nil else { return (false, false) }
            if list[i].sent != nil { return (false, true) }
            list[i].sent = uploads
            return (true, true)
        }
        return stored == true
    }

    /// It won't be sent: its images go, and it stays with `why` until it is discarded.
    public func fail(_ id: String, why: String) {
        let failed = try? file.update(initial: []) { list -> (save: Bool, result: SharedInstruction?) in
            guard let i = list.firstIndex(where: { $0.id == id }), list[i].failure == nil else { return (false, nil) }
            let before = list[i]
            list[i].failure = why
            list[i].images = []
            return (true, before)
        }
        unstage((failed ?? nil)?.images ?? [])
    }

    /// Sent, or discarded: it goes, with its images.
    public func remove(_ id: String) {
        let removed = try? file.update(initial: []) { list -> (save: Bool, result: SharedInstruction?) in
            guard let i = list.firstIndex(where: { $0.id == id }) else { return (false, nil) }
            return (true, list.remove(at: i))
        }
        unstage((removed ?? nil)?.images ?? [])
    }

    /// Takes what another queue holds (one kept where shares no longer wait), and removes
    /// that one: its images are copied here, its entries are kept here (not twice), and only
    /// then does it go. If that can't be done now it stays as it is, for the next time.
    public func takeOver(_ other: ShareQueue) {
        let fm = FileManager.default
        guard other.file.url != file.url, fm.fileExists(atPath: other.file.url.path(percentEncoded: false)) else {
            return
        }
        do {
            try FileLock.with(other.file.url) {
                let theirs = try other.file.load() ?? []
                try fm.createDirectory(at: folder, withIntermediateDirectories: true)
                for image in theirs.flatMap(\.images) where !image.file.contains("/") {
                    let to = folder.appending(path: image.file)
                    let from = other.folder.appending(path: image.file)
                    guard !fm.fileExists(atPath: to.path(percentEncoded: false)),
                          fm.fileExists(atPath: from.path(percentEncoded: false)) else { continue }
                    try fm.copyItem(at: from, to: to)
                }
                try file.update(initial: []) { list in
                    let here = Set(list.map(\.id))
                    let taken = theirs.filter { !here.contains($0.id) }
                    list.append(contentsOf: taken)
                    return (!taken.isEmpty, ())
                }
                try fm.removeItem(at: other.file.url)
            }
            try? fm.removeItem(at: other.folder)
        } catch {
            // Left for the next time.
        }
    }

    /// Image files no entry names, written more than `strayAfter` ago, go.
    public func sweep(nowMS: Int64 = Date.now.unixMilliseconds) {
        guard let list = try? file.update(initial: [], { list in (false, list) }) else { return }
        let named = Set(list.flatMap { $0.images.map(\.file) })
        let files = (try? FileManager.default.contentsOfDirectory(
            at: folder, includingPropertiesForKeys: [.contentModificationDateKey])) ?? []
        for url in files where !named.contains(url.lastPathComponent) {
            let written = (try? url.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate
            if let written, nowMS - written.unixMilliseconds > Self.strayAfter {
                try? FileManager.default.removeItem(at: url)
            }
        }
    }
}

/// The sessions the share extension offers, as the app last saw them: written by the app,
/// read by the extension.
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
}

/// What the attention widget shows, as the app last saw it: written by the app, read by the
/// widget, and no more than it shows.
public struct SharedAttention: Codable, Sendable, Equatable {
    /// The first session that needs you.
    public struct First: Codable, Sendable, Equatable {
        public var host: String
        public var session: String
        /// Its name, which may be words of the conversation; nil on the Lock Screen.
        public var name: String?
    }

    /// Sessions that need you, over all hosts.
    public var count: Int
    public var first: First?
    /// When the app wrote it, ms since the Unix epoch.
    public var updated: Int64

    public init(_ sessions: SharedSessions) {
        let needing = sessions.hosts.flatMap { host in host.sessions.filter(\.needsYou).map { (host.id, $0) } }
        count = needing.count
        first = needing.first.map { host, s in
            First(host: host, session: s.id, name: s.label ?? "\(s.agent == "codex" ? "Codex" : "Claude") · \(s.dir)")
        }
        updated = sessions.updated
    }

    /// What a Lock Screen widget gets of it: anyone can read one, so nothing of a conversation.
    public var onLockScreen: SharedAttention {
        var out = self
        out.first?.name = nil
        return out
    }

    /// Whether the widget shows the same with `other`, but for when the app saw it.
    public func shows(_ other: SharedAttention?) -> Bool { count == other?.count && first == other?.first }
}
