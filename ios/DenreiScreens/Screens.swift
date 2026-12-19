import XCTest

/// Walks through the app's screens with made-up data (Denrei/Sources/Demo, Debug builds only):
/// takes a screenshot of each, and checks them with Xcode's accessibility audit. Not part of
/// the Denrei scheme's tests; run in the simulator with
///
///     TEST_RUNNER_DENREI_SHOTS=<directory> TEST_RUNNER_DENREI_LOOK=ja-light xcodebuild test \
///       -project Denrei.xcodeproj -scheme DenreiScreens -destination 'platform=iOS Simulator,name=…'
///
/// `DENREI_LOOK` is the language and the look: `ja` or `en`, then `light`, `dark` or `large` (the
/// largest accessibility text size). Light or dark is the simulator's own, set beforehand with
/// `xcrun simctl ui <device> appearance dark`; here it only names the files. Without `DENREI_SHOTS`
/// the screenshots are attachments only. The Live Activity and the notification come from the
/// extensions and the system, in the simulator's language: set it to the same one, with
/// `xcrun simctl spawn <device> defaults write -g AppleLanguages -array ja` and a restart.
final class Screens: XCTestCase {
    private var environment: [String: String] { ProcessInfo.processInfo.environment }
    private var look: [String] { (environment["DENREI_LOOK"] ?? "en-light").components(separatedBy: "-") }
    private var japanese: Bool { look.first == "ja" }
    private var large: Bool { look.contains("large") }
    @MainActor private var springboard: XCUIApplication { XCUIApplication(bundleIdentifier: "com.apple.springboard") }

    override func setUp() async throws {
        continueAfterFailure = true
        await MainActor.run { XCUIDevice.shared.orientation = .portrait }
    }

    // MARK: Screens

    @MainActor func test01Hosts() throws {
        let app = launch("sessions")
        // Several Macs: the list shows first.
        XCTAssert(app.staticTexts["Studio Mac"].waitForExistence(timeout: 20))
        try check(app, "01-hosts")
        app.staticTexts["Studio Mac"].tap()
        XCTAssert(app.navigationBars["Studio Mac"].waitForExistence(timeout: 10))
        sleep(1)
        try check(app, "03-sessions")
        tapSession(app, "shop")
        sleep(1)
        try check(app, "04-session-markdown")
        let edit = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Edit: '")).firstMatch
        for _ in 0..<12 where !(edit.exists && edit.isHittable) { app.swipeDown(velocity: .slow) }
        edit.tap()
        sleep(1)
        try check(app, "05-session-tools-diff")
    }

    @MainActor func test02Pairing() throws {
        let app = launch("pairing")
        XCTAssert(app.navigationBars.firstMatch.waitForExistence(timeout: 20))
        sleep(1)
        try check(app, "02-pairing-words")
    }

    @MainActor func test06Approval() throws {
        var app = launch("sessions")
        open(app, japanese ? "ログイン画面" : "Login screen")
        sleep(1)
        try check(app, "06-approval-command")
        if large {
            // The card scrolls to its buttons.
            for _ in 0..<3 { scrollUp(app) }
            sleep(1)
            try check(app, "06b-approval-buttons")
        }
        app = launch("sessions")
        open(app, "website")
        sleep(1)
        try check(app, "07-approval-diff")
    }

    @MainActor private func scrollUp(_ app: XCUIApplication) {
        app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.62))
            .press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.2)))
    }

    /// With the keyboard open, the approval keeps within reach, in a sheet if need be.
    @MainActor func test07ApprovalWithKeyboard() throws {
        let app = launch("sessions")
        open(app, japanese ? "ログイン画面" : "Login screen")
        let field = app.descendants(matching: .any).matching(
            NSPredicate(format: "placeholderValue == %@", japanese ? "指示" : "Instruction")).firstMatch
        XCTAssert(field.waitForExistence(timeout: 10))
        field.tap()
        sleep(2)
        try check(app, "07b-approval-keyboard")
        let review = app.buttons[japanese ? "Bashを確認" : "Review Bash"].firstMatch
        if large { XCTAssert(review.exists, "the card takes the room of its sheet") }
        if review.exists {
            review.tap()
            XCTAssert(app.navigationBars[japanese ? "承認" : "Approval"].waitForExistence(timeout: 5))
            sleep(1)
            try check(app, "07c-approval-sheet")
        }
        // The card behind the sheet has one too, which can't be tapped.
        let allow = app.buttons.matching(identifier: japanese ? "許可" : "Allow")
        func reached() -> Bool { allow.allElementsBoundByIndex.contains { $0.isHittable } }
        for _ in 0..<6 where !reached() { scrollUp(app) }
        try check(app, "07d-approval-keyboard-allow")
        XCTAssert(reached())
    }

    /// The row at the end of a running turn: a tool running, thinking with an instruction
    /// queued, and waiting for an approval (with the instruction it answers, delivered).
    @MainActor func test18TurnStatus() throws {
        var app = launch("sessions")
        open(app, "api-server")
        sleep(2)
        try check(app, "18-turn-tool")
        app = launch("thinking")
        open(app, "api-server")
        sleep(2)
        try check(app, "18b-turn-thinking-queued")
        app = launch("sessions")
        open(app, japanese ? "ログイン画面" : "Login screen")
        // Above the approval card: the delivered instruction and the row.
        for _ in 0..<2 { app.swipeDown(velocity: .slow) }
        sleep(1)
        try check(app, "18c-turn-approval-delivered")
    }

    @MainActor func test08Composer() throws {
        let app = launch("composer")
        open(app, "shop")
        sleep(2)
        try check(app, "08-composer-image")
    }

    @MainActor func test09Voice() throws {
        let app = launch("voice")
        open(app, "shop")
        sleep(1)
        try check(app, "09-voice-input")
    }

    @MainActor func test10Launch() throws {
        let app = launch("sessions")
        XCTAssert(app.staticTexts["Studio Mac"].waitForExistence(timeout: 20))
        app.staticTexts["Studio Mac"].tap()
        app.navigationBars.buttons[japanese ? "新規セッション" : "New Session"].firstMatch.tap()
        XCTAssert(app.staticTexts["my-app"].waitForExistence(timeout: 10))
        try check(app, "10a-launch-directories")
        app.staticTexts["my-app"].firstMatch.tap()
        sleep(1)
        try check(app, "10-launch")
    }

    /// New session for Codex: the AI Model picker with the models of its catalog, and the
    /// Effort picker with the levels of the model picked.
    @MainActor func test10bLaunchCodexModels() throws {
        let app = launch("sessions")
        XCTAssert(app.staticTexts["Studio Mac"].waitForExistence(timeout: 20))
        app.staticTexts["Studio Mac"].tap()
        app.navigationBars.buttons[japanese ? "新規セッション" : "New Session"].firstMatch.tap()
        XCTAssert(app.staticTexts["my-app"].waitForExistence(timeout: 10))
        app.buttons["Codex"].firstMatch.tap()
        app.staticTexts["my-app"].firstMatch.tap()
        let starting = { (label: String) in app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", label)).firstMatch }
        starting(japanese ? "設定" : "Settings").tap()
        let model = starting(japanese ? "AIモデル" : "AI Model")
        XCTAssert(model.waitForExistence(timeout: 5))
        model.tap()
        sleep(1)
        try check(app, "10b-launch-codex-models")
        app.buttons["GPT-5.2-Codex"].firstMatch.tap()
        sleep(1)
        let effort = starting(japanese ? "エフォート" : "Effort")
        for _ in 0..<6 where !(effort.exists && effort.isHittable) { app.swipeUp(velocity: .slow) }
        effort.tap()
        sleep(1)
        try check(app, "10c-launch-codex-efforts")
    }

    /// New session for Claude Code: the AI Model picker with the Mac's list of its models.
    @MainActor func test10dLaunchClaudeModels() throws {
        let app = launch("sessions")
        XCTAssert(app.staticTexts["Studio Mac"].waitForExistence(timeout: 20))
        app.staticTexts["Studio Mac"].tap()
        app.navigationBars.buttons[japanese ? "新規セッション" : "New Session"].firstMatch.tap()
        XCTAssert(app.staticTexts["my-app"].waitForExistence(timeout: 10))
        app.buttons["Claude Code"].firstMatch.tap()
        app.staticTexts["my-app"].firstMatch.tap()
        let starting = { (label: String) in app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", label)).firstMatch }
        starting(japanese ? "設定" : "Settings").tap()
        let model = starting(japanese ? "AIモデル" : "AI Model")
        XCTAssert(model.waitForExistence(timeout: 5))
        model.tap()
        sleep(1)
        try check(app, "10d-launch-claude-models")
    }

    @MainActor func test11Settings() throws {
        let app = launch("sessions")
        app.navigationBars.buttons[japanese ? "設定" : "Settings"].firstMatch.tap()
        sleep(1)
        try check(app, "11-settings")
        let notifications = app.buttons[japanese ? "通知" : "Notifications"].firstMatch
        XCTAssert(notifications.waitForExistence(timeout: 5))
        notifications.tap()
        sleep(1)
        try check(app, "12-notification-settings")
        app.swipeUp()
        sleep(1)
        try check(app, "13-notification-settings-live-activity")
    }

    /// The Live Activity, on the Lock Screen and in the Dynamic Island.
    @MainActor func test14LiveActivity() throws {
        let app = launch("activity")
        XCTAssert(app.staticTexts["Studio Mac"].waitForExistence(timeout: 20))
        sleep(4)
        XCUIDevice.shared.press(.home)
        sleep(4)
        save("14-live-activity-island")
        springboard.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.037)).press(forDuration: 1)
        sleep(2)
        save("14b-live-activity-island-expanded")
        XCUIDevice.shared.press(.home)
        sleep(1)
        lock()
        allowOnLockScreen()
        save("15-live-activity-lock-screen")
    }

    /// An approval's notification, on the Lock Screen.
    @MainActor func test16Notification() throws {
        notify()
        // It arrives on the Lock Screen, a while after it was allowed.
        XCUIDevice.shared.press(.home)
        lock()
        sleep(10)
        // Only a count may show: the notifications come up from the bottom.
        springboard.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.85))
            .press(forDuration: 0.05, thenDragTo: springboard.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5)))
        sleep(2)
        save("16-notification-lock-screen")
        XCTAssert(notification.exists)
    }

    /// The same one, pulled down from its banner: the content extension's view, and the actions.
    @MainActor func test17NotificationExpanded() throws {
        // On iPad, pressing the banner doesn't bring up the content extension in the simulator.
        try XCTSkipIf(UIDevice.current.userInterfaceIdiom == .pad, "the expanded notification is taken on iPhone")
        notify()
        XCUIDevice.shared.press(.home)
        XCTAssert(notification.waitForExistence(timeout: 30))
        notification.press(forDuration: 1.5)
        // The extension's view comes up after the banner has grown.
        sleep(10)
        save("17-notification-expanded")
        // The content extension is up: it offers the record's actions.
        XCTAssert(springboard.buttons[japanese ? "許可" : "Allow"].firstMatch.exists)
    }

    /// The app's own: the system may have one there too.
    @MainActor private var notification: XCUIElement {
        springboard.descendants(matching: .any)
            .matching(NSPredicate(format: "identifier == 'NotificationShortLookView' AND label CONTAINS 'my-app'")).firstMatch
    }

    /// Has the app send itself the notification, a while later.
    @MainActor private func notify() {
        _ = launch("notification")
        let allow = springboard.alerts.buttons.element(boundBy: 1)
        if allow.waitForExistence(timeout: 5) { allow.tap() }
    }

    // MARK: Steps

    @MainActor private func launch(_ demo: String) -> XCUIApplication {
        let app = XCUIApplication()
        app.launchEnvironment["DENREI_DEMO_SCREENS"] = demo
        app.launchArguments = japanese
            ? ["-AppleLanguages", "(ja)", "-AppleLocale", "ja_JP"] : ["-AppleLanguages", "(en)", "-AppleLocale", "en_US"]
        if large {
            app.launchArguments += ["-UIPreferredContentSizeCategoryName", "UICTContentSizeCategoryAccessibilityXXXL"]
        }
        app.launch()
        return app
    }

    @MainActor private func open(_ app: XCUIApplication, _ session: String) {
        XCTAssert(app.staticTexts["Studio Mac"].waitForExistence(timeout: 20))
        app.staticTexts["Studio Mac"].tap()
        XCTAssert(app.navigationBars["Studio Mac"].waitForExistence(timeout: 10))
        tapSession(app, session)
    }

    /// Scrolls to the session's row: at the largest text size, few rows show at a time.
    @MainActor private func tapSession(_ app: XCUIApplication, _ session: String) {
        let row = app.staticTexts[session].firstMatch
        _ = row.waitForExistence(timeout: 3)
        for _ in 0..<12 where !(row.exists && row.isHittable) { app.swipeUp(velocity: .slow) }
        row.tap()
    }

    /// Off, then on again, at the Lock Screen.
    @MainActor private func lock() {
        let press = NSSelectorFromString("pressLockButton")
        XCUIDevice.shared.perform(press)
        sleep(2)
        XCUIDevice.shared.perform(press)
        sleep(4)
    }

    /// The first Live Activity of an app asks on the Lock Screen whether it may go on.
    @MainActor private func allowOnLockScreen() {
        let allow = springboard.buttons.matching(NSPredicate(format: "label IN {'Allow', 'Always Allow', '許可', '常に許可'}")).firstMatch
        if allow.waitForExistence(timeout: 2) { allow.tap() }
        sleep(1)
    }

    /// A screenshot, then the audit, whose findings are printed, to look at.
    @MainActor private func check(_ app: XCUIApplication, _ name: String) throws {
        save(name)
        guard environment["DENREI_AUDIT"] != nil else { return }
        try app.performAccessibilityAudit(for: .all) { issue in
            print("AUDIT \(name): \(issue.compactDescription) — \(issue.element?.description ?? "?") — \(issue.detailedDescription)")
            return true
        }
    }

    @MainActor private func save(_ name: String) {
        let shot = XCUIScreen.main.screenshot()
        let attachment = XCTAttachment(screenshot: shot)
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
        guard let directory = environment["DENREI_SHOTS"] else { return }
        let url = URL(fileURLWithPath: directory).appending(path: "\(look.joined(separator: "-"))-\(name).png")
        do { try shot.pngRepresentation.write(to: url) } catch { XCTFail("cannot write \(url.path()): \(error)") }
    }
}
