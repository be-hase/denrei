@testable import Denrei
import SwiftUI
import Testing

struct AppLockTests {
    /// The app switcher shows the cover with the app lock on. Face ID's own prompt, which makes the
    /// app inactive, leaves what it is asked for in sight.
    @Test func theCoverIsForTheAppLockAndNotForItsPrompt() {
        #expect(!SwitcherCover.covers(.active, lock: true, authenticating: false))
        #expect(SwitcherCover.covers(.inactive, lock: true, authenticating: false))
        #expect(!SwitcherCover.covers(.inactive, lock: true, authenticating: true))
        #expect(SwitcherCover.covers(.background, lock: true, authenticating: true))
        for phase in [ScenePhase.inactive, .background] {
            #expect(!SwitcherCover.covers(phase, lock: false, authenticating: false))
        }
    }
}
