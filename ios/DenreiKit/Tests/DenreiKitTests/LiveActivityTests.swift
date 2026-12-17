import CryptoKit
import Foundation
import Testing

@testable import DenreiKit

@Suite struct LiveActivityTests {
    let device = SoftwareDeviceKeys()
    let hostSign = P256.Signing.PrivateKey()
    let hostBox = P256.KeyAgreement.PrivateKey()
    let now: Int64 = 1_765_700_000

    var host: PairedHost { PairedHost(key: hostSign.publicKey, name: "mac", boxKey: hostBox.publicKey, discoveryKey: nil, enrollment: 1_765_600_000_000) }

    @Test func theContentReadsAsTheDaemonPushesIt() throws {
        let json = #"{"v":1,"agent":"claude","label":"Session 1","state":"running","since":1765700040,"started":1765700000,"gen":12,"dir":"my-repo","tool":"Bash","later":true}"#
        let c = try JSONDecoder().decode(LiveActivityContent.self, from: Data(json.utf8))
        #expect(c.state == .running && c.gen == 12 && c.tool == "Bash" && c.stoppable)
        let needs = try JSONDecoder().decode(
            LiveActivityContent.self, from: Data(#"{"v":1,"agent":"codex","state":"needs_you","since":5,"gen":3}"#.utf8))
        #expect(needs.label == nil && needs.stoppable)
        let odd = try JSONDecoder().decode(
            LiveActivityContent.self, from: Data(#"{"v":1,"agent":"codex","state":"thinking","since":5}"#.utf8))
        #expect(odd.state == .idle && !odd.stoppable)

        // Made here: only what the state allows, and short.
        let idle = LiveActivityContent(
            agent: "claude", label: String(repeating: "x", count: 60), state: .idle, since: 9, started: 1, gen: 2,
            dir: "d", tool: "Bash")
        #expect(idle.started == nil && idle.gen == nil && idle.tool == nil && idle.label?.count == 40)
        let object = try JSONSerialization.jsonObject(with: JSONEncoder().encode(idle)) as? [String: Any]
        #expect(object?["since"] as? Int == 9 && object?["v"] as? Int == 1 && object?["state"] as? String == "idle")
        #expect(try JSONDecoder().decode(LiveActivityContent.self, from: JSONEncoder().encode(idle)) == idle)
    }

    func ref(_ plaintext: Data) throws -> String {
        Base64URL.encode(try Sealed.seal(
            .push, hostID: host.id, deviceID: device.deviceKeys.id, signer: hostSign, recipient: device.box.publicKey,
            payload: plaintext))
    }

    @Test func aReferenceOpensFromItsHostWithinAnHour() throws {
        let id = Base64URL.encode(Data(repeating: 3, count: 16))
        let sealed = try ref(LiveActivityReference.plaintext(id: id, session: "claude:1", at: now))
        let opened = try LiveActivityReference.open(
            sealed, host: host, deviceID: device.deviceKeys.id, box: device.box, now: now + 600)
        #expect(opened == LiveActivityReference(id: id, session: "claude:1", at: now))
        #expect(throws: LiveActivityReference.Failure.expired) {
            try LiveActivityReference.open(sealed, host: host, deviceID: device.deviceKeys.id, box: device.box, now: now + 3601)
        }
        // From another Mac, or not a reference: not taken.
        let other = PairedHost(key: P256.Signing.PrivateKey().publicKey, name: "x", boxKey: hostBox.publicKey, discoveryKey: nil, enrollment: 1_765_600_000_000)
        #expect(throws: LiveActivityReference.Failure.unopened) {
            try LiveActivityReference.open(sealed, host: other, deviceID: device.deviceKeys.id, box: device.box, now: now)
        }
        let alert = try ref(Data(#"{"t":"alert","id":"\#(id)","s":"claude:1","at":\#(now)}"#.utf8))
        #expect(throws: LiveActivityReference.Failure.malformed) {
            try LiveActivityReference.open(alert, host: host, deviceID: device.deviceKeys.id, box: device.box, now: now)
        }
        #expect(throws: LiveActivityReference.Failure.unopened) {
            try LiveActivityReference.open("!!", host: host, deviceID: device.deviceKeys.id, box: device.box, now: now)
        }
    }

    @Test func commandsReadAsTheProtocolSays() throws {
        func json(_ op: Command.Op) throws -> [String: JSONValue] {
            try JSONDecoder().decode([String: JSONValue].self, from: JSONEncoder().encode(Command(op)))
        }
        let address = Signed(body: "Ym9keQ", sig: "c2ln")
        let token = try json(.liveActivityToken(activity: "A-1", session: "claude:1", address: address, ref: "cmVm"))
        #expect(token["op"] == .string("liveactivity.token") && token["activity"] == .string("A-1"))
        #expect(token["s"] == .string("claude:1") && token["ref"] == .string("cmVm"))
        #expect(token["address"] == .object(["body": .string("Ym9keQ"), "sig": .string("c2ln")]))
        #expect(try json(.liveActivityToken(activity: "A", session: "s", address: address))["ref"] == nil)
        let end = try json(.liveActivityEnd(activity: "A-1"))
        #expect(end["op"] == .string("liveactivity.end") && end["activity"] == .string("A-1"))
        // Both may go sealed, or wait in the outbox.
        #expect(!Command.Op.liveActivityEnd(activity: "A").channelOnly)
        #expect(LiveActivityID.valid("0B8F-2c") && !LiveActivityID.valid("a b") && !LiveActivityID.valid(""))
        #expect(LiveActivityID.slot("A-1") == "liveactivity:A-1")
    }

    @Test func preferencesSayWhetherTheMacMayStartOne() throws {
        let read = try JSONDecoder().decode(NotificationPrefs.self, from: Data(#"{"live_activity":"off"}"#.utf8))
        #expect(!read.liveActivitiesOn && !read.liveActivityStart)
        var prefs = NotificationPrefs()
        prefs.liveActivityStart = true
        let object = try JSONSerialization.jsonObject(with: JSONEncoder().encode(prefs)) as? [String: Any]
        #expect(object?["live_activity_start"] as? Bool == true && object?["live_activity"] as? String == "minimal")
    }

    @Test func instructionsWithImagesWaitInTheShareQueue() throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: "denrei-share-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: dir) }
        let queue = ShareQueue(directory: dir)
        let image = PreparedImage(data: Data([1, 2, 3]), mime: "image/png", width: 1, height: 1)
        let entry = try queue.add(host: "h", session: "claude:1", text: "look", images: [image, image])
        #expect(queue.entries == [entry] && entry.images.count == 2)
        #expect(queue.data(of: entry.images[1]) == Data([1, 2, 3]))
        #expect(queue.data(of: .init(file: "../x", mime: "image/png")) == nil)
        queue.remove(entry.id)
        #expect(queue.entries.isEmpty && queue.data(of: entry.images[0]) == nil)
        for _ in 0..<ShareQueue.maxEntries { try queue.add(host: "h", session: "s", text: "", images: [image]) }
        #expect(throws: ShareQueue.Failure.full) { try queue.add(host: "h", session: "s", text: "", images: [image]) }
        // What was written for the refused one is gone.
        let files = try FileManager.default.contentsOfDirectory(atPath: queue.folder.path(percentEncoded: false))
        #expect(files.count == ShareQueue.maxEntries)
    }

    @Test func aSharedInstructionIsSentAgainAsItWasOrKeptAsAFailure() throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: "denrei-share-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: dir) }
        let queue = ShareQueue(directory: dir)
        let image = PreparedImage(data: Data([1, 2, 3]), mime: "image/png", width: 1, height: 1)
        let staged = try queue.stage(image)
        #expect(staged.bytes == 3)
        let entry = try queue.add(host: "h", session: "s", text: "", staged: [staged])
        // The uploads it goes with are noted once: a later attempt keeps the first.
        #expect(queue.sending(entry.id, with: ["a1"]))
        #expect(queue.sending(entry.id, with: ["a2"]))
        #expect(queue.entries.first?.sent == ["a1"])
        #expect(!queue.sending("unknown", with: ["a1"]))
        // A failure stays, without its images, until it is discarded.
        queue.fail(entry.id, why: "refused")
        #expect(queue.entries.first?.failure == "refused" && queue.entries.first?.images.isEmpty == true)
        #expect(queue.data(of: staged) == nil)
        #expect(!queue.sending(entry.id, with: ["a3"]))
        queue.remove(entry.id)
        #expect(queue.entries.isEmpty)
        // An image no entry names goes once it is old, not before.
        let stray = try queue.stage(image)
        queue.sweep()
        #expect(queue.data(of: stray) != nil)
        queue.sweep(nowMS: Date.now.unixMilliseconds + ShareQueue.strayAfter + 60_000)
        #expect(queue.data(of: stray) == nil)
        // A cancelled share's staged images go at once.
        let cancelled = try queue.stage(image)
        queue.unstage([cancelled])
        #expect(queue.data(of: cancelled) == nil)
    }

    @Test func sharesKeptElsewhereAreTakenOverOnce() throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: "denrei-share-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: dir) }
        let old = ShareQueue(directory: dir.appending(path: "old"))
        let queue = ShareQueue(directory: dir.appending(path: "new"))
        let image = PreparedImage(data: Data([1, 2, 3]), mime: "image/png", width: 1, height: 1)
        let moved = try old.add(host: "h", session: "s", text: "look", images: [image])
        let here = try queue.add(host: "h", session: "s", text: "", images: [])
        queue.takeOver(old)
        #expect(queue.entries.map(\.id) == [here.id, moved.id])
        #expect(queue.data(of: moved.images[0]) == Data([1, 2, 3]))
        #expect(!FileManager.default.fileExists(atPath: old.file.url.path(percentEncoded: false)))
        #expect(!FileManager.default.fileExists(atPath: old.folder.path(percentEncoded: false)))
        // Nothing left there: nothing changes.
        queue.takeOver(old)
        #expect(queue.entries.count == 2)
    }
}
