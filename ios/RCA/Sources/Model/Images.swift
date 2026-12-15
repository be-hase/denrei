import CryptoKit
import Foundation
import RCAKit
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

    var sendable: Bool {
        switch state {
        case .ready, .uploaded: true
        case let .failed(reason): prepared != nil && !reason.isEmpty
        default: false
        }
    }

    fileprivate func set(_ state: State) { self.state = state }

    fileprivate func ready(_ image: PreparedImage) {
        prepared = image
        preview = UIImage(data: image.data)?.preparingThumbnail(of: CGSize(width: 160, height: 160))
        state = .ready
    }

    fileprivate func uploaded(_ attachment: Attachment) {
        self.attachment = attachment
        state = .uploaded
    }

    /// The Mac no longer takes the upload (used elsewhere, or expired): uploaded again next.
    fileprivate func forgetUpload() {
        attachment = nil
        if prepared != nil { state = .ready }
    }
}

/// The images of one instruction, up to `AttachmentTransfer.maxPerMessage`.
@MainActor
@Observable
final class ImageDraft {
    private(set) var chips: [ImageChip] = []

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
    /// Each can be sent: none is still preparing or can't be read.
    var sendable: Bool { !busy && chips.allSatisfy { $0.prepared != nil } }

    /// Prepares `data` (from Photos, the camera, the pasteboard) as the settings say.
    func add(_ data: Data) {
        guard remaining > 0 else { return }
        let chip = ImageChip()
        chips.append(chip)
        let longEdge = Settings.shared.imageLongEdge
        let format = Settings.shared.imageFormat
        Task {
            let result = await Task.detached(priority: .userInitiated) {
                Result { () throws(ImagePreparation.Failure) in
                    try ImagePreparation.prepare(data, longEdge: longEdge, format: format)
                }
            }.value
            switch result {
            case .success(let image): chip.ready(image)
            case .failure(let failure): chip.set(.failed(Self.describe(failure)))
            }
        }
    }

    func remove(_ chip: ImageChip) {
        chips.removeAll { $0.id == chip.id }
    }

    func clear() { chips = [] }

    /// Uploads those not uploaded yet, one at a time: their ids, in order. A chip that can't
    /// be uploaded says why, and this throws.
    func upload(to host: HostConnection) async throws -> [String] {
        var ids: [String] = []
        for chip in chips {
            if let attachment = chip.attachment {
                ids.append(attachment.id)
                continue
            }
            guard let image = chip.prepared else { throw ImageDraftError.notReady }
            let total = image.data.count
            chip.set(.uploading(0, of: total))
            do {
                let attachment = try await host.upload(image) { received in
                    Task { @MainActor in
                        if case .uploading = chip.state { chip.set(.uploading(received, of: total)) }
                    }
                }
                chip.uploaded(attachment)
                ids.append(attachment.id)
            } catch {
                chip.set(.failed(Self.describe(error)))
                throw error
            }
        }
        return ids
    }

    /// The Mac refused the instruction's attachments (one used elsewhere, or expired): each
    /// is uploaded again when it is sent again.
    func forgetUploads() {
        for chip in chips { chip.forgetUpload() }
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
            return String(describing: error)
        }
        let text: String = switch code {
        case "limit": String(localized: "The Mac holds no more unsent images from this device (12 images, 64 MB). Send or remove some first.")
        case "checksum": String(localized: "The image didn't arrive intact. Send again.")
        case "bad_image": String(localized: "The Mac couldn't read this image.")
        case "not_found": String(localized: "The Mac no longer has this upload. Send again to upload it anew.")
        case "incomplete": String(localized: "The upload didn't complete. Send again.")
        default: message ?? code
        }
        return text
    }
}

enum ImageDraftError: Error, CustomStringConvertible {
    case notReady
    var description: String { String(localized: "An image isn't ready to send.") }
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
        var attachment: Attachment
        do {
            attachment = try await AttachmentTransfer.upload(image.data, mime: image.mime, send: send, progress: progress)
        } catch AttachmentTransfer.Failure.refused(code: "not_found", _) {
            // It expired between attach.begin and the end: a new upload.
            attachment = try await AttachmentTransfer.upload(image.data, mime: image.mime, send: send, progress: progress)
        }
        await ImageCache.shared.store(image.data, for: attachment.id)
        return attachment
    }

    /// Attachment `id` whole, from the cache or the Mac (checked against its SHA-256).
    func image(_ id: String) async throws -> Data {
        if let data = await ImageCache.shared.data(for: id) { return data }
        let send: AttachmentTransfer.Send = { [weak self] op in
            guard let self else { throw ConnectionError.closed }
            return try await self.result(of: op)
        }
        let got = try await AttachmentTransfer.download(id, send: send)
        await ImageCache.shared.store(got.data, for: id)
        return got.data
    }

    /// Words for speech recognition about a session, or a launch candidate's directory.
    func vocabulary(_ source: Command.Op.VocabSource) async throws -> Vocabulary {
        Vocabulary(data: try await send(.vocabGet(source)).data)
    }
}

/// Full images by attachment id, on disk under Caches, the least recently used let go past
/// `limit` bytes.
actor ImageCache {
    static let shared = ImageCache()

    private let directory: URL
    private let limit: Int

    init(directory: URL? = nil, limit: Int = 200 * 1024 * 1024) {
        self.directory = directory
            ?? FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0].appendingPathComponent("attachments")
        self.limit = limit
        try? FileManager.default.createDirectory(at: self.directory, withIntermediateDirectories: true)
    }

    private func url(_ id: String) -> URL? {
        // Ids are 16 lowercase letters and digits: nothing else names a file here.
        guard !id.isEmpty, id.count <= 64, id.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber) }) else { return nil }
        return directory.appendingPathComponent(id)
    }

    func data(for id: String) -> Data? {
        guard let url = url(id), let data = try? Data(contentsOf: url) else { return nil }
        // Used: the newest.
        try? FileManager.default.setAttributes([.modificationDate: Date.now], ofItemAtPath: url.path)
        return data
    }

    func store(_ data: Data, for id: String) {
        guard let url = url(id) else { return }
        try? data.write(to: url, options: [.atomic, .completeFileProtection])
        trim()
    }

    private func trim() {
        let keys: [URLResourceKey] = [.fileSizeKey, .contentModificationDateKey]
        guard let files = try? FileManager.default.contentsOfDirectory(
            at: directory, includingPropertiesForKeys: keys)
        else { return }
        var entries = files.compactMap { url -> (URL, Int, Date)? in
            guard let v = try? url.resourceValues(forKeys: Set(keys)) else { return nil }
            return (url, v.fileSize ?? 0, v.contentModificationDate ?? .distantPast)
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
