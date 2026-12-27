import DenreiKit
import Foundation
import Testing
@testable import Denrei

/// What of an error reaches the core, which has the words for it
/// (`daemon/crates/denrei-app/src/refusal.rs`, with its tests).
@MainActor
@Suite struct RefusalTests {
    private func says(_ error: any Error, _ asked: Asked = .other) -> Said { error.words(for: asked) }

    @Test func aRefusalSaysWhatTheMacSaid() {
        let full = MacText("5 sessions run", detail: .object(["code": .string("launches_full"), "running": .integer(5)]))
        let refused = HostConnection.CommandFailed(code: "limit", message: full)
        guard case .known(_, let holes) = says(refused, .start) else { Issue.record("its words"); return }
        #expect(holes == [.number(5)])
        // Words with no code the core knows are the Mac's own.
        #expect(says(HostConnection.CommandFailed(code: "odd", message: MacText("Words of its own."))).text
            == "The Mac refused: Words of its own.")
        // What was asked for makes another text of the same.
        let gone = HostConnection.CommandFailed(code: "not_found", message: nil)
        #expect(Set([Asked.other, .start, .resume, .end].map { says(gone, $0) }).count == 4)
    }

    @Test func aTransferSaysWhatItWasOf() {
        let gone = AttachmentTransfer.Failure.refused(code: "not_found", message: nil)
        #expect(says(gone, .image).text == "The Mac no longer has this image.")
        #expect(says(gone, .file).text == "The Mac no longer has this file.")
        #expect(says(AttachmentTransfer.Failure.checksum, .image).text == "The image didn't arrive intact.")
        #expect(says(AttachmentTransfer.Failure.badAnswer("attach.get"), .image).text == "The Mac's answer couldn't be read.")
        // Whatever ended the connection.
        #expect(says(ConnectionError.timeout("x"), .image) == says(ConnectionError.closed, .image))
    }

    @Test func aConnectionNamesItsMacs() {
        let connect = Asked.connect(mac: "Desk", hub: "Mini")
        let offline = ConnectionError.relay(.offline)
        #expect(says(offline, connect) != says(offline, .connect(mac: "Desk", hub: nil)))
        #expect(says(ConnectionError.outdated(.mac(name: nil)), connect).text.contains("Desk"))
        // Anyone on the network can send this one: its words aren't shown.
        #expect(!says(ConnectionError.channel(.aborted("evil")), connect).text.contains("evil"))
        #expect(!says(ConnectionError.channel(.aborted("evil")), .pair).text.contains("evil"))
        // What only DenreiKit has words for, it says itself.
        #expect(says(ConnectionError.hubBusy(hub: "Mini"), connect) == .plain(ConnectionError.hubBusy(hub: "Mini").userText))
    }
}
