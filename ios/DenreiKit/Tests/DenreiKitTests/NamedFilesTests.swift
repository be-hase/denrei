import Foundation
import Testing

@testable import DenreiKit

/// Files on the Mac that a reply names, fetched part by part.
struct NamedFilesTests {
    /// A Mac with one file, which changes when `changes` says so.
    private actor Mac {
        var data: Data
        /// Before which requests the file changes, and to what.
        var changes: [Int: Data]
        var asked: [Int] = []

        init(_ data: Data, changes: [Int: Data] = [:]) {
            self.data = data
            self.changes = changes
        }

        func answer(_ op: Command.Op) -> CommandResult {
            guard case let .fileGet(_, _, _, _, offset) = op else { return CommandResult(commandID: "", ok: false, code: "bad_request", message: nil) }
            if let changed = changes[asked.count] { data = changed }
            asked.append(offset)
            guard offset == 0 || offset < data.count else { return CommandResult(commandID: "", ok: false, code: "bad_offset", message: nil) }
            var result = CommandResult(commandID: "", ok: true, code: nil, message: nil)
            let part = Data(data.dropFirst(offset).prefix(10))
            let fields: [String: JSONValue] = [
                "mime": .string("text/html"), "bytes": .integer(Int64(data.count)),
                "version": .string(AttachmentTransfer.sha256(data)), "offset": .integer(Int64(offset)),
                "data": .string(part.base64EncodedString()),
            ]
            result.data = .object(fields)
            return result
        }

        func fetch() async throws -> Data {
            try await FileTransfer.download(session: "claude:a", seq: 3, path: "/a.html") { await self.answer($0) }.data
        }
    }

    private func bytes(_ n: Int, _ seed: UInt8 = 0) -> Data { Data((0..<n).map { UInt8(truncatingIfNeeded: $0) &+ seed }) }

    @Test func aFileComesInParts() async throws {
        let mac = Mac(bytes(25))
        #expect(try await mac.fetch() == bytes(25))
        #expect(await mac.asked == [0, 10, 20])
        #expect(try await Mac(Data()).fetch().isEmpty)
    }

    @Test func aFileThatChangesIsReadAgain() async throws {
        // To another of the same size, and to a shorter one.
        #expect(try await Mac(bytes(25), changes: [2: bytes(25, 7)]).fetch() == bytes(25, 7))
        #expect(try await Mac(bytes(25), changes: [1: bytes(5, 7)]).fetch() == bytes(5, 7))
        let restless = Mac(bytes(25), changes: Dictionary(uniqueKeysWithValues: (1..<50).map { ($0, bytes(25, UInt8($0))) }))
        await #expect(throws: AttachmentTransfer.Failure.badAnswer("file.get")) { try await restless.fetch() }
    }

    @Test func aRefusalSaysWhy() async throws {
        await #expect(throws: AttachmentTransfer.Failure.refused(code: "not_found", message: nil)) {
            try await FileTransfer.download(session: "claude:a", seq: 3, path: "/a.html") { _ in
                CommandResult(commandID: "", ok: false, code: "not_found", message: nil)
            }
        }
    }

    @Test func aFileThisAppCannotOpenIsKnownAsThat() {
        #expect(NamedFile(path: "/a.pdf", mime: "application/pdf", bytes: 1).kind == nil)
        #expect(NamedFile(path: "/a.svg", mime: "image/svg+xml", bytes: 1).kind == .page)
    }
}
