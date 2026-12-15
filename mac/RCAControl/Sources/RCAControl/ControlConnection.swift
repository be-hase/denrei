import Darwin
import Foundation
import Synchronization

/// What can go wrong talking to the daemon.
public enum ControlError: Error, Equatable, Sendable {
    /// Nothing listens on the socket (or it doesn't exist).
    case notRunning
    /// The socket is served by another user.
    case otherUser
    /// The daemon doesn't know this request: it is older than the app.
    case unsupported(String)
    /// The daemon closed the connection before its result.
    case closed
    /// A different daemon process answered than the one the request was meant for.
    case daemonChanged
    /// The daemon applied a `push_token` with this `seq` or a higher one already.
    case stale(applied: Int64)
    case timedOut
    case badReply(String)
    /// The daemon answered with an error.
    case failed(String)
    case io(String)
}

extension ControlError: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .notRunning: "The rca daemon is not running."
        case .otherUser: "The control socket is served by another user."
        case .unsupported(let what): "This rca daemon doesn't support \(what) yet."
        case .closed: "The rca daemon closed the connection."
        case .daemonChanged: "A different rca daemon answered."
        case .stale: "The rca daemon has a newer push registration."
        case .timedOut: "The rca daemon didn't answer in time."
        case .badReply(let why): "The rca daemon sent a reply the app can't read: \(why)"
        case .failed(let message): message
        case .io(let why): why
        }
    }
}

/// One connection to the control socket: newline-delimited JSON in both directions.
///
/// The calls block, so they belong on a thread of their own or a dispatch queue, never on
/// the main thread or the concurrency pool. `shutDown()` may be called from any thread and
/// wakes a blocked read. The descriptor is closed only when the connection is released, so
/// it is never reused while a call still runs.
public final class ControlConnection: Sendable {
    private let fd: Int32
    /// The process serving the socket.
    public let peerPID: pid_t?
    /// Bytes read past the last line. Held across a read, which only one thread does at a time.
    private let pending = Mutex(Pending())

    /// Bytes read past the last line, and how far they were searched for a newline.
    struct Pending {
        var bytes: [UInt8] = []
        var scanned = 0

        /// The next newline, searching only bytes not searched before.
        mutating func newline() -> Int? {
            let from = scanned
            let found = bytes.withUnsafeBufferPointer { buf -> Int? in
                guard from < buf.count, let base = buf.baseAddress,
                    let hit = memchr(base + from, 0x0A, buf.count - from)
                else { return nil }
                return base.distance(to: hit.assumingMemoryBound(to: UInt8.self))
            }
            scanned = found ?? bytes.count
            return found
        }

        mutating func take(through nl: Int) -> [UInt8] {
            let line = Array(bytes[..<nl])
            bytes.removeSubrange(...nl)
            scanned = 0
            return line
        }
    }

    /// Longest reply line accepted.
    static let maxLine = 4 * 1024 * 1024

    private init(fd: Int32, peerPID: pid_t?) {
        self.fd = fd
        self.peerPID = peerPID
    }

    deinit { close(fd) }

    /// Connects to the socket and checks that it is served by this user.
    public static func connect(path: String) throws(ControlError) -> ControlConnection {
        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        let bytes = Array(path.utf8)
        let capacity = MemoryLayout.size(ofValue: addr.sun_path)
        guard !bytes.isEmpty, bytes.count < capacity else {
            throw .io("The control socket path is too long: \(path)")
        }
        withUnsafeMutableBytes(of: &addr.sun_path) { raw in
            raw.copyBytes(from: bytes)
            raw[bytes.count] = 0
        }
        addr.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)

        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw .io(Self.describe(errno)) }
        var one: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))
        let rc = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.connect(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        if rc != 0 {
            let e = errno
            close(fd)
            switch e {
            case ENOENT, ECONNREFUSED, ENOTDIR: throw .notRunning
            default: throw .io(Self.describe(e))
            }
        }
        var uid = uid_t(0)
        var gid = gid_t(0)
        guard getpeereid(fd, &uid, &gid) == 0, uid == getuid() else {
            close(fd)
            throw .otherUser
        }
        // Non-blocking: every read and write waits in `poll`, against its deadline.
        _ = fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_NONBLOCK)
        var pid = pid_t(0)
        var len = socklen_t(MemoryLayout<pid_t>.size)
        let havePID = getsockopt(fd, SOL_LOCAL, LOCAL_PEERPID, &pid, &len) == 0
        return ControlConnection(fd: fd, peerPID: havePID ? pid : nil)
    }

    /// Writes one message as a line, giving up at `deadline` if the daemon doesn't read.
    public func send(_ message: JSONValue, until deadline: ContinuousClock.Instant? = nil)
        throws(ControlError)
    {
        let data: Data
        do {
            data = try message.line()
        } catch {
            throw .io("Cannot encode the request: \(error)")
        }
        let fd = fd
        let failure: Int32? = data.withUnsafeBytes { (raw: UnsafeRawBufferPointer) in
            var offset = 0
            while offset < raw.count {
                // The socket is polled until it takes more, then written without blocking,
                // so a daemon that reads slowly can't stretch a write past the deadline.
                var timeout: Int32 = -1
                if let deadline {
                    let left = ContinuousClock.now.duration(to: deadline)
                    guard left > .zero else { return EAGAIN }
                    timeout = Self.milliseconds(left)
                }
                var p = pollfd(fd: fd, events: Int16(POLLOUT), revents: 0)
                let rc = poll(&p, 1, timeout)
                if rc == 0 { return EAGAIN }
                if rc < 0 {
                    if errno == EINTR { continue }
                    return errno
                }
                let n = Darwin.write(fd, raw.baseAddress! + offset, raw.count - offset)
                if n < 0 {
                    if errno == EINTR || errno == EAGAIN { continue }
                    return errno
                }
                offset += n
            }
            return nil
        }
        switch failure {
        case nil: return
        case EPIPE?, ECONNRESET?: throw .closed
        case EAGAIN?: throw .timedOut
        case let code?: throw .io(Self.describe(code))
        }
    }

    /// The next message, or `nil` when the daemon closed the connection. Waits until
    /// `deadline`, or without limit when it is `nil`.
    public func receive(until deadline: ContinuousClock.Instant? = nil) throws(ControlError)
        -> JSONValue?
    {
        try pending.withLock { (buffer: inout Pending) throws(ControlError) -> JSONValue? in
            while true {
                if let nl = buffer.newline() {
                    // However the bytes arrived, a line longer than the limit is refused.
                    if nl > Self.maxLine { throw .badReply("a reply line is too long") }
                    let line = buffer.take(through: nl)
                    if line.allSatisfy({ $0 == 0x20 || $0 == 0x0D || $0 == 0x09 }) { continue }
                    return try Self.decode(line)
                }
                if buffer.bytes.count > Self.maxLine { throw .badReply("a reply line is too long") }
                try waitReadable(until: deadline)
                var chunk = [UInt8](repeating: 0, count: 64 * 1024)
                let n = chunk.withUnsafeMutableBytes { read(fd, $0.baseAddress, $0.count) }
                if n < 0 {
                    if errno == EINTR || errno == EAGAIN { continue }
                    if errno == ECONNRESET { return nil }
                    throw .io(Self.describe(errno))
                }
                if n == 0 {
                    // A last line without its newline still counts.
                    guard buffer.bytes.contains(where: { $0 != 0x20 && $0 != 0x0D && $0 != 0x09 })
                    else { return nil }
                    if buffer.bytes.count > Self.maxLine { throw .badReply("a reply line is too long") }
                    let line = buffer.bytes
                    buffer = Pending()
                    return try Self.decode(line)
                }
                buffer.bytes.append(contentsOf: chunk[..<n])
            }
        }
    }

    /// Ends the connection in both directions; a blocked `receive` returns `nil`.
    public func shutDown() {
        Darwin.shutdown(fd, SHUT_RDWR)
    }

    private func waitReadable(until deadline: ContinuousClock.Instant?) throws(ControlError) {
        while true {
            var timeout: Int32 = -1
            if let deadline {
                let left = ContinuousClock.now.duration(to: deadline)
                if left <= .zero { throw .timedOut }
                timeout = Self.milliseconds(left)
            }
            var p = pollfd(fd: fd, events: Int16(POLLIN), revents: 0)
            let rc = poll(&p, 1, timeout)
            if rc > 0 { return }
            if rc == 0 { throw .timedOut }
            if errno != EINTR { throw .io(Self.describe(errno)) }
        }
    }

    /// A poll timeout for what is left, at least 1 ms.
    static func milliseconds(_ left: Duration) -> Int32 {
        let ms = left.components.seconds * 1000 + left.components.attoseconds / 1_000_000_000_000_000
        return Int32(clamping: max(1, ms))
    }

    private static func decode(_ line: [UInt8]) throws(ControlError) -> JSONValue {
        do {
            return try JSONValue.parse(Data(line))
        } catch {
            throw .badReply(String(decoding: line.prefix(200), as: UTF8.self))
        }
    }

    static func describe(_ code: Int32) -> String {
        String(cString: strerror(code))
    }
}
