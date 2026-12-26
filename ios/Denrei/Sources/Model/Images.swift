import CryptoKit
import DenreiKit
import Foundation
import UIKit

// Images sent with an instruction, and those the timeline shows
// (docs/spec/07-ios-app.md#images).

/// One image in the composer: prepared, then uploaded when the instruction is sent.
@MainActor
@Observable
final class ImageChip: Identifiable {
    enum State: Equatable {
        case preparing
        /// Ready to upload.
        case ready
        /// Bytes the Mac has, of all.
        case uploading(Int, of: Int)
        case uploaded
        /// Why it can't be sent (as it is).
        case failed(String)
    }

    let id = UUID()
    private(set) var state: State = .preparing
    private(set) var prepared: PreparedImage?
    /// A small copy for the chip.
    private(set) var preview: UIImage?
    /// The upload, once the Mac has all of it.
    private(set) var attachment: Attachment?
    /// The id of an upload kept from a request not answered (its bytes are on the Mac).
    private(set) var keptID: String?

    /// The id to send without uploading.
    var uploadedID: String? { attachment?.id ?? keptID }
    /// It can be uploaded, or needn't be.
    var usable: Bool { prepared != nil || keptID != nil }

    fileprivate func set(_ state: State) { self.state = state }

    /// Its upload was cut off by the connection: taken up again once connected.
    fileprivate(set) var interrupted = false

    /// The chip's small copy, made off the main thread.
    nonisolated static func preview(_ data: Data) -> UIImage? {
        UIImage(data: data)?.preparingThumbnail(of: CGSize(width: 160, height: 160))
    }

    fileprivate func ready(_ image: PreparedImage, preview: UIImage?) {
        prepared = image
        self.preview = preview
        state = .ready
    }

    fileprivate func uploaded(_ attachment: Attachment) {
        self.attachment = attachment
        state = .uploaded
    }

    fileprivate func kept(_ id: String) {
        keptID = id
        state = .uploaded
    }

    /// A kept upload's bytes, from this device's cache: uploaded again from them if the Mac
    /// no longer takes the id.
    fileprivate func restore(_ image: PreparedImage, preview: UIImage?) {
        prepared = image
        // Refused meanwhile: it can be uploaded again now.
        if keptID == nil, case .failed = state { state = .ready }
        self.preview = preview
    }

    /// The Mac no longer takes the upload (used elsewhere, or expired): uploaded again next.
    fileprivate func forgetUpload() {
        attachment = nil
        if keptID != nil {
            keptID = nil
            if prepared == nil {
                state = .failed(String(localized: "The Mac no longer has this image. Remove it and add it again."))
            }
        }
        if prepared != nil { state = .ready }
    }
}

/// The images of one instruction. It holds more than one takes (`AttachmentTransfer.maxPerMessage`)
/// when more are given to it, so that none is lost, and isn't sent until some are removed.
@MainActor
@Observable
final class ImageDraft {
    private(set) var chips: [ImageChip] = []
    /// The Mac uploads went to: uploads given up are discarded there, and their cached
    /// copies here.
    private weak var uploadedTo: HostConnection?
    /// At most two images are prepared at a time: each takes a lot of memory.
    nonisolated private static let preparing = Slots(2)

    /// Every draft there is: an upload another one holds isn't discarded.
    private static var all: [Weak] = []
    /// Uploads under way in any draft: one may come back with an id given up here (the Mac
    /// gives the same bytes the same upload), so discards wait for them.
    private static var uploading = 0
    private struct Weak {
        weak var draft: ImageDraft?
    }

    init() {
        Self.all.removeAll { $0.draft == nil }
        Self.all.append(Weak(draft: self))
    }

    var remaining: Int { max(0, AttachmentTransfer.maxPerMessage - chips.count) }
    var isEmpty: Bool { chips.isEmpty }
    /// Preparing or uploading.
    var busy: Bool {
        chips.contains {
            switch $0.state {
            case .preparing, .uploading: true
            default: false
            }
        }
    }
    /// More than one instruction takes.
    var tooMany: Bool { chips.count > AttachmentTransfer.maxPerMessage }
    /// Each can be sent: none is still preparing or can't be read, and there aren't too many.
    var sendable: Bool { !busy && !tooMany && chips.allSatisfy(\.usable) }

    /// What `upload` gave: the ids to send, and the chips they came from.
    struct Uploaded {
        let ids: [String]
        fileprivate let chips: Set<UUID>
    }

    /// The Mac's ids of those it has.
    var uploadedIDs: [String] { chips.compactMap(\.uploadedID) }

    /// The draft has the images `sent` has (without it, none), and no other.
    func unchanged(since sent: Uploaded?) -> Bool { Set(chips.map(\.id)) == sent?.chips ?? [] }

    /// Prepares `data` (from Photos, the camera, the pasteboard) as the settings say.
    func add(_ data: Data) {
        prepare(data, into: reserve())
    }

    /// A chip for an image still being read (from Photos), so that it counts and holds the
    /// instruction back meanwhile.
    func reserve() -> ImageChip {
        let chip = ImageChip()
        chips.append(chip)
        return chip
    }

    /// The uploads of an unanswered request, back in an empty draft: sent as they are, by id
    /// (so that the request stays the same), and uploaded again from the cached copy if the
    /// Mac no longer takes one.
    func keep(_ ids: [String], from host: KeyID) {
        guard chips.isEmpty else { return }
        add(ids, from: host)
    }

    /// The images of an instruction the Mac took and then dropped (`ids`, their uploads), back in
    /// the draft: uploaded anew when it is sent again. False, with nothing changed, when there is
    /// no room for them all.
    func putBack(_ ids: [String], from host: KeyID?) -> Bool {
        // Those still here, the answer to the instruction not being in yet, stay as they are.
        let gone = ids.filter { id in !chips.contains { $0.uploadedID == id } }
        guard gone.count <= remaining, gone.isEmpty || host != nil else { return false }
        if let host { add(gone, from: host) }
        forgetUploads(ids)
        return true
    }

    /// Its images, for another draft: they stay as they are, uploads included.
    func handOver() -> [ImageChip] {
        defer { chips = [] }
        return chips
    }

    /// Images another draft handed over, all of them, also past what an instruction takes.
    func take(_ given: [ImageChip], for host: HostConnection) {
        guard !given.isEmpty else { return }
        uploadedTo = host
        chips += given
    }

    private func add(_ ids: [String], from host: KeyID) {
        for id in ids {
            let chip = ImageChip()
            chip.kept(id)
            chips.append(chip)
            Task {
                guard let data = await ImageCache.shared.data(for: id, host: host) else { return }
                let read = await Task.detached(priority: .userInitiated) { () -> (PreparedImage, UIImage?)? in
                    guard let image = UIImage(data: data), let cg = image.cgImage else { return nil }
                    // The cache holds what was uploaded: a PNG or a JPEG.
                    let mime = data.starts(with: [0x89, 0x50, 0x4E, 0x47]) ? "image/png" : "image/jpeg"
                    return (PreparedImage(data: data, mime: mime, width: cg.width, height: cg.height),
                            ImageChip.preview(data))
                }.value
                if let (image, preview) = read { chip.restore(image, preview: preview) }
            }
        }
    }

    func prepare(_ data: Data, into chip: ImageChip) {
        prepare(into: chip) { data }
    }

    /// Reads an image (from Photos, or the camera's encoded) with `load` and prepares it into
    /// a reserved chip, holding one of the slots throughout: the original and its pixels
    /// both take memory.
    func prepare(into chip: ImageChip, load: @escaping @Sendable () async -> Data?) {
        let longEdge = Settings.shared.imageLongEdge
        let format = Settings.shared.imageFormat
        Task {
            let result = await Task.detached(priority: .userInitiated) {
                await Self.preparing.take()
                let data = await load()
                let result = Result { () throws(ImagePreparation.Failure) in
                    guard let data else { throw .unreadable }
                    let image = try ImagePreparation.prepare(data, longEdge: longEdge, format: format)
                    return (image, ImageChip.preview(image.data))
                }
                await Self.preparing.give()
                return result
            }.value
            switch result {
            case .success(let (image, preview)): chip.ready(image, preview: preview)
            case .failure(let failure): chip.set(.failed(Self.describe(failure)))
            }
        }
    }

    /// Removed before it was sent: its upload is discarded on the Mac (so it no longer counts
    /// against this device's share there), and its cached copy goes.
    func remove(_ chip: ImageChip) {
        chips.removeAll { $0.id == chip.id }
        letGo([chip])
    }

    /// Given up (not sent), but for the uploads in `keeping` (a request that may be sent
    /// again has them).
    func clear(keeping: Set<String> = []) {
        let gone = chips
        chips = []
        letGo(gone, keeping: keeping)
    }

    /// All sent: they go from the draft, and stay on the Mac and in the cache.
    func removeAll() {
        chips = []
    }

    private func letGo(_ gone: [ImageChip], keeping: Set<String> = []) {
        guard let host = uploadedTo else { return }
        // Only this draft's own uploads: a kept id may belong to a request still unanswered,
        // and one that another draft holds (kept from the same request) stays too.
        func held(_ id: String) -> Bool {
            Self.all.contains { $0.draft?.chips.contains { $0.uploadedID == id } == true }
        }
        let candidates = gone.compactMap(\.attachment?.id).filter { !keeping.contains($0) && !held($0) }
        guard !candidates.isEmpty else { return }
        // Its upload goes: one kept elsewhere (with a launch that failed) is uploaded anew.
        for chip in gone where chip.attachment.map({ candidates.contains($0.id) }) == true { chip.forgetUpload() }
        Task {
            while Self.uploading > 0 { try? await Task.sleep(for: .milliseconds(200)) }
            for id in candidates where !held(id) {
                // Not reached (offline): the Mac lets it go an hour after its upload.
                _ = try? await host.send(.attachDiscard(id: id))
                await ImageCache.shared.evict(id, host: host.host.id)
            }
        }
    }

    /// Uploads cut off by the connection, taken up again (a new attach.begin goes on from
    /// what the Mac has). Nothing is sent.
    func resume(to host: HostConnection) {
        let cut = chips.filter(\.interrupted)
        guard !busy, resuming == nil, !cut.isEmpty else { return }
        resuming = Task {
            _ = try? await upload(cut, to: host)
            resuming = nil
        }
    }

    private var resuming: Task<Void, Never>?

    /// The chips sent go (their cached copies stay, to show); any added meanwhile stay.
    func clear(_ sent: Uploaded) {
        chips.removeAll { sent.chips.contains($0.id) }
    }

    /// Uploads those not uploaded yet, one at a time: their ids, in order, each once (the same
    /// image twice is the same upload). A chip that can't be uploaded says why, and this throws.
    func upload(to host: HostConnection) async throws -> Uploaded {
        // After uploads being taken up again, which these may include.
        await resuming?.value
        return try await upload(chips, to: host)
    }

    private func upload(_ sending: [ImageChip], to host: HostConnection) async throws -> Uploaded {
        var ids: [String] = []
        uploadedTo = host
        func use(_ id: String) { if !ids.contains(id) { ids.append(id) } }
        for chip in sending {
            if let id = chip.uploadedID {
                use(id)
                continue
            }
            guard let image = chip.prepared else { throw ImageDraftError.notReady }
            let total = image.data.count
            chip.set(.uploading(0, of: total))
            chip.interrupted = false
            Self.uploading += 1
            defer { Self.uploading -= 1 }
            do {
                let attachment = try await host.upload(image) { received in
                    Task { @MainActor in
                        if case .uploading = chip.state { chip.set(.uploading(received, of: total)) }
                    }
                }
                chip.uploaded(attachment)
                use(attachment.id)
            } catch {
                chip.interrupted = error is ConnectionError
                chip.set(.failed(Self.describe(error)))
                throw error
            }
        }
        return Uploaded(ids: ids, chips: Set(sending.map(\.id)))
    }

    /// The Mac refused the instruction's attachments (one used elsewhere, or expired): each
    /// is uploaded again when it is sent again.
    func forgetUploads() {
        for chip in chips { chip.forgetUpload() }
    }

    /// Those of `ids` only (a request refused for them), others staying as they are.
    func forgetUploads(_ ids: [String]) {
        for chip in chips where chip.uploadedID.map(ids.contains) == true { chip.forgetUpload() }
    }

    static func describe(_ failure: ImagePreparation.Failure) -> String {
        switch failure {
        case .unreadable: String(localized: "This image can't be read.")
        case .tooLarge: String(localized: "Too large to send, even made smaller (at most 10 MB).")
        }
    }

    static func describe(_ error: any Error) -> String {
        guard case let AttachmentTransfer.Failure.refused(code, message) = error else {
            if error is ConnectionError { return String(localized: "Not sent: the connection ended. Send again to go on.") }
            return error.userText
        }
        let text: String = switch code {
        case "limit": String(localized: "The Mac holds no more images for now (this device's unsent images, or all it keeps, are at their limit). Send or remove some, or wait: the Mac lets images that aren't sent go an hour after their upload.")
        case "checksum": String(localized: "The image didn't arrive intact. Send again.")
        case "bad_image": String(localized: "The Mac couldn't read this image.")
        case "not_found": String(localized: "The Mac no longer has this upload. Send again to upload it anew.")
        case "incomplete": String(localized: "The upload didn't complete. Send again.")
        case "busy": String(localized: "The Mac is busy checking other images. Send again shortly.")
        case "storage": String(localized: "The Mac couldn't keep the upload. Send again.")
        default: String(localized: "The Mac refused the image: \(message?.userText ?? code)")
        }
        return text
    }
}

enum ImageDraftError: LocalizedError {
    case notReady
    var errorDescription: String? { String(localized: "An image isn't ready to send.") }
}

extension HostConnection {
    /// Sends a command and gives its result, ok or not.
    func result(of op: Command.Op) async throws -> CommandResult {
        do {
            return try await send(op)
        } catch let failed as CommandFailed {
            var result = CommandResult(commandID: "", ok: false, code: failed.code, message: failed.message)
            result.data = failed.data
            return result
        }
    }

    /// Uploads `image`: its attachment object. Kept in the cache, so this device shows its
    /// own copy.
    func upload(_ image: PreparedImage, progress: @escaping @Sendable (Int) -> Void) async throws -> Attachment {
        let send: AttachmentTransfer.Send = { [weak self] op in
            guard let self else { throw ConnectionError.closed }
            return try await self.result(of: op)
        }
        let epoch = await ImageCache.shared.epoch(host.id)
        var attachment: Attachment
        do {
            attachment = try await AttachmentTransfer.upload(image.data, mime: image.mime, send: send, progress: progress)
        } catch AttachmentTransfer.Failure.refused(code: "not_found", _) {
            // It expired between attach.begin and the end: a new upload.
            attachment = try await AttachmentTransfer.upload(image.data, mime: image.mime, send: send, progress: progress)
        }
        await ImageCache.shared.store(image.data, for: attachment.id, host: host.id, epoch: epoch)
        return attachment
    }

    /// Attachment `id` whole, from the cache or the Mac (checked against its SHA-256).
    func image(_ id: String) async throws -> Data {
        if let data = await ImageCache.shared.data(for: id, host: host.id) { return data }
        let epoch = await ImageCache.shared.epoch(host.id)
        let send: AttachmentTransfer.Send = { [weak self] op in
            guard let self else { throw ConnectionError.closed }
            return try await self.result(of: op)
        }
        let got = try await AttachmentTransfer.download(id, send: send)
        await ImageCache.shared.store(got.data, for: id, host: host.id, epoch: epoch)
        return got.data
    }

    /// A file that a reply names, from the Mac as it is now; with `asset`, one its page needs.
    func file(_ path: String, of reply: ReplyFiles, asset: String? = nil) async throws -> (data: Data, mime: String) {
        try await FileTransfer.download(session: reply.session, seq: reply.seq, path: path, asset: asset) { [weak self] op in
            guard let self else { throw ConnectionError.closed }
            return try await self.result(of: op)
        }
    }

    /// Words for speech recognition about a session, or a launch candidate's directory.
    func vocabulary(_ source: Command.Op.VocabSource) async throws -> Vocabulary {
        Vocabulary(data: try await send(.vocabGet(source)).data)
    }
}

/// Full images by host and attachment id, on disk under Caches, the least recently used let
/// go past `limit` bytes. Each host has its own folder: an id names an image on its Mac only.
actor ImageCache {
    static let shared = ImageCache()

    private let directory: URL
    private let limit: Int
    /// An image not shown or sent for this long goes, whatever the room.
    private let maxAge: TimeInterval
    /// Moves on when a host is forgotten: a transfer begun before stores nothing.
    private var epochs: [KeyID: Int] = [:]

    init(directory: URL? = nil, limit: Int = 200 * 1024 * 1024, maxAge: TimeInterval = 7 * 24 * 3600) {
        let directory = directory
            ?? FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0].appendingPathComponent("attachments")
        self.directory = directory
        self.limit = limit
        self.maxAge = maxAge
        let files = FileManager.default
        try? files.createDirectory(at: directory, withIntermediateDirectories: true)
        // Only hosts' folders belong here.
        for url in (try? files.contentsOfDirectory(at: directory, includingPropertiesForKeys: [.isDirectoryKey])) ?? []
        where (try? url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) != true {
            try? files.removeItem(at: url)
        }
        Self.trim(directory, limit: limit, maxAge: maxAge)
    }

    private func folder(_ host: KeyID) -> URL {
        directory.appendingPathComponent(host.bytes.map { String(format: "%02x", $0) }.joined())
    }

    private func url(_ id: String, host: KeyID) -> URL? {
        // Ids are 16 lowercase letters and digits: nothing else names a file here.
        guard !id.isEmpty, id.count <= 64, id.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber) }) else { return nil }
        return folder(host).appendingPathComponent(id)
    }

    func data(for id: String, host: KeyID) -> Data? {
        guard let url = url(id, host: host) else { return nil }
        // Past its age: gone, even before the next trim.
        if let used = try? url.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate,
           used < Date.now.addingTimeInterval(-maxAge) {
            try? FileManager.default.removeItem(at: url)
            return nil
        }
        guard let data = try? Data(contentsOf: url) else { return nil }
        // Used: the newest.
        try? FileManager.default.setAttributes([.modificationDate: Date.now], ofItemAtPath: url.path)
        return data
    }

    /// The host's epoch now, to store with what a transfer brings.
    func epoch(_ host: KeyID) -> Int { epochs[host, default: 0] }

    func store(_ data: Data, for id: String, host: KeyID, epoch: Int? = nil) {
        guard epoch.map({ $0 == self.epoch(host) }) ?? true, let url = url(id, host: host) else { return }
        try? FileManager.default.createDirectory(at: folder(host), withIntermediateDirectories: true)
        try? data.write(to: url, options: [.atomic, .completeFileProtection])
        Self.trim(directory, limit: limit, maxAge: maxAge)
    }

    /// An image no longer wanted here (an upload given up, a session closed).
    func evict(_ id: String, host: KeyID) {
        guard let url = url(id, host: host) else { return }
        try? FileManager.default.removeItem(at: url)
    }

    /// A host forgotten on this device: its images go.
    func forget(host: KeyID) {
        epochs[host, default: 0] += 1
        try? FileManager.default.removeItem(at: folder(host))
    }

    /// Lets go of images unused for `maxAge`, then the least recently used past `limit` bytes.
    private static func trim(_ directory: URL, limit: Int, maxAge: TimeInterval) {
        let keys: [URLResourceKey] = [.fileSizeKey, .contentModificationDateKey, .isRegularFileKey]
        guard let walk = FileManager.default.enumerator(at: directory, includingPropertiesForKeys: keys) else { return }
        var entries: [(URL, Int, Date)] = []
        for case let url as URL in walk {
            guard let v = try? url.resourceValues(forKeys: Set(keys)), v.isRegularFile == true else { continue }
            entries.append((url, v.fileSize ?? 0, v.contentModificationDate ?? .distantPast))
        }
        let oldest = Date.now.addingTimeInterval(-maxAge)
        entries.removeAll { url, _, used in
            guard used < oldest else { return false }
            try? FileManager.default.removeItem(at: url)
            return true
        }
        var total = entries.reduce(0) { $0 + $1.1 }
        guard total > limit else { return }
        entries.sort { $0.2 < $1.2 }
        for (url, size, _) in entries where total > limit {
            try? FileManager.default.removeItem(at: url)
            total -= size
        }
    }
}

/// At most `count` holders at a time; the others wait their turn.
actor Slots {
    private var free: Int
    private var waiting: [CheckedContinuation<Void, Never>] = []

    init(_ count: Int) { free = count }

    func take() async {
        if free > 0 {
            free -= 1
            return
        }
        await withCheckedContinuation { waiting.append($0) }
    }

    func give() {
        if waiting.isEmpty {
            free += 1
        } else {
            waiting.removeFirst().resume()
        }
    }
}
