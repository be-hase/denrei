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
        #expect(says(ConnectionFailed.timeout, .image) == says(ConnectionFailed.closed, .image))
    }

    @Test func aConnectionNamesItsMacs() {
        let connect = Asked.connect(mac: "Desk", hub: "Mini")
        let offline = ConnectionFailed("relay_offline")
        #expect(says(offline, connect) != says(offline, .connect(mac: "Desk", hub: nil)))
        let old = ConnectionFailed(.object(["code": .string("outdated"), "side": .string("mac")]))
        #expect(says(old, connect).text.contains("Desk") && old.outdated == .mac)
        // Anyone on the network can send this one: its words aren't shown.
        let evil = ConnectionFailed("aborted", why: "evil")
        #expect(evil.refused && evil.outdated == nil)
        #expect(!says(evil, connect).text.contains("evil") && !says(evil, .pair).text.contains("evil"))
    }

    @Test func pairingHasWordsOfItsOwn() {
        let access = String(localized: "local network access is off for Denrei")
        let off = says(ConnectionFailed("network", why: "local network access is off for this app"), .pair)
        #expect(off.text.contains(access) && off.text.contains("Settings"))
        #expect(says(ConnectionFailed("network", why: "no route"), .pair).text.contains("no route"))
        func cancelled(_ code: String) -> Said {
            says(ConnectionFailed(.object([
                "code": .string("pairing_refused"), "why": .string("cancelled"), "message": .string("no"),
                "detail": .object(["code": .string(code)]),
            ])), .pair)
        }
        #expect(cancelled("cancelled_at_mac").text == "Cancelled on the Mac.")
        #expect(cancelled("cancelled_on_device") != cancelled("cancelled_at_mac"))
        // Whatever the core says, there are words for it.
        for code in ["code_spent", "code_closed", "pairing_interrupted", "bad_link", "not_found", "timeout", "disconnected"] {
            #expect(!says(ConnectionFailed(code), .pair).text.contains(code), "\(code)")
        }
    }
}
