import AVFoundation
import CoreGraphics
import DenreiKit
import Foundation
import ImageIO
import Testing
import UniformTypeIdentifiers
@testable import Denrei

/// Uploads a daemon keeps for `LoopbackDaemon`'s answers.
nonisolated private final class Uploads: @unchecked Sendable {
    private let lock = NSLock()
    private var received: [String: Int] = [:]
    private var bytes: [String: Int] = [:]
    /// Uploads not used yet, by SHA-256: `attach.begin` resumes them.
    private var unused: [String: String] = [:]

    func answer(_ message: [String: JSONValue]) -> [String: JSONValue]? {
        lock.withLock {
            switch message["op"] {
            case .string("attach.begin"):
                guard case .integer(let n)? = message["bytes"], case .string(let sha)? = message["sha256"]
                else { return ["ok": .bool(false), "code": .string("bad_request")] }
                if let id = unused[sha] {
                    return ["data": .object(["attachment_id": .string(id), "received": .integer(Int64(received[id] ?? 0))])]
                }
                let id = String(format: "img%013d", bytes.count)
                bytes[id] = Int(n)
                received[id] = 0
                unused[sha] = id
                return ["data": .object(["attachment_id": .string(id), "received": .integer(0)])]
            case .string("attach.chunk"):
                guard case .string(let id)? = message["attachment_id"], case .string(let b64)? = message["data"],
                      let data = Data(base64Encoded: b64)
                else { return ["ok": .bool(false), "code": .string("bad_request")] }
                received[id, default: 0] += data.count
                return ["data": .object(["received": .integer(Int64(received[id] ?? 0))])]
            case .string("attach.end"):
                guard case .string(let id)? = message["attachment_id"] else { return nil }
                return ["data": .object(["attachment": .object([
                    "id": .string(id), "mime": .string("image/jpeg"), "bytes": .integer(Int64(bytes[id] ?? 0)),
                    "width": .integer(8), "height": .integer(8),
                ])])]
            case .string("prompt.send"):
                // Used (here or, refused, elsewhere): no longer resumed.
                if case .array(let ids)? = message["attachments"] {
                    unused = unused.filter { !ids.contains(.string($0.value)) }
                }
                return message["text"] == .string("used") ? ["ok": .bool(false), "code": .string("bad_attachment")] : nil
            default:
                return nil
            }
        }
    }
}

@MainActor
struct ImagesTests {
    func connected(_ hosts: FakeHosts, _ daemon: LoopbackDaemon) {
        hosts.reach(daemon)
    }

    /// A small PNG photo-like image.
    static func png() -> Data {
        let w = 40, h = 30
        var pixels = [UInt8](repeating: 0, count: w * h * 4)
        for i in stride(from: 0, to: pixels.count, by: 4) {
            pixels[i] = UInt8(truncatingIfNeeded: i * 7)
            pixels[i + 1] = UInt8(truncatingIfNeeded: i * 13)
            pixels[i + 2] = UInt8(truncatingIfNeeded: i * 3)
            pixels[i + 3] = 255
        }
        let context = CGContext(
            data: &pixels, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
            space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
        let out = NSMutableData()
        let d = CGImageDestinationCreateWithData(out, UTType.png.identifier as CFString, 1, nil)!
        CGImageDestinationAddImage(d, context.makeImage()!, nil)
        CGImageDestinationFinalize(d)
        return out as Data
    }

    @Test func imagesAreUploadedThenSentWithTheInstruction() async throws {
        let hosts = FakeHosts()
        let welcome = Data(#"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","version":"1"}}"#.utf8)
        let uploads = Uploads()
        let daemon = try await LoopbackDaemon(
            hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome, answering: true,
            answer: { uploads.answer($0) })
        connected(hosts, daemon)
        let host = hosts.connection
        host.start()
        defer { host.stop() }
        #expect(await eventually { host.state == .online })

        let draft = ImageDraft()
        draft.add(Self.png())
        draft.add(Data("not an image".utf8))
        #expect(await eventually { !draft.busy })
        #expect(!draft.sendable, "one can't be read")
        if case .failed? = draft.chips.last?.state {} else { Issue.record("an unreadable image says so") }
        draft.remove(try #require(draft.chips.last))
        #expect(draft.sendable && draft.remaining == 5)

        let ids = try await draft.upload(to: host).ids
        #expect(ids == ["img0000000000000"])
        #expect(daemon.commands(on: 0, op: "attach.begin").count == 1)
        #expect(daemon.commands(on: 0, op: "attach.end").count == 1)
        // Uploaded already: not again.
        #expect(try await draft.upload(to: host).ids == ids)
        #expect(daemon.commands(on: 0, op: "attach.begin").count == 1)
        // This device shows its own copy: no attach.get.
        let copy = try await host.image(ids[0])
        #expect(copy == draft.chips.first?.prepared?.data)
        #expect(daemon.commands(on: 0, op: "attach.get").isEmpty)

        // Refused as used elsewhere: uploaded anew next time.
        await #expect(throws: HostConnection.CommandFailed.self) {
            try await host.send(.promptSend(session: "claude:s", text: "used", attachments: ids))
        }
        draft.forgetUploads()
        #expect(try await draft.upload(to: host).ids == ["img0000000000001"])
        // The instruction with images went only over the channel.
        let sent = try await host.send(.promptSend(session: "claude:s", text: "", attachments: ["img0000000000001"]))
        #expect(sent.ok)
        #expect(daemon.commands(on: 0, op: "prompt.send").last?["attachments"] == .array([.string("img0000000000001")]))

        // The same image twice is one upload, sent once.
        draft.clear()
        draft.add(Self.png())
        draft.add(Self.png())
        #expect(await eventually { !draft.busy })
        let twice = try await draft.upload(to: host)
        #expect(twice.ids == ["img0000000000002"] && draft.chips.count == 2)
        // One added while sending stays for the next instruction.
        let later = draft.reserve()
        draft.clear(twice.own)
        #expect(draft.chips.map(\.id) == [later.id] && !draft.sendable)
        // One that can't be loaded (from Photos, the camera) can't be sent.
        draft.prepare(into: later) { nil }
        #expect(await eventually { !draft.busy })
        #expect(!draft.sendable)
        draft.remove(later)

        // An unanswered request's uploads come back by id, and go as they are.
        draft.keep(["img0000000000002"], from: host.host.id)
        #expect(draft.sendable)
        let begun = daemon.commands(on: 0, op: "attach.begin").count
        #expect(try await draft.upload(to: host).ids == ["img0000000000002"])
        #expect(daemon.commands(on: 0, op: "attach.begin").count == begun)
        #expect(await eventually { draft.chips.first?.preview != nil }, "the cached copy shows")
        // No longer taken by the Mac: uploaded again from the cached copy.
        await #expect(throws: HostConnection.CommandFailed.self) {
            try await host.send(.promptSend(session: "claude:s", text: "used", attachments: ["img0000000000002"]))
        }
        draft.forgetUploads()
        #expect(draft.sendable)
        let anew = try await draft.upload(to: host).ids
        #expect(anew == ["img0000000000003"])
        #expect(daemon.commands(on: 0, op: "attach.begin").count == begun + 1)
        // Not in the cache either: it has to be added again.
        draft.clear()
        draft.keep(["img9999999999999"], from: host.host.id)
        draft.forgetUploads()
        #expect(!draft.sendable)
    }

    @Test func theTimelineShowsImagesAndKeepsTheLatestLiveReply() throws {
        let model = try SessionModel.told(SessionModelTests().summary(lastSeq: 0))
        func event(_ seq: Int64, _ fields: String) -> String { SessionModelTests().event(seq, at: 1, fields) }
        model.apply(event(1, #""kind":"message.user","origin":"device","text":"","attachments":[{"id":"a1","mime":"image/png","bytes":3,"width":2,"height":1}]"#), live: false)
        guard case let .user(text, _, attachments)? = model.items.last?.kind else {
            Issue.record("message.user"); return
        }
        #expect(text.isEmpty && attachments.map(\.id) == ["a1"])
        // Only a live final reply is read aloud.
        model.apply(event(2, #""kind":"message.assistant","final":true,"markdown":"old""#), live: false)
        #expect(model.latestReply == nil)
        model.apply(event(3, #""kind":"tool.started","tool_use_id":"t1","name":"Read","summary":"shot.png","input":{}"#), live: true)
        model.apply(event(4, #""kind":"tool.finished","tool_use_id":"t1","ok":true,"image":{"id":"a2","mime":"image/jpeg","bytes":9,"width":4,"height":4}"#), live: true)
        guard case .tool(let tool)? = model.items.last?.kind else { Issue.record("tool"); return }
        #expect(tool.image?.id == "a2" && tool.ok == true)
        model.apply(event(5, #""kind":"message.assistant","final":false,"markdown":"thinking""#), live: true)
        #expect(model.latestReply == nil)
        model.apply(event(6, #""kind":"message.assistant","final":true,"markdown":"done""#), live: true)
        #expect(model.latestReply == SessionModel.Reply(id: "6", markdown: "done"))
    }

    @Test func aLaunchKeepsItsImages() throws {
        let request = LaunchRequest(
            agent: .claude, candidate: LaunchCandidate(name: "r", path: "/w/r", lastUsed: 0, git: true), worktree: false,
            prompt: "", attachments: ["a1", "a2"])
        let read = try JSONDecoder().decode(LaunchRequest.self, from: JSONEncoder().encode(request.inJSON))
        #expect(read == request)
        guard case let .launchStart(_, _, _, prompt, attachments, _, _, _, _, _) = HostConnection.command(request) else {
            Issue.record("launch.start"); return
        }
        #expect(prompt == nil && attachments == ["a1", "a2"])
    }

    @Test func theCacheKeepsTheLatestWithinItsBound() async throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("denrei-cache-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: dir) }
        let cache = ImageCache(directory: dir, limit: 25)
        let mac = try KeyID(bytes: Data(repeating: 1, count: 16))
        let other = try KeyID(bytes: Data(repeating: 2, count: 16))
        await cache.store(Data(repeating: 1, count: 10), for: "a", host: mac)
        try await Task.sleep(for: .milliseconds(20))
        await cache.store(Data(repeating: 2, count: 10), for: "b", host: mac)
        try await Task.sleep(for: .milliseconds(20))
        // "a" used: newer than "b".
        #expect(await cache.data(for: "a", host: mac) != nil)
        // An id names an image on its own Mac only.
        #expect(await cache.data(for: "a", host: other) == nil)
        try await Task.sleep(for: .milliseconds(20))
        await cache.store(Data(repeating: 3, count: 10), for: "c", host: other)
        #expect(await cache.data(for: "b", host: mac) == nil)
        let a = await cache.data(for: "a", host: mac), c = await cache.data(for: "c", host: other)
        #expect(a != nil && c != nil)
        // Only ids name files.
        await cache.store(Data([1]), for: "../x", host: mac)
        #expect(await cache.data(for: "../x", host: mac) == nil)
        // A forgotten host's images go, and a transfer begun before stores nothing.
        let before = await cache.epoch(other)
        await cache.forget(host: other)
        #expect(await cache.data(for: "c", host: other) == nil)
        await cache.store(Data([1]), for: "d", host: other, epoch: before)
        #expect(await cache.data(for: "d", host: other) == nil)
        await cache.store(Data([1]), for: "d", host: other, epoch: await cache.epoch(other))
        #expect(await cache.data(for: "d", host: other) != nil)
        #expect(await cache.data(for: "a", host: mac) != nil)
    }

    @Test func theCacheLetsGoOfWhatIsGivenUpOrLongUnused() async throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("denrei-cache-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: dir) }
        let mac = try KeyID(bytes: Data(repeating: 1, count: 16))
        let other = try KeyID(bytes: Data(repeating: 2, count: 16))
        let cache = ImageCache(directory: dir, limit: 1000, maxAge: 3600)
        await cache.store(Data([1]), for: "a", host: mac)
        await cache.store(Data([2]), for: "a", host: other)
        await cache.evict("a", host: mac)
        #expect(await cache.data(for: "a", host: mac) == nil)
        #expect(await cache.data(for: "a", host: other) != nil, "each Mac's own")
        // Unused for longer than its age: gone at the next store, or the next start.
        await cache.store(Data([3]), for: "old", host: mac)
        let file = dir.appendingPathComponent(String(repeating: "01", count: 16)).appendingPathComponent("old")
        try FileManager.default.setAttributes([.modificationDate: Date.now.addingTimeInterval(-7200)], ofItemAtPath: file.path)
        await cache.store(Data([4]), for: "new", host: mac)
        #expect(await cache.data(for: "old", host: mac) == nil)
        #expect(await cache.data(for: "new", host: mac) != nil)
        try FileManager.default.setAttributes([.modificationDate: Date.now.addingTimeInterval(-7200)], ofItemAtPath: file.deletingLastPathComponent().appendingPathComponent("new").path)
        let started = ImageCache(directory: dir, limit: 1000, maxAge: 3600)
        #expect(await started.data(for: "new", host: mac) == nil)
        #expect(await started.data(for: "a", host: other) != nil)
    }

    /// Two seconds of video, upright.
    nonisolated static func video(_ width: Int = 900, _ height: Int = 1600) async throws -> URL {
        let file = FileManager.default.temporaryDirectory.appending(path: "test-\(UUID().uuidString).mov")
        let writer = try AVAssetWriter(outputURL: file, fileType: .mov)
        let place = AVMutableMetadataItem()
        place.identifier = .quickTimeMetadataLocationISO6709
        place.value = "+35.0000+139.0000/" as NSString
        place.dataType = kCMMetadataBaseDataType_UTF8 as String
        writer.metadata = [place]
        let input = AVAssetWriterInput(mediaType: .video, outputSettings: [
            AVVideoCodecKey: AVVideoCodecType.h264, AVVideoWidthKey: width, AVVideoHeightKey: height,
        ])
        let frames = AVAssetWriterInputPixelBufferAdaptor(assetWriterInput: input, sourcePixelBufferAttributes: nil)
        writer.add(input)
        try #require(writer.startWriting())
        writer.startSession(atSourceTime: .zero)
        for n in 0..<21 {
            var made: CVPixelBuffer?
            CVPixelBufferCreate(nil, width, height, kCVPixelFormatType_32BGRA, nil, &made)
            let buffer = try #require(made)
            CVPixelBufferLockBaseAddress(buffer, [])
            memset(CVPixelBufferGetBaseAddress(buffer)!, Int32(n * 10), CVPixelBufferGetDataSize(buffer))
            CVPixelBufferUnlockBaseAddress(buffer, [])
            while !input.isReadyForMoreMediaData { try await Task.sleep(for: .milliseconds(2)) }
            frames.append(buffer, withPresentationTime: CMTime(value: CMTimeValue(n), timescale: 10))
        }
        input.markAsFinished()
        await writer.finishWriting()
        try #require(writer.status == .completed)
        return file
    }

    @Test func aVideoIsMadeSmallerAndLosesItsPlace() async throws {
        let file = try await Self.video()
        defer { try? FileManager.default.removeItem(at: file) }
        #expect(try await !AVURLAsset(url: file).load(.metadata).isEmpty)
        let made = try await VideoPreparation.prepare(file, limit: 50_000_000)
        #expect(made.mime == "video/mp4" && made.seconds == 2)
        #expect(made.height == 1280 && made.width == 720)
        // Kept without a name that says what it is, it is still read.
        let kept = FileManager.default.temporaryDirectory.appending(path: "kept\(UUID().uuidString)")
        try made.data.write(to: kept)
        defer { try? FileManager.default.removeItem(at: kept) }
        let look = try #require(await VideoPreparation.look(kept))
        #expect(look.width == 720 && look.height == 1280 && look.seconds == 2)
        #expect(await VideoPreparation.still(kept, edge: 100)?.height == 100)
        let asset = VideoPreparation.asset(kept)
        #expect(try await asset.load(.metadata).allSatisfy { $0.identifier != .quickTimeMetadataLocationISO6709 })

        await #expect(throws: VideoPreparation.Failure.tooLarge) { try await VideoPreparation.prepare(file, limit: 1000) }
        try Data("words".utf8).write(to: kept)
        await #expect(throws: VideoPreparation.Failure.unreadable) { try await VideoPreparation.prepare(kept, limit: 1000) }
    }

    private func until(_ what: () -> Bool) async throws {
        for _ in 0..<400 {
            if what() { return }
            try await Task.sleep(for: .milliseconds(50))
        }
        Issue.record("it took too long")
    }

    @Test func anInstructionTakesOneVideo() async throws {
        let draft = ImageDraft()
        for _ in 0..<2 {
            let file = try await Self.video(320, 180)
            draft.prepareVideo(into: draft.reserve(), limit: 50_000_000) { file }
        }
        #expect(draft.busy && draft.hasVideo)
        try await until { !draft.busy }
        #expect(draft.chips.map(\.seconds) == [2, 2])
        #expect(draft.chips.allSatisfy { $0.preview != nil })
        #expect(draft.tooManyVideos && !draft.sendable)
        draft.remove(draft.chips[0])
        #expect(draft.sendable)
        // One that can't be read says so.
        let chip = draft.reserve()
        draft.prepareVideo(into: chip, limit: 50_000_000) { nil }
        try await until { !draft.busy }
        guard case .failed = chip.state else { Issue.record("\(chip.state)"); return }
        #expect(!draft.sendable)
    }

    @Test func slotsLetSoManyAtATime() async {
        let slots = Slots(2)
        let held = Counter()
        await withTaskGroup(of: Void.self) { group in
            for _ in 0..<6 {
                group.addTask {
                    await slots.take()
                    await held.change(+1)
                    try? await Task.sleep(for: .milliseconds(20))
                    await held.change(-1)
                    await slots.give()
                }
            }
        }
        #expect(await held.most == 2)
        #expect(await held.now == 0)
    }

    @Test func anUploadGivenUpIsDiscardedOnTheMac() async throws {
        let hosts = FakeHosts()
        let welcome = Data(#"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","version":"1"}}"#.utf8)
        let uploads = Uploads()
        let daemon = try await LoopbackDaemon(
            hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome, answering: true,
            answer: { uploads.answer($0) })
        connected(hosts, daemon)
        let host = hosts.connection
        host.start()
        defer { host.stop() }
        #expect(await eventually { host.state == .online })

        let draft = ImageDraft()
        draft.add(Self.png())
        #expect(await eventually { !draft.busy })
        let id = try #require(try await draft.upload(to: host).ids.first)
        #expect(await ImageCache.shared.data(for: id, host: host.host.id) != nil)
        // Kept from an unanswered request: not discarded, as that request may still be run.
        let kept = ImageDraft()
        kept.keep([id], from: host.host.id)
        _ = try await kept.upload(to: host)
        kept.clear()
        try await Task.sleep(for: .milliseconds(100))
        #expect(daemon.commands(on: 0, op: "attach.discard").isEmpty)
        // This draft's own upload, removed: discarded there, and its copy here goes.
        let own = id
        draft.remove(try #require(draft.chips.first))
        #expect(await eventually { daemon.commands(on: 0, op: "attach.discard").count == 1 })
        #expect(daemon.commands(on: 0, op: "attach.discard").first?["attachment_id"] == .string(own))
        var cached = true
        for _ in 0..<100 where cached {
            cached = await ImageCache.shared.data(for: own, host: host.host.id) != nil
            if cached { try await Task.sleep(for: .milliseconds(20)) }
        }
        #expect(!cached)
        // An upload another draft holds (kept from the same request) isn't discarded.
        let third = ImageDraft()
        third.add(Self.png())
        #expect(await eventually { !third.busy })
        let shared = try #require(try await third.upload(to: host).ids.first)
        let holder = ImageDraft()
        holder.keep([shared], from: host.host.id)
        third.remove(try #require(third.chips.first))
        try await Task.sleep(for: .milliseconds(100))
        #expect(daemon.commands(on: 0, op: "attach.discard").count == 1)
        #expect(holder.chips.first?.uploadedID == shared)
    }
}

/// How many hold something at once, and the most that did.
private actor Counter {
    private(set) var now = 0
    private(set) var most = 0
    func change(_ by: Int) {
        now += by
        most = max(most, now)
    }
}
