import DenreiRtc
import Foundation

/// What the device core needs of the app around it. Called on the core's threads, and on the
/// caller's during `DeviceCore.call`: it must not wait for another that may be in a call.
public protocol DevicePlatform: AnyObject, Sendable {
    /// `POST`s JSON over HTTPS, within 20 s and without following redirects, and waits for the
    /// answer: `{"status", "retry_after", "body"}`, or `{"error"}`.
    func post(_ url: String, _ body: Data) -> Data
    /// Stores a Mac whose details changed (JSON). False if it couldn't be. The core waits for it
    /// with its Macs locked: it must not call the core.
    func store(_ record: Data) -> Bool
    /// Signs with the device's key (ECDSA P-256 over SHA-256): the raw signature, 64 bytes.
    func sign(_ message: Data) -> Data?
    /// Something happened: `kind`, about the Mac `host` (empty: none), as JSON. In order for one
    /// Mac. `link` is the number of the link that says it, 0 for what none says.
    func event(link: UInt64, host: String, kind: String, json: Data)
    func log(_ line: String)
}

/// The device: pairing with Macs, finding them, and the channel to each, in the Rust core the apps
/// share (`daemon/crates/denrei-device`), over its C interface. Commands are JSON, as `Command`
/// there says. It goes, with its connections, when the last to have it lets go.
public final class DeviceCore: Sendable {
    public typealias Failure = AppCore.Failure

    private let device: UInt64

    /// Nil if `setup` can't be used: the platform's log says why.
    public init?(setup: Data, platform: any DevicePlatform) {
        var face = denrei_device_platform(
            context: Unmanaged.passRetained(Context(platform)).toOpaque(),
            event: { context, link, host, hostCount, kind, kindCount, json, jsonCount in
                platform_(context).event(
                    link: link, host: text(host, hostCount), kind: text(kind, kindCount), json: data(json, jsonCount))
            },
            store: { context, record, count in platform_(context).store(data(record, count)) },
            sign: { context, message, count, signature in
                guard let made = platform_(context).sign(data(message, count)), made.count == 64, let signature else { return false }
                made.copyBytes(to: signature, count: 64)
                return true
            },
            post: { context, url, urlCount, body, bodyCount, reply in
                let answer = platform_(context).post(text(url, urlCount), data(body, bodyCount))
                answer.withUnsafeBytes { denrei_device_answer(reply, $0.bindMemory(to: UInt8.self).baseAddress, $0.count) }
            },
            log: { context, line, count in platform_(context).log(text(line, count)) },
            release: { context in
                if let context { Unmanaged<Context>.fromOpaque(context).release() }
            })
        device = setup.withUnsafeBytes { denrei_device_open(&face, $0.bindMemory(to: UInt8.self).baseAddress, $0.count) }
        if device == 0 { return nil }
    }

    deinit { denrei_device_close(device) }

    /// Runs a command: its answer, `null` for most.
    public func call(_ command: Data) throws(Failure) -> Data {
        try AppCore.answer(to: command) { denrei_device_call(device, $0, $1, $2) }
    }
}

/// What the core has of the platform, until it says that it needs it no more.
private final class Context: Sendable {
    let platform: any DevicePlatform

    init(_ platform: any DevicePlatform) { self.platform = platform }
}

private func platform_(_ context: UnsafeMutableRawPointer?) -> any DevicePlatform {
    // The core gives back what it was given.
    Unmanaged<Context>.fromOpaque(context!).takeUnretainedValue().platform
}

private func data(_ bytes: UnsafePointer<UInt8>?, _ count: Int) -> Data {
    bytes.map { Data(bytes: $0, count: count) } ?? Data()
}

private func text(_ bytes: UnsafePointer<UInt8>?, _ count: Int) -> String {
    String(decoding: UnsafeBufferPointer(start: bytes, count: count), as: UTF8.self)
}
