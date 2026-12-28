import DenreiAppCore
import DenreiKit
import Foundation
import Synchronization

/// Takes the commands of the device core (`daemon/crates/denrei-device/src/command.rs`).
@MainActor
protocol DeviceCalls: AnyObject {
    /// Runs the command `what`: its answer, nil for none.
    @discardableResult
    func call(_ what: String, _ fields: CoreFields) -> JSONValue?
}

extension DeviceCalls {
    @discardableResult
    func call(_ what: String) -> JSONValue? { call(what, [:]) }
}

/// What the device core says, on the main thread, in its order.
@MainActor
protocol DeviceEvents: AnyObject {
    /// The core stored new details of the Mac `host`, which the list has.
    func stored(_ host: String)
    /// `link` is the number of the link that says it, 0 for what none says. `host` is empty for
    /// what is about no Mac of the list.
    func heard(link: Int64, host: String, kind: String, json: Data)
}

/// The device core in Rust, with what it asks of iOS: it finds the Macs, pairs with them and has
/// the channel to each.
@MainActor
final class Device: DeviceCalls {
    private let core: DeviceCore

    /// Nil if the core can't use what it is given: the log says why.
    init?(keys: DeviceKeys, hosts: HostList, gateway: String?, events: any DeviceEvents) {
        let info = Bundle.main.infoDictionary ?? [:]
        let setup: CoreFields = [
            "version": info["CFBundleShortVersionString"] as? String ?? "0",
            "build": (info["CFBundleVersion"] as? String).flatMap(Int.init),
            "gateway": gateway,
            "rtc": JSONValue.object([:]),
            "sign_key": Base64URL.encode(keys.signer.publicKey.x963Representation),
            "box_secret": Base64URL.encode(keys.box.rawRepresentation),
            "hosts": hosts.all.map(\.inJSON),
        ]
        guard let setup = try? JSONEncoder().encode(setup.inJSON),
              let core = DeviceCore(setup: setup, platform: Phone(keys: keys, hosts: hosts, events: events)) else { return nil }
        self.core = core
    }

    func call(_ what: String, _ fields: CoreFields) -> JSONValue? {
        var command = fields
        command["do"] = what
        do {
            let answer = try JSONDecoder().decode(JSONValue.self, from: core.call(JSONEncoder().encode(command.inJSON)))
            return answer == .null ? nil : answer
        } catch {
            Log.shared.add("the device core passed over \(what): \(type(of: error))")
            assertionFailure("the device core and the app disagree: \(error)")
            return nil
        }
    }
}

/// What the device core has of iOS. It calls from threads of its own.
nonisolated private final class Phone: DevicePlatform {
    /// Only looked at on the main thread.
    private struct Events: @unchecked Sendable { weak var to: (any DeviceEvents)? }

    private let keys: DeviceKeys
    private let hosts: HostList
    private let events: Events
    private let https = HTTPS()

    @MainActor
    init(keys: DeviceKeys, hosts: HostList, events: any DeviceEvents) {
        self.keys = keys
        self.hosts = hosts
        self.events = Events(to: events)
    }

    private func tell(_ what: @escaping @MainActor @Sendable (any DeviceEvents) -> Void) {
        DispatchQueue.main.async { [events] in
            MainActor.assumeIsolated { if let to = events.to { what(to) } }
        }
    }

    func event(link: UInt64, host: String, kind: String, json: Data) {
        tell { $0.heard(link: Int64(clamping: link), host: host, kind: kind, json: json) }
    }

    func store(_ record: Data) -> Bool {
        let host: PairedHost
        do { host = try JSONDecoder().decode(PairedHost.self, from: record) } catch {
            log("cannot read what the device core keeps of a Mac: \(type(of: error))")
            return false
        }
        guard hosts.keep(host) else { return false }
        tell { $0.stored(host.id.text) }
        return true
    }

    func sign(_ message: Data) -> Data? {
        do { return try keys.signer.sign(message) } catch {
            log("cannot sign: \(error)")
            return nil
        }
    }

    func post(_ url: String, _ body: Data) -> Data {
        let answer = https.post(url, body)
        return (try? JSONEncoder().encode(answer)) ?? Data(#"{"error":"no answer"}"#.utf8)
    }

    func log(_ line: String) { Log.add(line) }
}

/// Requests to the gateway: nothing of them is kept, and no redirect is followed.
nonisolated private final class HTTPS: NSObject, URLSessionTaskDelegate {
    /// Far more than the gateway answers with.
    private static let most = 16 * 1024

    private let session: URLSession = {
        let config = URLSessionConfiguration.ephemeral
        config.httpCookieStorage = nil
        config.httpShouldSetCookies = false
        config.urlCache = nil
        config.requestCachePolicy = .reloadIgnoringLocalCacheData
        config.timeoutIntervalForRequest = 20
        config.timeoutIntervalForResource = 20
        return URLSession(configuration: config)
    }()

    deinit { session.finishTasksAndInvalidate() }

    /// Waits for the answer.
    func post(_ url: String, _ body: Data) -> JSONValue {
        guard let url = URL(string: url) else { return Self.failed("not a URL") }
        var request = URLRequest(url: url)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = body
        let answer = Mutex<JSONValue?>(nil)
        let come = DispatchSemaphore(value: 0)
        let task = session.dataTask(with: request) { data, response, error in
            let read = Self.read(data, response as? HTTPURLResponse, error)
            answer.withLock { $0 = read }
            come.signal()
        }
        task.delegate = self
        task.resume()
        come.wait()
        return answer.withLock { $0 } ?? Self.failed("no answer")
    }

    private static func read(_ data: Data?, _ response: HTTPURLResponse?, _ error: (any Error)?) -> JSONValue {
        guard let response, error == nil else {
            guard let error = error as? URLError else { return failed("request failed") }
            return failed(error.code == .timedOut ? "timed out" : "request failed (\(error.code.rawValue))")
        }
        guard let data, data.count <= most else { return failed("an answer too long") }
        let wait = response.value(forHTTPHeaderField: "Retry-After")
            .flatMap { UInt32($0.trimmingCharacters(in: .whitespaces)) }
        return .object([
            "status": .integer(Int64(response.statusCode)),
            "retry_after": wait.map { .integer(Int64($0)) } ?? .null,
            "body": .string(String(decoding: data, as: UTF8.self)),
        ])
    }

    private static func failed(_ why: String) -> JSONValue { .object(["error": .string(why)]) }

    func urlSession(
        _ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void
    ) {
        completionHandler(nil)
    }
}

extension PairedHost {
    /// As the device core has it.
    nonisolated var inJSON: JSONValue {
        (try? JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(self))) ?? .null
    }

    nonisolated init?(_ json: JSONValue) {
        guard let data = try? JSONEncoder().encode(json), let host = try? JSONDecoder().decode(Self.self, from: data) else { return nil }
        self = host
    }
}
