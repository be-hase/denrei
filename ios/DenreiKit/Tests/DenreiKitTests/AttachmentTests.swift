import CoreGraphics
import Foundation
import ImageIO
import Testing
import UniformTypeIdentifiers

@testable import DenreiKit

/// A daemon's side of uploads and downloads, as docs/spec/05-protocol.md#attachments says.
private actor FakeStore {
    struct Upload {
        var mime: String
        var bytes: Int
        var sha: String
        var data = Data()
        var ended = false
    }

    var uploads: [String: Upload] = [:]
    var ops: [String] = []
    /// Bytes dropped from the next chunk the daemon gets (it says where it is).
    var loseNextChunk = false
    /// The first `attach.end` answers `incomplete`, as if bytes were lost.
    var incompleteOnce = false
    var refuseBegin: String?
    /// Served by `attach.get`.
    var stored: [String: Data] = [:]
    var corrupt = false
    /// `attach.end`s answered `busy` before one is checked.
    var busyEnds = 0
    /// The first `attach.end` answers `storage`: what the daemon had is gone.
    var storageOnce = false
    /// `attach.begin` answers this `received` instead.
    var beginAt: Int?

    func set(
        loseNextChunk: Bool = false, incompleteOnce: Bool = false, refuseBegin: String? = nil, corrupt: Bool = false,
        busyEnds: Int = 0, storageOnce: Bool = false, beginAt: Int? = nil
    ) {
        self.loseNextChunk = loseNextChunk
        self.incompleteOnce = incompleteOnce
        self.refuseBegin = refuseBegin
        self.corrupt = corrupt
        self.busyEnds = busyEnds
        self.storageOnce = storageOnce
        self.beginAt = beginAt
    }

    func handle(_ op: Command.Op) -> CommandResult {
        let json = try! JSONDecoder().decode([String: JSONValue].self, from: JSONEncoder().encode(Command(op)))
        guard case .string(let name)? = json["op"] else { return fail("bad_request") }
        ops.append(name)
        switch op {
        case let .attachBegin(mime, bytes, sha):
            if let code = refuseBegin { return fail(code) }
            if let at = beginAt { return ok(["attachment_id": .string("a000000000000009"), "received": .integer(Int64(at))]) }
            if let (id, u) = uploads.first(where: { $0.value.mime == mime && $0.value.bytes == bytes && $0.value.sha == sha }) {
                return ok(["attachment_id": .string(id), "received": .integer(Int64(u.data.count))])
            }
            let id = String(format: "a%015d", uploads.count)
            uploads[id] = Upload(mime: mime, bytes: bytes, sha: sha)
            return ok(["attachment_id": .string(id), "received": .integer(0)])
        case let .attachChunk(id, offset, data):
            guard var u = uploads[id] else { return fail("not_found") }
            if offset > u.data.count {
                return fail("bad_offset", ["received": .integer(Int64(u.data.count))])
            }
            var piece = data.subdata(in: (u.data.count - offset)..<data.count)
            if loseNextChunk {
                loseNextChunk = false
                piece = piece.prefix(piece.count / 2)
            }
            u.data.append(piece)
            uploads[id] = u
            return ok(["received": .integer(Int64(u.data.count))])
        case .attachEnd(let id):
            guard var u = uploads[id] else { return fail("not_found") }
            if busyEnds > 0 {
                busyEnds -= 1
                return fail("busy")
            }
            if storageOnce {
                storageOnce = false
                u.data = Data()
                uploads[id] = u
                return fail("storage")
            }
            if incompleteOnce {
                incompleteOnce = false
                u.data = u.data.prefix(u.data.count / 2)
                uploads[id] = u
                return fail("incomplete")
            }
            guard u.data.count == u.bytes else { return fail("incomplete") }
            guard AttachmentTransfer.sha256(u.data) == u.sha else {
                uploads[id] = nil
                return fail("checksum")
            }
            u.ended = true
            uploads[id] = u
            stored[id] = u.data
            return ok(["attachment": .object([
                "id": .string(id), "mime": .string(u.mime), "bytes": .integer(Int64(u.bytes)), "width": .integer(4),
                "height": .integer(3), "thumb": .string(Data("t".utf8).base64EncodedString()),
            ])])
        case let .attachGet(id, offset):
            guard let data = stored[id] else { return fail("not_found") }
            guard offset < data.count else { return fail("bad_offset") }
            let piece = data.subdata(in: offset..<min(offset + AttachmentTransfer.chunkSize, data.count))
            let sha = corrupt ? String(repeating: "0", count: 64) : AttachmentTransfer.sha256(data)
            return ok([
                "attachment_id": .string(id), "mime": .string("image/png"), "bytes": .integer(Int64(data.count)),
                "sha256": .string(sha), "offset": .integer(Int64(offset)), "data": .string(piece.base64EncodedString()),
            ])
        default:
            return fail("bad_request")
        }
    }

    private func ok(_ data: [String: JSONValue]) -> CommandResult {
        try! JSONDecoder().decode(CommandResult.self, from: JSONEncoder().encode(JSONValue.object([
            "t": .string("result"), "command_id": .string("c"), "ok": .bool(true), "data": .object(data),
        ])))
    }

    private func fail(_ code: String, _ data: [String: JSONValue]? = nil) -> CommandResult {
        var r: [String: JSONValue] = ["t": .string("result"), "command_id": .string("c"), "ok": .bool(false), "code": .string(code)]
        if let data { r["data"] = .object(data) }
        return try! JSONDecoder().decode(CommandResult.self, from: JSONEncoder().encode(JSONValue.object(r)))
    }
}

/// Thrown by a send that loses its connection after `after` commands.
private struct Dropped: Error {}

private final class Counter: @unchecked Sendable {
    private let lock = NSLock()
    private var n = 0
    func next() -> Int { lock.withLock { n += 1; return n } }
}

struct AttachmentTests {
    private static func bytes(_ n: Int) -> Data {
        Data((0..<n).map { UInt8(truncatingIfNeeded: $0 &* 31 &+ 7) })
    }

    @Test func anUploadGoesInChunksAndEnds() async throws {
        let store = FakeStore()
        let data = Self.bytes(AttachmentTransfer.chunkSize * 2 + 100)
        let seen = Counter()
        let attachment = try await AttachmentTransfer.upload(
            data, mime: "image/png", send: { await store.handle($0) }, progress: { _ in _ = seen.next() })
        #expect(attachment.id == "a000000000000000" && attachment.bytes == data.count && attachment.thumb == Data("t".utf8))
        #expect(await store.ops == ["attach.begin", "attach.chunk", "attach.chunk", "attach.chunk", "attach.end"])
        #expect(await store.stored[attachment.id] == data)
        #expect(seen.next() == 5, "progress after begin and each chunk")
    }

    @Test func aDroppedUploadResumesFromWhatTheMacHas() async throws {
        let store = FakeStore()
        let data = Self.bytes(AttachmentTransfer.chunkSize * 3)
        let calls = Counter()
        // The connection ends after the first chunk.
        await #expect(throws: Dropped.self) {
            _ = try await AttachmentTransfer.upload(data, mime: "image/jpeg", send: { op in
                if calls.next() > 2 { throw Dropped() }
                return await store.handle(op)
            })
        }
        let before = await store.ops.count
        let attachment = try await AttachmentTransfer.upload(data, mime: "image/jpeg", send: { await store.handle($0) })
        // attach.begin again: the same id, from the second chunk.
        #expect(Array(await store.ops.dropFirst(before)) == ["attach.begin", "attach.chunk", "attach.chunk", "attach.end"])
        let count = await store.uploads.count
        #expect(await store.stored[attachment.id] == data)
        #expect(count == 1)
        // Ended already: begin says all is there, and end gives the object again.
        _ = try await AttachmentTransfer.upload(data, mime: "image/jpeg", send: { await store.handle($0) })
        #expect(Array(await store.ops.suffix(2)) == ["attach.begin", "attach.end"])
    }

    @Test func theMacSaysWhereItIsAndWhatItLacks() async throws {
        let store = FakeStore()
        let data = Self.bytes(AttachmentTransfer.chunkSize * 2)
        // Half a chunk lost: the next chunk's offset is past what it has (bad_offset with
        // data.received), and the upload goes on from there.
        await store.set(loseNextChunk: true)
        let first = try await AttachmentTransfer.upload(data, mime: "image/png", send: { await store.handle($0) })
        #expect(await store.stored[first.id] == data)
        // attach.end finds it incomplete: resumed once with attach.begin.
        let other = Self.bytes(5000)
        await store.set(incompleteOnce: true)
        let second = try await AttachmentTransfer.upload(other, mime: "image/png", send: { await store.handle($0) })
        #expect(await store.stored[second.id] == other)
    }

    @Test func aBusyMacIsWaitedForAndLostBytesSentAgain() async throws {
        let store = FakeStore()
        let data = Self.bytes(AttachmentTransfer.chunkSize + 10)
        let pauses = Counter()
        await store.set(busyEnds: 2)
        let first = try await AttachmentTransfer.upload(
            data, mime: "image/png", send: { await store.handle($0) }, pause: { _ in _ = pauses.next() })
        #expect(await store.stored[first.id] == data)
        #expect(pauses.next() == 3, "a pause before each attach.end after busy")
        // Busy for too long: the upload stops, and is kept for later.
        let other = Self.bytes(10)
        await store.set(busyEnds: 100)
        await #expect(throws: AttachmentTransfer.Failure.refused(code: "busy", message: nil)) {
            _ = try await AttachmentTransfer.upload(other, mime: "image/png", send: { await store.handle($0) }, pause: { _ in })
        }
        // storage: received went back to 0, so all is sent again.
        let third = Self.bytes(AttachmentTransfer.chunkSize + 20)
        await store.set(storageOnce: true)
        let before = await store.ops.count
        let attachment = try await AttachmentTransfer.upload(third, mime: "image/png", send: { await store.handle($0) })
        #expect(await store.stored[attachment.id] == third)
        #expect(Array(await store.ops.dropFirst(before)) == [
            "attach.begin", "attach.chunk", "attach.chunk", "attach.end",
            "attach.begin", "attach.chunk", "attach.chunk", "attach.end",
        ])
    }

    @Test func offsetsOutsideTheFileAreRefused() async throws {
        let store = FakeStore()
        for at in [-1, 11] {
            await store.set(beginAt: at)
            await #expect(throws: AttachmentTransfer.Failure.badAnswer("attach.begin")) {
                _ = try await AttachmentTransfer.upload(Self.bytes(10), mime: "image/png", send: { await store.handle($0) })
            }
        }
    }

    @Test func aMacThatSaysTooMuchIsNotBelieved() async throws {
        let data = Self.bytes(AttachmentTransfer.chunkSize * 2)
        func upload(_ chunk: @escaping @Sendable (Int) -> CommandResult) async throws {
            _ = try await AttachmentTransfer.upload(data, mime: "image/png", send: { op in
                switch op {
                case .attachBegin: Self.result(["attachment_id": .string("a1"), "received": .integer(0)])
                case let .attachChunk(_, offset, _): chunk(offset)
                default: Self.result(nil, code: "bad_request")
                }
            })
        }
        // bad_offset must say less than the offset sent.
        await #expect(throws: AttachmentTransfer.Failure.badAnswer("attach.chunk")) {
            try await upload { offset in Self.result(["received": .integer(Int64(offset + 1))], code: "bad_offset") }
        }
        // An ok chunk that doesn't move on, or goes past the file.
        await #expect(throws: AttachmentTransfer.Failure.badAnswer("attach.chunk")) {
            try await upload { offset in Self.result(["received": .integer(Int64(offset))]) }
        }
        await #expect(throws: AttachmentTransfer.Failure.badAnswer("attach.chunk")) {
            try await upload { _ in Self.result(["received": .integer(Int64(data.count + 1))]) }
        }
        // More than was sent is asked again with attach.begin, a few times at most.
        let claims = Counter()
        await #expect(throws: AttachmentTransfer.Failure.badAnswer("attach.chunk")) {
            try await upload { _ in
                _ = claims.next()
                return Self.result(["received": .integer(Int64(data.count))])
            }
        }
        #expect(claims.next() == 4)
        // Sent back again and again: a few times at most.
        let calls = Counter()
        await #expect(throws: AttachmentTransfer.Failure.badAnswer("attach.chunk")) {
            try await upload { offset in
                _ = calls.next()
                return offset == 0
                    ? Self.result(["received": .integer(Int64(AttachmentTransfer.chunkSize))])
                    : Self.result(["received": .integer(0)], code: "bad_offset")
            }
        }
        #expect(calls.next() == 11)
    }

    private static func result(_ data: [String: JSONValue]?, code: String? = nil) -> CommandResult {
        var r: [String: JSONValue] = ["t": .string("result"), "command_id": .string("c"), "ok": .bool(code == nil)]
        if let code { r["code"] = .string(code) }
        if let data { r["data"] = .object(data) }
        return try! JSONDecoder().decode(CommandResult.self, from: JSONEncoder().encode(JSONValue.object(r)))
    }

    @Test func refusalsStopTheUpload() async throws {
        let store = FakeStore()
        await store.set(refuseBegin: "limit")
        await #expect(throws: AttachmentTransfer.Failure.refused(code: "limit", message: nil)) {
            _ = try await AttachmentTransfer.upload(Self.bytes(10), mime: "image/png", send: { await store.handle($0) })
        }
    }

    @Test func aDownloadIsCheckedWhole() async throws {
        let store = FakeStore()
        let data = Self.bytes(AttachmentTransfer.chunkSize + 9)
        let attachment = try await AttachmentTransfer.upload(data, mime: "image/png", send: { await store.handle($0) })
        let got = try await AttachmentTransfer.download(attachment.id, send: { await store.handle($0) })
        #expect(got.data == data && got.mime == "image/png")
        await store.set(corrupt: true)
        await #expect(throws: AttachmentTransfer.Failure.checksum) {
            _ = try await AttachmentTransfer.download(attachment.id, send: { await store.handle($0) })
        }
        await #expect(throws: AttachmentTransfer.Failure.refused(code: "not_found", message: nil)) {
            _ = try await AttachmentTransfer.download("nope", send: { await store.handle($0) })
        }
    }

    @Test func commandsAndEventsReadAsTheProtocolSays() throws {
        func json(_ op: Command.Op) throws -> [String: JSONValue] {
            try JSONDecoder().decode([String: JSONValue].self, from: JSONEncoder().encode(Command(op)))
        }
        let begin = try json(.attachBegin(mime: "image/png", bytes: 3, sha256: "ab"))
        #expect(begin["op"] == .string("attach.begin") && begin["bytes"] == .integer(3) && begin["sha256"] == .string("ab"))
        let chunk = try json(.attachChunk(id: "x", offset: 7, data: Data([1, 2, 3])))
        #expect(chunk["attachment_id"] == .string("x") && chunk["offset"] == .integer(7) && chunk["data"] == .string("AQID"))
        #expect(try json(.attachGet(id: "x"))["offset"] == nil)
        #expect(try json(.vocabGet(.path("/w/r")))["path"] == .string("/w/r"))
        #expect(try json(.vocabGet(.session("claude:s")))["s"] == .string("claude:s"))
        let prompt = try json(.promptSend(session: "s", text: "", attachments: ["x", "y"]))
        #expect(prompt["attachments"] == .array([.string("x"), .string("y")]) && prompt["text"] == .string(""))
        let start = try json(.launchStart(agent: .claude, path: "/w", attachments: ["x"]))
        #expect(start["attachments"] == .array([.string("x")]))

        // Images go only over a channel: never in the outbox, never sealed.
        #expect(Command.Op.promptSend(session: "s", text: "t", attachments: ["x"]).channelOnly)
        #expect(!Command.Op.promptSend(session: "s", text: "t").channelOnly)
        #expect(Command.Op.attachChunk(id: "x", offset: 0, data: Data()).channelOnly)
        #expect(Command.channelOnly(prompt) && Command.channelOnly(begin))
        let discard = try json(.attachDiscard(id: "x"))
        #expect(discard["op"] == .string("attach.discard") && discard["attachment_id"] == .string("x"))
        #expect(Command.Op.attachDiscard(id: "x").channelOnly && Command.channelOnly(discard))
        #expect(!Command.channelOnly(try json(.promptSend(session: "s", text: "t"))))
        #expect(throws: OutboxEntry.ChannelOnly.self) {
            _ = try OutboxEntry(command: Command(.promptSend(session: "s", text: "", attachments: ["x"])),
                                host: "h", session: "s", summary: "")
        }

        let user = try JSONDecoder().decode(ServerMessage.self, from: Data(#"""
            {"t":"event","s":"claude:s","seq":1,"at":1,"kind":"message.user","origin":"device","text":"",
             "attachments":[{"id":"a1","mime":"image/jpeg","bytes":10,"width":4,"height":3,"thumb":"dA=="},{"mime":"x"}]}
            """#.utf8))
        guard case .event(let e) = user, case let .messageUser(_, _, _, text, attachments) = e.body else {
            Issue.record("message.user"); return
        }
        #expect(text.isEmpty && attachments == [Attachment(id: "a1", mime: "image/jpeg", bytes: 10, width: 4, height: 3,
                                                            thumb: Data("t".utf8))])
        let tool = try JSONDecoder().decode(ServerMessage.self, from: Data(#"""
            {"t":"event","s":"claude:s","seq":2,"at":1,"kind":"tool.finished","ok":true,
             "image":{"id":"a2","mime":"image/png","bytes":5,"width":1,"height":1}}
            """#.utf8))
        guard case .event(let t) = tool, case let .toolFinished(_, _, _, image) = t.body else {
            Issue.record("tool.finished"); return
        }
        #expect(image?.id == "a2" && image?.thumb == nil)

        let vocab = Vocabulary(data: .object([
            "terms": .array([.string("main"), .string(""), .integer(3), .string("HostConnection")]), "partial": .bool(true),
        ]))
        #expect(vocab == Vocabulary(terms: ["main", "HostConnection"], partial: true))
        #expect(Vocabulary(data: nil).terms.isEmpty)
    }

    // MARK: Preparing images

    /// An image `w`×`h`, noisy (so JPEG is smaller than PNG) or flat, with `alpha` in its
    /// top-left pixel.
    private static func image(_ w: Int, _ h: Int, noisy: Bool = true, alpha: UInt8 = 255) -> CGImage {
        var pixels = [UInt8](repeating: 0, count: w * h * 4)
        var seed: UInt32 = 1
        for i in stride(from: 0, to: pixels.count, by: 4) {
            seed = seed &* 1_664_525 &+ 1_013_904_223
            pixels[i] = noisy ? UInt8(truncatingIfNeeded: seed >> 24) : 200
            pixels[i + 1] = noisy ? UInt8(truncatingIfNeeded: seed >> 16) : 100
            pixels[i + 2] = noisy ? UInt8(truncatingIfNeeded: seed >> 8) : 50
            pixels[i + 3] = 255
        }
        pixels[3] = alpha
        if alpha != 255 { pixels[0] = 0; pixels[1] = 0; pixels[2] = 0 }
        let context = CGContext(
            data: &pixels, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
            space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
        return context.makeImage()!
    }

    private static func encode(_ image: CGImage, _ type: UTType, _ props: [CFString: Any] = [:]) -> Data {
        let out = NSMutableData()
        let d = CGImageDestinationCreateWithData(out, type.identifier as CFString, 1, nil)!
        CGImageDestinationAddImage(d, image, props as CFDictionary)
        #expect(CGImageDestinationFinalize(d))
        return out as Data
    }

    private static func properties(_ data: Data) -> [CFString: Any] {
        let source = CGImageSourceCreateWithData(data as CFData, nil)!
        return CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as! [CFString: Any]
    }

    @Test func aPhotoIsDownscaledOrientedAndLosesItsLocation() throws {
        // Taken sideways (orientation 6: rotate 90° clockwise to show), with a location.
        let photo = Self.encode(Self.image(400, 300), .jpeg, [
            kCGImagePropertyOrientation: 6,
            kCGImagePropertyGPSDictionary: [kCGImagePropertyGPSLatitude: 35.0, kCGImagePropertyGPSLongitude: 139.0],
        ])
        #expect(Self.properties(photo)[kCGImagePropertyGPSDictionary] != nil)
        let prepared = try ImagePreparation.prepare(photo, longEdge: 200)
        #expect(prepared.mime == "image/jpeg")
        #expect(prepared.width == 150 && prepared.height == 200, "oriented as shown, long edge 200")
        let props = Self.properties(prepared.data)
        #expect(props[kCGImagePropertyGPSDictionary] == nil)
        #expect((props[kCGImagePropertyOrientation] as? Int ?? 1) == 1)
        // Never scaled up.
        let small = try ImagePreparation.prepare(photo, longEdge: 2048)
        #expect(small.width == 300 && small.height == 400)
        // From a file, as the share extension reads one: the same.
        let file = FileManager.default.temporaryDirectory.appending(path: "denrei-photo-\(UUID().uuidString).jpg")
        try photo.write(to: file)
        defer { try? FileManager.default.removeItem(at: file) }
        #expect(try ImagePreparation.prepare(contentsOf: file, longEdge: 200) == prepared)
        let missing = FileManager.default.temporaryDirectory.appending(path: "denrei-none-\(UUID().uuidString)")
        #expect(throws: ImagePreparation.Failure.unreadable) { try ImagePreparation.prepare(contentsOf: missing) }
    }

    @Test func pngIsKeptForTransparencyAndScreenshotsGoAsTheSmaller() throws {
        let transparent = Self.encode(Self.image(64, 64, alpha: 0), .png)
        #expect(try ImagePreparation.prepare(transparent).mime == "image/png")
        // A photo-like PNG without transparency: JPEG is smaller.
        let noisy = Self.encode(Self.image(256, 256), .png)
        #expect(try ImagePreparation.prepare(noisy).mime == "image/jpeg")
        // A flat drawing: PNG is smaller, so it stays PNG.
        let flat = Self.encode(Self.image(256, 256, noisy: false), .png)
        #expect(try ImagePreparation.prepare(flat).mime == "image/png")
        // The setting decides when it isn't automatic.
        #expect(try ImagePreparation.prepare(flat, format: .jpeg).mime == "image/jpeg")
        #expect(try ImagePreparation.prepare(transparent, format: .jpeg).mime == "image/jpeg")
        #expect(try ImagePreparation.prepare(noisy, format: .png).mime == "image/png")
    }

    @Test func transparencyIsFoundInAnyStrip() {
        // Checked a strip of rows at a time: one pixel in the last strip is enough.
        func image(transparentAt pixel: Int?, w: Int = 9, h: Int = 700) -> CGImage {
            var pixels = [UInt8](repeating: 255, count: w * h * 4)
            if let pixel { pixels[pixel * 4 ..< pixel * 4 + 4] = [0, 0, 0, 0] }
            let context = CGContext(
                data: &pixels, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
                space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
            return context.makeImage()!
        }
        #expect(!ImagePreparation.hasTransparency(image(transparentAt: nil)))
        #expect(ImagePreparation.hasTransparency(image(transparentAt: 0)))
        #expect(ImagePreparation.hasTransparency(image(transparentAt: 9 * 700 - 1)))
        #expect(ImagePreparation.hasTransparency(image(transparentAt: 9 * 256 + 4)))
        #expect(!ImagePreparation.hasTransparency(image(transparentAt: nil, w: 3, h: 1)))
        #expect(ImagePreparation.hasTransparency(image(transparentAt: 2, w: 3, h: 1)))
    }

    @Test func heicIsConvertedAndOtherDataRefused() throws {
        if let heic = try? Self.encodeIfSupported(Self.image(64, 48), .heic) {
            let prepared = try ImagePreparation.prepare(heic)
            #expect(prepared.mime == "image/jpeg" && prepared.width == 64)
        }
        #expect(throws: ImagePreparation.Failure.unreadable) { try ImagePreparation.prepare(Data("not an image".utf8)) }
    }

    private static func encodeIfSupported(_ image: CGImage, _ type: UTType) throws -> Data {
        let out = NSMutableData()
        guard let d = CGImageDestinationCreateWithData(out, type.identifier as CFString, 1, nil) else { throw Dropped() }
        CGImageDestinationAddImage(d, image, nil)
        guard CGImageDestinationFinalize(d) else { throw Dropped() }
        return out as Data
    }
}
