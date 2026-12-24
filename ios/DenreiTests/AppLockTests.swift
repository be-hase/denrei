@testable import Denrei
import Testing

struct AppLockTests {
    /// The app switcher shows the cover with the app lock on. Face ID's own prompt, which makes the
    /// app inactive, leaves what it is asked for in sight.
    @Test func theCoverIsForTheAppLockAndNotForItsPrompt() {
        #expect(SwitcherCover.hides(background: false, lock: true, authenticating: false))
        #expect(!SwitcherCover.hides(background: false, lock: true, authenticating: true))
        #expect(SwitcherCover.hides(background: true, lock: true, authenticating: true))
        #expect(!SwitcherCover.hides(background: false, lock: false, authenticating: false))
        #expect(!SwitcherCover.hides(background: true, lock: false, authenticating: false))
    }
}
