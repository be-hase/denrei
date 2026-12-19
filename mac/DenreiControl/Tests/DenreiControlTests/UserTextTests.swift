@testable import DenreiControl
import Foundation
import Testing

/// The text for the user: the app's own, and the daemon's English where it is known.
struct UserTextTests {
    @Test(arguments: [
        ("paired My iPhone", "Paired with My iPhone"),
        ("the pairing ticket expired", "The pairing code expired."),
        ("another denrei daemon is already running (lock /x/daemon.lock)", "another denrei daemon is already running (lock /x/daemon.lock)"),
        ("a device named \"iPad\" is already paired", "A device named \"iPad\" is already paired."),
        ("My iPhone is being paired right now; try again in a moment", "My iPhone is being paired right now. Try again in a moment."),
        ("paired iPad is being paired right now; try again in a moment", "paired iPad is being paired right now. Try again in a moment."),
        ("another denrei daemon is already running (/x/control.sock)", "another denrei daemon is already running (/x/control.sock)"),
        ("/x/control.sock exists and is not a socket; refusing to replace it", "/x/control.sock isn't a socket, so the daemon doesn't replace it"),
        ("cannot bind /x/control.sock: Permission denied (os error 13)", "cannot open the control socket /x/control.sock: Permission denied (os error 13)"),
        ("the device left", "The device's connection ended."),
        ("cancelled on the device", "Cancelled on the device."),
        ("the pairing timed out", "The pairing timed out."),
        ("another pairing started meanwhile", "Another pairing started."),
        ("the daemon is stopping", "The denrei daemon is stopping."),
        ("the gateway answered 403 (binding expired)", "the push gateway answered 403 (binding expired)"),
        ("cannot reach the gateway: timed out", "cannot reach the push gateway: timed out"),
        // Anything else, as it came.
        ("paired ", "paired "),
        ("something new: 100% odd %@", "something new: 100% odd %@"),
        ("", ""),
    ])
    func theDaemonsWordsAreKeptWhenTheyArentKnown(_ message: String, _ shown: String) {
        #expect(DaemonText.shown(message) == shown)
        #expect(ControlError.failed(message).localizedDescription == shown)
        // The log's words stay as they came.
        #expect(ControlError.failed(message).description == message)
    }

    @Test func errorsHaveOneTextForTheLogAndOneForTheScreen() {
        #expect(ControlError.notRunning.localizedDescription == "The denrei daemon is not running.")
        #expect("\(ControlError.notRunning)" == "the denrei daemon is not running")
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
