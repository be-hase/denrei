@testable import DenreiControl
import Foundation
import Testing

/// The text for the user: the app's own, and the daemon's English where it is known.
struct UserTextTests {
    @Test(arguments: [
        ("another Denrei daemon is already running (lock /x/daemon.lock)", "another Denrei daemon is already running (lock /x/daemon.lock)"),
        ("a device named \"iPad\" is already paired", "A device named \"iPad\" is already paired."),
        ("My iPhone is being paired right now; try again in a moment", "My iPhone is being paired right now. Try again in a moment."),
        ("paired iPad is being paired right now; try again in a moment", "paired iPad is being paired right now. Try again in a moment."),
        ("another Denrei daemon is already running (/x/control.sock)", "another Denrei daemon is already running (/x/control.sock)"),
        ("/x/control.sock exists and is not a socket; refusing to replace it", "/x/control.sock isn't a socket, so the daemon doesn't replace it"),
        ("cannot bind /x/control.sock: Permission denied (os error 13)", "cannot open the control socket /x/control.sock: Permission denied (os error 13)"),
        ("the daemon is stopping", "The Denrei daemon is stopping."),
        ("the denrei daemon is stopping", "The Denrei daemon is stopping."),
        ("the Mac app's gateway must be https to a public host name; set relay.gateway in the config for another one",
         "the app's gateway must be https to a public host name; for another one, set relay.gateway in the config"),
        ("the database is from a newer Denrei for Mac (schema 9, this one reads up to 8); update Denrei for Mac",
         "The daemon's database is from a newer Denrei. Update Denrei."),
        // Anything else, as it came: a pairing's end too, which says by code what it is.
        ("paired My iPhone", "paired My iPhone"),
        ("the pairing ticket expired", "the pairing ticket expired"),
        ("something new: 100% odd %@", "something new: 100% odd %@"),
        ("", ""),
    ])
    func theDaemonsWordsAreKeptWhenTheyArentKnown(_ message: String, _ shown: String) {
        #expect(DaemonText.shown(message) == shown)
        #expect(ControlError.failed(message).localizedDescription == shown)
        // The log's words stay as they came.
        #expect(ControlError.failed(message).description == message)
    }

    /// How a pairing ended, by its code; a code this version doesn't know, or one without
    /// its values, as the daemon wrote it.
    @Test func aPairingsEndIsShownByItsCode() {
        func shown(_ message: String, _ detail: JSONValue) -> String { DaemonText.shown(message, detail: detail) }
        #expect(shown("paired My iPhone", ["code": "paired", "name": "My iPhone"]) == "Paired with My iPhone")
        #expect(shown("the pairing ticket expired", ["code": "ticket_expired"]) == "The pairing code expired.")
        #expect(shown("the device left", ["code": "device_left"]) == "The device's connection ended.")
        #expect(shown("the device's connection ended", ["code": "device_gone"]) == "The device's connection ended.")
        #expect(shown("another pairing started meanwhile", ["code": "pair_replaced"]) == "Another pairing started.")
        #expect(shown("another pairing started", ["code": "new_pairing"]) == "Another pairing started.")
        #expect(shown("cancelled on the device", ["code": "cancelled_on_device"]) == "Cancelled on the device.")
        #expect(shown("the pairing timed out", ["code": "pairing_timed_out"]) == "The pairing timed out.")
        #expect(shown("the device was revoked meanwhile", ["code": "revoked_meanwhile"]) == "The device was revoked meanwhile.")
        #expect(shown("not confirmed at the Mac", ["code": "not_confirmed_at_mac"]) == "Not confirmed at this Mac.")
        #expect(shown(#"a device named "iPad" is already paired"#, ["code": "name_taken", "name": "iPad"])
            == #"A device named "iPad" is already paired."#)
        #expect(shown("x", ["code": "app_too_old"]) == "Denrei on the device is too old for this Mac. Update it on the device.")
        #expect(shown("x", ["code": "mac_too_old"]) == "Denrei on this Mac is too old for the device. Update Denrei.")
        #expect(shown("x", ["code": "no_host_keys"]) == "This Mac has no host keys. Run denrei init, then restart the daemon.")
        #expect(shown("paired My iPhone", ["code": "paired"]) == "paired My iPhone")
        #expect(shown("something new", ["code": "brand_new"]) == "something new")
        #expect(DaemonText.shown("the daemon is stopping", detail: nil) == "The Denrei daemon is stopping.")
    }

    /// Each code the daemon writes only to this app is one of its strings.
    @Test func everyCodeForTheMacAppIsShownByItsCode() throws {
        struct Vectors: Decodable {
            struct Text: Decodable {
                let english: String
                let detail: JSONValue
                let mac_app_only: Bool?
            }
            let texts: [Text]
        }
        let root = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()  // DenreiControlTests
            .deletingLastPathComponent()  // Tests
            .deletingLastPathComponent()  // DenreiControl
            .deletingLastPathComponent()  // mac
            .deletingLastPathComponent()
        let data = try Data(contentsOf: root.appending(path: "protocol/vectors/denrei-1.json"))
        let ours = try JSONDecoder().decode(Vectors.self, from: data).texts.filter { $0.mac_app_only == true }
        #expect(ours.count >= 7)
        for text in ours {
            // The app's own text, never the daemon's English.
            #expect(DaemonText.shown(text.english, detail: text.detail) != text.english, "\(text.detail)")
        }
    }

    @Test func errorsHaveOneTextForTheLogAndOneForTheScreen() {
        #expect(ControlError.notRunning.localizedDescription == "The Denrei daemon is not running.")
        #expect("\(ControlError.notRunning)" == "the Denrei daemon is not running")
        #expect("\(ControlError.system(EACCES))" == "Permission denied")
        #expect(ToolLink.Failure.occupied(kind: "item").localizedDescription == "There is already an item named denrei there, and it isn't a link.")
    }

    /// Only Xcode's build compiles the catalog; a command-line build copies it as it is.
    @Test(.enabled(if: TextBundle.resources.url(forResource: "Localizable", withExtension: "xcstrings") == nil))
    func theCompiledCatalogHasTheJapanese() throws {
        let path = try #require(TextBundle.resources.path(forResource: "ja", ofType: "lproj"))
        let japanese = try #require(Bundle(path: path))
        #expect(japanese.localizedString(forKey: "The pairing code expired.", value: nil, table: nil) == "ペアリングコードの有効期限が切れました。")
    }
}
