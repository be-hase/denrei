import CryptoKit
import DenreiAppCore
import DenreiKit
import Foundation
import Synchronization

/// The device, as kept in <dir>/device.json: its keys, and the host once paired.
struct Identity: Codable {
    static let file = "device.json"

    var name: String
    var keys: SoftwareDeviceKeys
    var host: PairedHost?

    /// The device in `dir`, if there is one.
    static func stored(dir: String) -> Identity? {
        let path = (dir as NSString).appendingPathComponent(file)
        guard let data = FileManager.default.contents(atPath: path) else { return nil }
        do {
            return try JSONDecoder().decode(Identity.self, from: data)
        } catch {
            fail("cannot read \(path): \(error)")
        }
    }

    /// Writes the file readable only by the user, replacing any earlier one at once.
    func save(dir: String) throws {
        try FileManager.default.createDirectory(
            atPath: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        let path = (dir as NSString).appendingPathComponent(Self.file)
        let tmp = path + ".tmp"
        unlink(tmp)
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        let data = try encoder.encode(self)
        let fd = open(tmp, O_WRONLY | O_CREAT | O_EXCL, 0o600)
        guard fd >= 0 else { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
        let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        try handle.write(contentsOf: data)
        try handle.synchronize()
        try handle.close()
        guard rename(tmp, path) == 0 else { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
    }
}

/// The Bonjour name the daemon goes by (docs/spec/04-transport.md#discovery).
func tag(key: Data, _ message: String) -> String {
    let mac = HMAC<SHA256>.authenticationCode(for: Data(message.utf8), using: SymmetricKey(data: key))
    return Base32.encode(Data(mac).prefix(10))
}

/// Something the device core said.
struct Heard: Sendable {
    let kind: String
    let json: String

    var said: [String: Any] { (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [String: Any] ?? [:] }
}

/// The device core, with what it asks of a platform: the identity in a directory, and no gateway.
final class Terminal: DevicePlatform {
    private struct State {
        var identity: Identity
        var waiting: [String: CheckedContinuation<CommandResult, Never>] = [:]
        /// Handed to the core, which hasn't said yet that they went.
        var going: Set<String> = []
    }

    private let dir: String
    private let state: Mutex<State>
    private let heard = DispatchSemaphore(value: 0)
    private let queue = Mutex<[Heard]>([])
    private let core = Mutex<DeviceCore?>(nil)

    init(_ identity: Identity, dir: String) {
        self.dir = dir
        state = Mutex(State(identity: identity))
        let keys = identity.keys
        let setup: [String: Any] = [
            "version": "dev", "rtc": [String: Any](),
            "sign_key": Base64URL.encode(keys.signing.publicKey.x963Representation),
            "box_secret": Base64URL.encode(keys.box.rawRepresentation),
            "hosts": identity.host.map { [Self.object($0)] } ?? [],
        ]
        guard let core = DeviceCore(setup: Self.data(setup), platform: self) else { fail("the device core can't start") }
        self.core.withLock { $0 = core }
    }

    private static func data(_ object: Any) -> Data {
        do { return try JSONSerialization.data(withJSONObject: object) } catch { fail("\(error)") }
    }

    private static func object(_ host: PairedHost) -> Any {
        do { return try JSONSerialization.jsonObject(with: JSONEncoder().encode(host)) } catch { fail("\(error)") }
    }

    /// What the core says next, waited for on this thread.
    func next() -> Heard {
        heard.wait()
        return queue.withLock { $0.removeFirst() }
    }

    func call(_ what: String, _ fields: [String: Any]) {
        let command = Self.data(fields.merging(["do": what]) { _, new in new })
        do { _ = try core.withLock { $0 }?.call(command) } catch { fail("\(what): \(error)") }
    }

    /// Says that the daemon goes by `name` on the local network, at `address`.
    func find(_ name: String, at address: String) {
        call("services", ["services": [["name": name, "addrs": [address]]]])
    }

    // MARK: - The Mac

    var host: PairedHost? { state.withLock { $0.identity.host } }

    /// Keeps the Mac's record. False if it couldn't be.
    func keep(_ record: Any) -> Bool {
        store(Self.data(record))
    }

    func disconnect() {
        guard let host else { return }
        call("disconnect", ["host": host.id.text, "keep": false])
    }

    // MARK: - Commands

    func send(_ command: Command) {
        guard let host else { return }
        let id = command.id ?? command.commandID
        let json: Data
        do { json = try JSONEncoder().encode(command) } catch { fail("\(error)") }
        state.withLock { _ = $0.going.insert(id) }
        call("send", ["host": host.id.text, "id": id, "json": String(decoding: json, as: UTF8.self)])
    }

    func went(_ id: String) { state.withLock { _ = $0.going.remove(id) } }

    func allGone() async {
        while state.withLock({ !$0.going.isEmpty }) { try? await Task.sleep(for: .milliseconds(10)) }
    }

    /// Sends `op` and waits for its result.
    var request: AttachmentTransfer.Send {
        { op in
            let command = Command(op)
            return await withCheckedContinuation { waiter in
                self.state.withLock { $0.waiting[command.id ?? command.commandID] = waiter }
                self.send(command)
            }
        }
    }

    func answered(_ id: String, _ result: CommandResult) {
        state.withLock { $0.waiting.removeValue(forKey: id) }?.resume(returning: result)
    }

    // MARK: - What the core asks

    func event(link: UInt64, host: String, kind: String, json: Data) {
        queue.withLock { $0.append(Heard(kind: kind, json: String(decoding: json, as: UTF8.self))) }
        heard.signal()
    }

    func store(_ record: Data) -> Bool {
        do {
            let host = try JSONDecoder().decode(PairedHost.self, from: record)
            try state.withLock {
                $0.identity.host = host
                try $0.identity.save(dir: dir)
            }
            return true
        } catch {
            warn("cannot save \(dir): \(error)")
            return false
        }
    }

    func sign(_ message: Data) -> Data? { try? state.withLock { $0.identity.keys.signing }.sign(message) }

    func post(_ url: String, _ body: Data) -> Data { Data(#"{"error":"no gateway"}"#.utf8) }

    func log(_ line: String) { warn(line) }
}
