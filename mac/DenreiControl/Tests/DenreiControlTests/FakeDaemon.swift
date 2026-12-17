import Darwin
import Foundation
import Synchronization

@testable import DenreiControl

/// A Unix socket server standing in for the daemon. Each connection runs `handler` on a
/// thread of its own, and is closed when the handler returns.
final class FakeDaemon: Sendable {
    let path: String
    private let stopped = Flag()

    final class Flag: Sendable {
        let value = Atomic<Bool>(false)
    }

    init(_ handler: @escaping @Sendable (FakeConnection) -> Void) throws {
        // As in the app: a write to a connection the other end closed fails, and doesn't
        // end the process.
        signal(SIGPIPE, SIG_IGN)
        path = NSTemporaryDirectory() + "denrei-\(UUID().uuidString.prefix(8)).sock"
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        let bytes = Array(path.utf8)
        withUnsafeMutableBytes(of: &addr.sun_path) { raw in
            raw.copyBytes(from: bytes)
            raw[bytes.count] = 0
        }
        addr.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)
        let rc = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                bind(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        guard rc == 0, listen(fd, 8) == 0 else {
            throw ControlError.io("cannot listen on \(path): \(String(cString: strerror(errno)))")
        }
        let stopped = stopped
        Thread.detachNewThread {
            while !stopped.value.load(ordering: .relaxed) {
                var p = pollfd(fd: fd, events: Int16(POLLIN), revents: 0)
                guard poll(&p, 1, 50) > 0 else { continue }
                let client = accept(fd, nil, nil)
                guard client >= 0 else { continue }
                Thread.detachNewThread {
                    let conn = FakeConnection(fd: client)
                    handler(conn)
                    conn.close()
                }
            }
            close(fd)
        }
    }

    func stop() {
        stopped.value.store(true, ordering: .relaxed)
        unlink(path)
    }

    deinit { stop() }

    var client: ControlClient { ControlClient(socketPath: path, timeout: .seconds(5)) }
}

/// The daemon's end of one connection.
final class FakeConnection: Sendable {
    private let fd: Int32
    private let buffer = Mutex<[UInt8]>([])
    private let closed = Atomic<Bool>(false)

    init(fd: Int32) {
        self.fd = fd
        var one: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))
    }

    /// The next line, or `nil` at EOF.
    func readLine() -> String? {
        buffer.withLock { buf in
            while true {
                if let nl = buf.firstIndex(of: 0x0A) {
                    let line = String(decoding: buf[..<nl], as: UTF8.self)
                    buf.removeSubrange(...nl)
                    return line
                }
                var chunk = [UInt8](repeating: 0, count: 4096)
                let n = chunk.withUnsafeMutableBytes { read(fd, $0.baseAddress, $0.count) }
                if n <= 0 { return nil }
                buf.append(contentsOf: chunk[..<n])
            }
        }
    }

    /// Reads slowly, a little at a time, for `duration`.
    func drainSlowly(for duration: Duration, bytes: Int = 4096, every pause: Duration = .milliseconds(5)) {
        let end = ContinuousClock.now + duration
        var chunk = [UInt8](repeating: 0, count: bytes)
        while ContinuousClock.now < end {
            let n = chunk.withUnsafeMutableBytes { read(fd, $0.baseAddress, $0.count) }
            if n <= 0 { return }
            let (sec, atto) = pause.components
            usleep(useconds_t(sec * 1_000_000 + atto / 1_000_000_000_000))
        }
    }

    func readJSON() -> JSONValue? {
        readLine().flatMap { try? JSONValue.parse(Data($0.utf8)) }
    }

    func write(_ text: String) {
        let bytes = Array(text.utf8)
        bytes.withUnsafeBytes { raw in
            var offset = 0
            while offset < raw.count {
                let n = Darwin.write(fd, raw.baseAddress! + offset, raw.count - offset)
                if n < 0 {
                    if errno == EINTR { continue }
                    return
                }
                offset += n
            }
        }
    }

    func send(_ value: JSONValue) {
        write(String(decoding: try! value.line(), as: UTF8.self))
    }

    func result(output: JSONValue? = nil, message: String? = nil) {
        var o: [String: JSONValue] = ["type": "result"]
        if let output { o["output"] = output }
        if let message { o["message"] = .string(message) }
        send(.object(o))
    }

    func close() {
        if !closed.exchange(true, ordering: .relaxed) { Darwin.close(fd) }
    }
}

/// Values handed from a server thread to the test.
final class Inbox<T: Sendable>: Sendable {
    private let items = Mutex<[T]>([])

    func append(_ value: T) { items.withLock { $0.append(value) } }

    func next(timeout: Duration = .seconds(5)) async -> T? {
        let deadline = ContinuousClock.now + timeout
        while ContinuousClock.now < deadline {
            if let v = items.withLock({ $0.isEmpty ? nil : $0.removeFirst() }) { return v }
            try? await Task.sleep(for: .milliseconds(10))
        }
        return nil
    }
}
