import Foundation
import Testing

@testable import DenreiControl

/// Against a real daemon, when `DENREI_BIN` names a `denrei` binary: status, pairing with
/// `denrei dev-client` as the device, and the device requests.
///
///     DENREI_BIN=../../daemon/target/debug/denrei swift test
@Suite(
    .enabled(if: ProcessInfo.processInfo.environment["DENREI_BIN"] != nil),
    .timeLimit(.minutes(1)), .serialized)
struct DaemonIntegrationTests {
    let bin = URL(filePath: ProcessInfo.processInfo.environment["DENREI_BIN"] ?? "")
        .standardizedFileURL

    @Test func pairsAndManagesADevice() async throws {
        let home = URL(filePath: NSTemporaryDirectory() + "denrei-int-\(UUID().uuidString.prefix(6))")
        try FileManager.default.createDirectory(at: home, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: home) }
        var env = ProcessInfo.processInfo.environment
        env["DENREI_HOME"] = home.path
        env.removeValue(forKey: "DENREI_CONTROL_SOCK")
        let paths = DaemonPaths.resolve(environment: env)
        let client = ControlClient(socketPath: paths.socket.path)

        try run(["init"], env: env).waitUntilExit()
        let daemon = try run(["daemon"], env: env)
        defer {
            daemon.terminate()
            daemon.waitUntilExit()
        }
        var answered = false
        for _ in 0..<100 {
            try await Task.sleep(for: .milliseconds(100))
            if (try? await client.ping()) != nil {
                answered = true
                break
            }
        }
        try #require(answered)

        let status = try await client.status()
        #expect(status.localPath != .down && status.localPath != .unknown)
        #expect(status.devices == 0)
        let registration = PushRegistration(
            token: nil, environment: .sandbox, topic: "com.example.denrei.mac",
            gateway: "https://gateway.example.invalid")
        // The app's push registration: taken within its window only.
        #expect(await pushTokenError(client, registration) == nil)
        #expect(await pushTokenError(client, registration, now: .now.addingTimeInterval(-10)) == .expired)
        let tooFar = await pushTokenError(client, registration, now: .now.addingTimeInterval(120))
        guard case .failed(let why)? = tooFar else {
            Issue.record("a not_after far ahead: \(String(describing: tooFar))")
            return
        }
        #expect(why.hasPrefix("not_after:"))

        let session = try await client.pair()
        var events = session.events.makeAsyncIterator()
        let first = try await events.next()
        let link: String
        if case .ticket(let l, let expiresIn)? = first {
            link = l
            #expect(expiresIn > 0)
        } else {
            Issue.record("no ticket: \(String(describing: first))")
            return
        }
        #expect(link.hasPrefix("denrei://pair?"))

        let out = Pipe()
        let device = try run(["dev-client", "--pair", link, "--name", "test phone"], env: env, stdout: out)
        let second = try await events.next()
        var words: [String] = []
        if case .candidate(let name, _, let w)? = second {
            words = w
            #expect(name == "test phone")
        } else {
            Issue.record("no candidate: \(String(describing: second))")
            return
        }
        #expect(words.count == 6)
        session.confirm(true)
        let third = try await events.next()
        if case .done(let ok, _, let detail)? = third {
            #expect(ok)
            #expect(detail == ["code": "paired", "name": "test phone"])
        } else {
            Issue.record("no outcome: \(String(describing: third))")
        }
        device.waitUntilExit()
        let printed = String(decoding: out.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
        #expect(printed.contains(words.joined(separator: " ")))

        let listed = try await client.devices()
        #expect(listed.map(\.name) == ["test phone"])
        let id = try #require(listed.first?.id)
        try await client.renameDevice(id: id, to: "renamed")
        #expect(try await client.devices().map(\.name) == ["renamed"])
        try await client.revokeDevice(id: id)
        #expect(try await client.devices().isEmpty)
        await #expect(throws: ControlError.self) {
            try await client.revokeDevice(id: id)
        }
    }

    private func pushTokenError(_ client: ControlClient, _ r: PushRegistration, now: Date = .now) async
        -> ControlError?
    {
        do {
            try await client.sendPushToken(r, now: now)
            return nil
        } catch {
            return error
        }
    }

    private func run(_ args: [String], env: [String: String], stdout: Pipe? = nil) throws -> Process {
        let p = Process()
        p.executableURL = bin
        p.arguments = args
        p.environment = env
        p.standardInput = FileHandle.nullDevice
        p.standardOutput = stdout ?? FileHandle.nullDevice
        p.standardError = FileHandle.nullDevice
        try p.run()
        return p
    }
}
