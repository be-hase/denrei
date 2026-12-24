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
    /// requests instead, which tell everything but the pairing and relay state.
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

    /// The conversations devices started or resumed that the daemon runs, newest first; none
    /// from a daemon that doesn't list them.
    public func deviceConversations() async throws(ControlError) -> [DeviceConversation] {
        do {
            let reply = try await cli("resume.list")
            return reply.output?["conversations"]?.arrayValue?.compactMap(DeviceConversation.init) ?? []
        } catch .unsupported {
            return []
        }
    }

    /// The control socket of the user's resident Codex app-server, which the daemon starts if it
    /// doesn't run. That can take longer than what is asked for the menu: the daemon gives it a
    /// minute, and may have others to start first.
    public func residentCodex() async throws(ControlError) -> String {
        var client = self
        client.timeout = .seconds(150)
        let reply = try await client.app("codex.resident")
        guard let socket = reply.output?["socket"]?.stringValue else {
            throw .badReply("codex.resident has no socket")
        }
        return socket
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
