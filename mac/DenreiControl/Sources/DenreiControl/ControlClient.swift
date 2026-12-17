import Dispatch
import Foundation

/// A request's answer: the interim messages, then the `result`.
public struct ControlReply: Sendable, Equatable {
    public var interim: [JSONValue]
    public var output: JSONValue?
    public var message: String?
    /// The process that served the request.
    public var peerPID: pid_t?

    /// The error a failed request reports, as `{"error": ...}` in its output.
    public var error: String? { output?["error"]?.stringValue }
}

/// Requests to the daemon's control socket, one per connection
/// (docs/spec/01-architecture.md#local-control-socket).
public struct ControlClient: Sendable {
    public let socketPath: String
    /// How long a request may take, connecting included.
    public var timeout: Duration

    public init(socketPath: String, timeout: Duration = .seconds(10)) {
        self.socketPath = socketPath
        self.timeout = timeout
    }

    /// Sends one request and reads up to its result.
    /// With `peer`, the request goes only to that daemon process (PID and start time):
    /// another one gets nothing and the request fails with `ControlError.daemonChanged`.
    public func request(_ request: JSONValue, peer: ProcessIdentity? = nil) async throws(ControlError)
        -> ControlReply
    {
        try await attempt(request, peer: peer).result.get()
    }

    /// Like `request`, but also tells which daemon process answered, whatever the outcome.
    func attempt(_ request: JSONValue, peer: ProcessIdentity? = nil) async
        -> (peer: ProcessIdentity?, result: Result<ControlReply, ControlError>)
    {
        let path = socketPath
        let timeout = timeout
        let answer = try? await Self.offMain { () throws(ControlError) in
            Self.attemptNow(request, path: path, timeout: timeout, peer: peer)
        }
        return answer ?? (nil, .failure(.io("no answer")))
    }

    /// A CLI request, as `denrei` sends it.
    public func cli(_ cmd: String, args: JSONValue = [:]) async throws(ControlError)
        -> ControlReply
    {
        let reply = try await request(["type": "cli", "cmd": .string(cmd), "args": args])
        return try Self.checked(reply, what: cmd)
    }

    /// A request from the Mac app. A daemon that predates the app's requests drops the
    /// connection without a result, or answers that it doesn't know the command: both
    /// are `ControlError.unsupported`.
    public func app(_ cmd: String, args: JSONValue = [:]) async throws(ControlError)
        -> ControlReply
    {
        let reply: ControlReply
        do {
            reply = try await request(["type": "app", "cmd": .string(cmd), "args": args])
        } catch .closed {
            throw .unsupported(cmd)
        }
        return try Self.checked(reply, what: cmd)
    }

    // MARK: Requests the menu uses

    /// The daemon's version, and the process that answered.
    public func ping() async throws(ControlError) -> (version: String?, pid: pid_t?) {
        let reply = try await cli("ping")
        return (reply.output?["version"]?.stringValue, reply.peerPID)
    }

    /// The menu's status. A daemon without the app's `status` request is asked with CLI
    /// requests instead, which tell everything but the pairing and push state.
    public func status() async throws(ControlError) -> DaemonStatus {
        do {
            let reply = try await app("status")
            return DaemonStatus(appStatus: reply.output ?? [:])
        } catch .unsupported {
            return try await legacyStatus()
        }
    }

    func legacyStatus() async throws(ControlError) -> DaemonStatus {
        var status = DaemonStatus()
        status.version = try await ping().version
        do {
            let port = try await cli("local").output?["port"]?.intValue
            status.localPath = .up(port: port.map(Int.init))
        } catch .failed {
            status.localPath = .down
        }
        status.devices = try await devices().count
        return status
    }

    /// The daemon's active sessions (the CLI's `status`).
    public func sessions() async throws(ControlError) -> [SessionInfo] {
        let reply = try await cli("status")
        return reply.output?["sessions"]?.arrayValue?.compactMap(SessionInfo.init) ?? []
    }

    /// Paired devices, revoked ones left out.
    public func devices() async throws(ControlError) -> [Device] {
        let reply = try await cli("devices.list")
        guard let list = reply.output?["devices"]?.arrayValue else {
            throw .badReply("devices.list has no devices")
        }
        return list.compactMap(Device.init).filter { !$0.revoked }
    }

    public func renameDevice(id: String, to name: String) async throws(ControlError) {
        _ = try await cli("devices.rename", args: ["device": .string(id), "name": .string(name)])
    }

    public func revokeDevice(id: String) async throws(ControlError) {
        _ = try await cli("devices.revoke", args: ["device": .string(id)])
    }

    /// How long a `push_token` is good for, by the Mac's wall clock: it carries
    /// `not_after` = now + this, and the daemon commits it only until then.
    ///
    /// Accepted: the app and the daemon share that clock, so only a jump of it backwards by
    /// more than the window while a request is in flight could let a request the app gave
    /// up on be committed after all.
    public static let pushTokenWindow: Duration = .seconds(5)
    /// How long the app waits for a `push_token`: longer than the window, so a request the
    /// app has given up on can't be committed afterwards, and the next one can't be
    /// overtaken by it.
    public static let pushTokenTimeout: Duration = pushTokenWindow + .seconds(1)

    /// Hands the APNs registration to the daemon; returns the process that took it. One
    /// the daemon reads or would commit after its `not_after` fails with
    /// `ControlError.expired`. One the daemon refuses as `superseded` (it read a newer one
    /// first and kept it) counts as taken: a newer registration won, so it isn't sent again.
    /// Unlike `app`, a connection closed before the result stays
    /// `ControlError.closed`: the daemon may have ended during the request.
    @discardableResult
    public func sendPushToken(_ registration: PushRegistration, now: Date = .now) async throws(ControlError)
        -> ProcessIdentity?
    {
        let (peer, error) = await attemptPushToken(registration, now: now)
        if let error { throw error }
        return peer
    }

    /// `sendPushToken`, telling also which daemon process answered when it fails.
    public func attemptPushToken(_ registration: PushRegistration, now: Date = .now) async
        -> (peer: ProcessIdentity?, error: ControlError?)
    {
        var args: [String: JSONValue] = [:]
        if case .object(let base) = registration.args { args = base }
        args["not_after"] = .int(Self.notAfter(now))
        let request: JSONValue = ["type": "app", "cmd": "push_token", "args": .object(args)]
        var client = self
        client.timeout = Self.pushTokenTimeout
        let (peer, result) = await client.attempt(request)
        do throws(ControlError) {
            let reply = try Self.checked(result.get(), what: "push_token")
            switch reply.output?["code"]?.stringValue {
            case "expired"?: throw .expired
            case "superseded"?: return (peer, nil)
            default: return (peer, nil)
            }
        } catch {
            return (peer, error)
        }
    }

    /// `not_after` for a `push_token` sent at `now`: Unix ms, a window ahead.
    static func notAfter(_ now: Date) -> Int64 {
        let (sec, atto) = pushTokenWindow.components
        let window = sec * 1000 + atto / 1_000_000_000_000_000
        return Int64((now.timeIntervalSince1970 * 1000).rounded(.down)) + window
    }

    /// Hands a received push to the daemon, as received. With `peer`, only that daemon
    /// process gets it (see `request(_:peer:)`). A closed connection stays `.closed`.
    public func sendPush(_ payload: JSONValue, to peer: ProcessIdentity? = nil) async throws(ControlError) {
        let request: JSONValue = ["type": "app", "cmd": "push", "args": ["payload": payload]]
        _ = try Self.checked(await self.request(request, peer: peer), what: "push")
    }

    /// Opens a pairing ticket (the same request as `denrei pair`).
    public func pair() async throws(ControlError) -> PairingSession {
        let path = socketPath
        return try await Self.offMain { () throws(ControlError) in
            try PairingSession(path: path)
        }
    }

    // MARK: Plumbing

    static func attemptNow(_ request: JSONValue, path: String, timeout: Duration, peer: ProcessIdentity?)
        -> (peer: ProcessIdentity?, result: Result<ControlReply, ControlError>)
    {
        let deadline = ContinuousClock.now + timeout
        let conn: ControlConnection
        do throws(ControlError) {
            conn = try ControlConnection.connect(path: path)
        } catch {
            return (nil, .failure(error))
        }
        // Taken right after connecting, while the daemon holds the other end.
        let answering = conn.peerPID.flatMap(ProcessIdentity.of)
        if let peer, answering != peer { return (answering, .failure(.daemonChanged)) }
        do throws(ControlError) {
            try conn.send(request, until: deadline)
            var interim: [JSONValue] = []
            while true {
                guard let message = try conn.receive(until: deadline) else { throw .closed }
                if message["type"]?.stringValue == "result" {
                    return (
                        answering,
                        .success(
                            ControlReply(
                                interim: interim,
                                output: message["output"].flatMap { $0.isNull ? nil : $0 },
                                message: message["message"]?.stringValue,
                                peerPID: conn.peerPID)))
                }
                interim.append(message)
            }
        } catch {
            return (answering, .failure(error))
        }
    }

    static func checked(_ reply: ControlReply, what: String) throws(ControlError) -> ControlReply {
        let text = reply.error ?? (reply.output == nil ? reply.message : nil)
        if let text, text.hasPrefix("unknown command") {
            throw .unsupported(what)
        }
        if let error = reply.error {
            throw .failed(reply.message ?? error)
        }
        return reply
    }

    /// Runs blocking socket work on a dispatch queue, off the concurrency pool.
    static func offMain<T: Sendable>(_ work: @escaping @Sendable () throws(ControlError) -> T)
        async throws(ControlError) -> T
    {
        let result: Result<T, ControlError> = await withCheckedContinuation { cont in
            DispatchQueue.global(qos: .userInitiated).async {
                do throws(ControlError) {
                    cont.resume(returning: .success(try work()))
                } catch {
                    cont.resume(returning: .failure(error))
                }
            }
        }
        return try result.get()
    }
}
