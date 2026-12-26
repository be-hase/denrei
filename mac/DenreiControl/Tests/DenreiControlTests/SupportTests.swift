import Darwin
import Foundation
import Synchronization
import Testing

@testable import DenreiControl

/// Waits until `condition` holds, up to `timeout`.
func eventually(timeout: Duration = .seconds(5), _ condition: () async -> Bool) async -> Bool {
    let deadline = ContinuousClock.now + timeout
    while ContinuousClock.now < deadline {
        if await condition() { return true }
        try? await Task.sleep(for: .milliseconds(10))
    }
    return await condition()
}

@Suite(.timeLimit(.minutes(1))) struct ProcessIdentityTests {
    func sleeper(ignoringTerm: Bool = false) throws -> Process {
        let p = Process()
        p.executableURL = URL(filePath: "/bin/sh")
        // `exec` keeps the ignored SIGTERM, and leaves no shell behind.
        p.arguments = ["-c", (ignoringTerm ? "trap '' TERM; " : "") + "exec /bin/sleep 30"]
        try p.run()
        return p
    }

    @Test func identifiesAProcessByPIDAndStartTime() throws {
        let p = try sleeper()
        defer { p.terminate() }
        usleep(100_000)  // until the shell has exec'd sleep
        let id = try #require(ProcessIdentity.of(p.processIdentifier))
        #expect(id.isRunning)
        #expect(ProcessIdentity.of(p.processIdentifier) == id)
        #expect(id.parent == getpid())
        let started = Date(timeIntervalSince1970: Double(id.started) / 1e6)
        #expect(abs(started.timeIntervalSinceNow) < 30)
        #expect(id.executable?.lastPathComponent == "sleep")
    }

    @Test func anotherStartTimeIsAnotherProcess() throws {
        let p = try sleeper()
        defer { p.terminate() }
        let id = try #require(ProcessIdentity.of(p.processIdentifier))
        // Same PID, different start: as if the PID had been reused.
        let other = ProcessIdentity(pid: id.pid, started: id.started - 1)
        #expect(!other.isRunning)
        #expect(other.parent == nil)
        #expect(!other.send(SIGTERM))
        usleep(100_000)
        #expect(p.isRunning)
    }

    @Test func endedProcessesAreGone() async throws {
        let p = try sleeper()
        let id = try #require(ProcessIdentity.of(p.processIdentifier))
        await id.terminate(grace: .seconds(2))
        p.waitUntilExit()
        #expect(!id.isRunning)
        #expect(!id.send(SIGKILL))
        #expect(ProcessIdentity.of(-1) == nil)
    }

    @Test func aProcessIgnoringSIGTERMIsKilledAfterTheGrace() async throws {
        let p = try sleeper(ignoringTerm: true)
        let id = try #require(ProcessIdentity.of(p.processIdentifier))
        usleep(100_000)  // until the trap is set
        let start = ContinuousClock.now
        await id.terminate(grace: .milliseconds(300))
        p.waitUntilExit()
        #expect(ContinuousClock.now - start >= .milliseconds(300))
        #expect(p.terminationReason == .uncaughtSignal)
        #expect(p.terminationStatus == SIGKILL)
    }
}

@Suite struct ToolLinkTests {
    func scratch() throws -> URL {
        let dir = URL(filePath: NSTemporaryDirectory() + "denrei-link-\(UUID().uuidString.prefix(8))")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    func destination(_ link: URL) -> String? {
        try? FileManager.default.destinationOfSymbolicLink(atPath: link.path)
    }

    @Test func createsTheLinkAndItsFolder() throws {
        let dir = try scratch()
        defer { try? FileManager.default.removeItem(at: dir) }
        let link = dir.appending(path: "bin/denrei")
        try ToolLink.install(target: URL(filePath: "/app/Contents/Helpers/denrei"), at: link)
        #expect(destination(link) == "/app/Contents/Helpers/denrei")
    }

    @Test func replacesALinkEvenADanglingOne() throws {
        let dir = try scratch()
        defer { try? FileManager.default.removeItem(at: dir) }
        let link = dir.appending(path: "denrei")
        try FileManager.default.createSymbolicLink(atPath: link.path, withDestinationPath: "/nowhere/denrei")
        try ToolLink.install(target: URL(filePath: "/new/denrei"), at: link)
        #expect(destination(link) == "/new/denrei")
        // Nothing left beside it.
        #expect(try FileManager.default.contentsOfDirectory(atPath: dir.path) == ["denrei"])
        // Installing the same again changes nothing.
        try ToolLink.install(target: URL(filePath: "/new/denrei"), at: link)
        #expect(destination(link) == "/new/denrei")
    }

    @Test func followsAnAppThatWasRenamed() throws {
        let dir = try scratch()
        defer { try? FileManager.default.removeItem(at: dir) }
        let link = dir.appending(path: "denrei")
        let old = dir.appending(path: "Old.app/Contents/Helpers/denrei")
        let new = dir.appending(path: "New.app/Contents/Helpers/denrei")
        func follow() throws -> Bool { try ToolLink.follow(formerName: "Old.app", target: new, at: link) }
        // No link: none is made.
        #expect(try !follow())
        #expect(destination(link) == nil)
        // The old app is still there: the link is its own.
        try FileManager.default.createDirectory(
            at: old.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data().write(to: old)
        try FileManager.default.createSymbolicLink(atPath: link.path, withDestinationPath: old.path)
        #expect(try !follow())
        #expect(destination(link) == old.path)
        try FileManager.default.removeItem(at: dir.appending(path: "Old.app"))
        #expect(try follow())
        #expect(destination(link) == new.path)
        // A link to somewhere else, even a dangling one, isn't touched.
        try FileManager.default.removeItem(at: link)
        try FileManager.default.createSymbolicLink(
            atPath: link.path, withDestinationPath: "/elsewhere/Old.app/Contents/Helpers/denrei")
        #expect(try !follow())
        #expect(destination(link) == "/elsewhere/Old.app/Contents/Helpers/denrei")
    }

    @Test func refusesAFileAndLeavesIt() throws {
        let dir = try scratch()
        defer { try? FileManager.default.removeItem(at: dir) }
        let link = dir.appending(path: "denrei")
        try Data("#!/bin/sh\n".utf8).write(to: link)
        #expect(throws: ToolLink.Failure.occupied(kind: "file")) {
            try ToolLink.install(target: URL(filePath: "/new/denrei"), at: link)
        }
        #expect(try Data(contentsOf: link) == Data("#!/bin/sh\n".utf8))
    }

    @Test func refusesAFolderAndLeavesItsContents() throws {
        let dir = try scratch()
        defer { try? FileManager.default.removeItem(at: dir) }
        let link = dir.appending(path: "denrei")
        try FileManager.default.createDirectory(at: link, withIntermediateDirectories: true)
        try Data("keep".utf8).write(to: link.appending(path: "important"))
        #expect(throws: ToolLink.Failure.occupied(kind: "folder")) {
            try ToolLink.install(target: URL(filePath: "/new/denrei"), at: link)
        }
        #expect(try Data(contentsOf: link.appending(path: "important")) == Data("keep".utf8))
    }
}

@Suite(.timeLimit(.minutes(1))) struct LineLimitTests {
    @Test func aLongLineIsRefusedWhereverItsNewlineFalls() async throws {
        let daemon = try FakeDaemon { conn in
            _ = conn.readLine()
            // Over the limit, newline included in the same write.
            conn.write(String(repeating: "x", count: ControlConnection.maxLine + 10) + "\n")
        }
        await #expect(throws: ControlError.badReply("a reply line is too long")) {
            _ = try await daemon.client.ping()
        }
    }
}

@Suite struct CodexSharingTests {
    @Test func theAddressNamesTheSocketOnLocalhost() {
        #expect(
            CodexSharing.address(socket: "/Users/me/.codex/app-server-control/app-server-control.sock")
                == "ws+unix://localhost/Users/me/.codex/app-server-control/app-server-control.sock:/rpc")
        // What can't be written in an address as it is: a colon would end the path.
        for path in ["/Users/me/a:b/s.sock", "/Users/me/my codex/s.sock", "relative.sock", ""] {
            #expect(CodexSharing.address(socket: path) == nil)
        }
    }
}

@Suite struct ShellPathTests {
    @Test func theDaemonsPathIsTheShellsThenTheApps() {
        #expect(
            ShellPath.merged(shell: "/Users/u/.local/share/mise/shims:/usr/bin:relative:~/bin", inherited: "/usr/bin:/bin")
                == "/Users/u/.local/share/mise/shims:/usr/bin:/bin")
        #expect(ShellPath.merged(shell: nil, inherited: "/usr/bin:/bin") == "/usr/bin:/bin")
        // With where the agents keep what is theirs, and nothing else of the shell's.
        #expect(
            ShellEnvironment.daemon(
                inherited: ["HOME": "/h", "PATH": "/bin", "CODEX_HOME": "/old", "CLAUDECODE": "1"],
                said: ["PATH": "/x", "CLAUDE_CONFIG_DIR": "/c", "CODEX_HOME": "work", "TOKEN": "t"])
                == ["HOME": "/h", "PATH": "/x:/bin", "CLAUDE_CONFIG_DIR": "/c"])
        #expect(ShellEnvironment.clean(["CLAUDECODE": "1", "CLAUDE_CODE_X": "1", "HOME": "/h"]) == ["HOME": "/h"])
        #expect(
            ShellEnvironment.daemon(inherited: ["PATH": "/bin", "CODEX_HOME": "/old"], said: nil)
                == ["PATH": "/bin", "CODEX_HOME": "/old"])
        #expect(ShellPath.merged(shell: "", inherited: ".:bin") == "/usr/bin:/bin:/usr/sbin:/sbin")
    }

    @Test func theShellsVariablesAreReadBetweenTheMarks() async throws {
        let p = Process()
        p.executableURL = URL(filePath: "/bin/sh")
        p.arguments = ["-c", "echo hello from the profile; " + ShellEnvironment.command + "; echo bye"]
        p.environment = ["PATH": "/a:/b", "TOKEN": "x=y\nz", "EMPTY": "", "SCRIPT": "a\n__DENREI_ENVIRONMENT__\nb"]
        let out = Pipe()
        p.standardOutput = out
        try p.run()
        let shell = try #require(ShellEnvironment(output: out.fileHandleForReading.readDataToEndOfFile()))
        #expect(shell.path == "/a:/b" && shell.variables["TOKEN"] == "x=y\nz" && shell.variables["EMPTY"] == "")
        #expect(shell.variables["SCRIPT"] == "a\n__DENREI_ENVIRONMENT__\nb")
        #expect(ShellEnvironment(variables: ["A": "1"]).encoded == Data("A=1\0".utf8))
        // Cut short, or nothing of it.
        #expect(ShellEnvironment(output: Data("\n__DENREI_ENVIRONMENT__\nA=1\0".utf8)) == nil)
    }
}
