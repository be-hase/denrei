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
/// the screenshots are attachments only.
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

    @MainActor func test01Tabs() throws {
        var app = launch("sessions")
        XCTAssert(chip(app, "Studio Mac").waitForExistence(timeout: 20))
        sleep(1)
        // The sessions of every Mac, then those of one, connected and not.
        try check(app, "01-sessions")
        openMac(app, "Office Mac")
        sleep(1)
        try check(app, "01b-sessions-of-one-away")
        openMac(app, "Studio Mac")
        sleep(1)
        try check(app, "03-sessions")
        openTab(app, "Mac", "Macs")
        sleep(1)
        try check(app, "01c-macs")
        openPage(app, "Studio Mac")
        sleep(2)
        try check(app, "01d-mac")
        for _ in 0..<2 { app.swipeUp(velocity: .slow) }
        sleep(1)
        try check(app, "01e-mac-end")
        app = launch("sessions")
        openPage(app, "Office Mac")
        sleep(1)
        try check(app, "01f-mac-away")
        // New Session with a directory of the Mac's page picked.
        app = launch("sessions")
        openPage(app, "Studio Mac")
        let recent = app.buttons.matching(NSPredicate(format: "label CONTAINS 'my-app'")).firstMatch
        XCTAssert(recent.waitForExistence(timeout: 5))
        recent.tap()
        XCTAssert(app.navigationBars[japanese ? "新規セッション" : "New Session"].waitForExistence(timeout: 5))
        sleep(2)
        try check(app, "01g-new-session-placed")

        app = launch("sessions")
        tapSession(app, "shop")
        sleep(1)
        try check(app, "04-session-markdown")
        // The turn's tool calls, folded into one line.
        let fold = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", japanese ? "ツール5件" : "5 tools")).firstMatch
        for _ in 0..<12 where !(fold.exists && fold.isHittable) { app.swipeDown(velocity: .slow) }
        fold.tap()
        sleep(1)
        let edit = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Edit: '")).firstMatch
        for _ in 0..<12 where !(edit.exists && edit.isHittable) { app.swipeDown(velocity: .slow) }
        edit.tap()
        sleep(1)
        // From the turn's first tool to the diff, which opening them moved up.
        for _ in 0..<12 where !fold.isHittable { app.swipeDown(velocity: .slow) }
        sleep(1)
        try check(app, "05-session-tools-diff")
        let full = app.buttons[japanese ? "全画面" : "Full Screen"].firstMatch
        if full.waitForExistence(timeout: 3) {
            full.tap()
            sleep(1)
            try check(app, "05b-session-diff-full-screen")
        }
    }

    /// The list of a Mac's sessions with all its sections on one screen, as the website shows it.
    @MainActor func test03Sections() throws {
        let app = launch("sections")
        openMac(app, "Studio Mac")
        XCTAssert(app.descendants(matching: .any).matching(
            NSPredicate(format: "label BEGINSWITH %@", japanese ? "終了済み" : "Ended")).firstMatch.waitForExistence(timeout: 5))
        sleep(1)
        try check(app, "03b-sessions-sections")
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
            NSPredicate(format: "placeholderValue == %@", japanese ? "キューに追加する指示" : "Instruction to queue")).firstMatch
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

    /// Scrolled up in a timeline: the button that goes to its end, until it is there.
    /// The files a reply names, a page and an image, opened.
    @MainActor func test40Files() throws {
        let app = launch("files")
        open(app, "sales")
        let page = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'november.html'")).firstMatch
        XCTAssert(page.waitForExistence(timeout: 5))
        sleep(1)
        try check(app, "40-files")
        page.tap()
        XCTAssert(app.webViews.staticTexts[japanese ? "売上レポート" : "Sales Report"].waitForExistence(timeout: 10))
        sleep(1)
        try check(app, "40b-page")
        app.buttons[japanese ? "閉じる" : "Close"].firstMatch.tap()
        app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'chart.png'")).firstMatch.tap()
        sleep(2)
        try check(app, "40c-image")
    }

    /// The images a reply names: a swipe to the side goes to the next, one down closes.
    @MainActor func test41ImageSwipes() throws {
        let app = launch("images")
        open(app, "sales")
        let card = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'chart.png'")).firstMatch
        XCTAssert(card.waitForExistence(timeout: 5))
        card.tap()
        XCTAssert(app.staticTexts["1 / 3"].waitForExistence(timeout: 5))
        sleep(1)
        try check(app, "41-image-first")
        app.swipeLeft()
        XCTAssert(app.staticTexts["2 / 3"].waitForExistence(timeout: 3))
        sleep(1)
        try check(app, "41b-image-second")
        // Zoomed in, a swipe moves the image.
        let middle = app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5))
        app.images["by-week.png"].firstMatch.doubleTap()
        sleep(1)
        middle.press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.4, dy: 0.4)))
        sleep(1)
        XCTAssert(app.staticTexts["2 / 3"].exists)
        try check(app, "41c-image-zoomed")
        app.images["by-week.png"].firstMatch.doubleTap()
        sleep(1)
        app.swipeRight()
        XCTAssert(app.staticTexts["1 / 3"].waitForExistence(timeout: 3))
        sleep(1)
        app.swipeDown()
        XCTAssert(app.staticTexts["1 / 3"].waitForNonExistence(timeout: 3))
        XCTAssert(card.isHittable)
    }

    @MainActor func test18eToTheEnd() throws {
        var app = launch("sessions")
        open(app, "shop")
        sleep(2)
        let button = app.buttons[japanese ? "一番下へ" : "Go to the End"].firstMatch
        XCTAssertFalse(button.exists)
        // Opened at its end: the last line is above the composer.
        let last = app.textViews.matching(NSPredicate(format: "value CONTAINS %@", japanese ? "テストは14件" : "All 14 tests")).firstMatch
        XCTAssert(last.exists)
        XCTAssertLessThan(last.frame.maxY, composerField(app).frame.minY)
        app.swipeDown(velocity: .slow)
        XCTAssert(button.waitForExistence(timeout: 3))
        sleep(1)
        try check(app, "18e-scrolled-up")
        // Also while it still moves.
        app.swipeDown(velocity: .fast)
        button.tap()
        XCTAssert(button.waitForNonExistence(timeout: 3))
        sleep(1)
        XCTAssertFalse(button.exists)
        try check(app, "18f-at-the-end")
        // Above the card of a session that works at the Mac.
        app = launch("at-mac-busy")
        open(app, "shop")
        sleep(1)
        app.swipeDown(velocity: .slow)
        XCTAssert(button.waitForExistence(timeout: 3))
        sleep(1)
        try check(app, "18g-scrolled-up-works-at-mac")
        button.tap()
        XCTAssert(button.waitForNonExistence(timeout: 3))
    }

    /// A part of a reply selected, from one paragraph into the next, with the menu to copy it.
    @MainActor func test18hSelect() throws {
        let app = launch("sessions")
        open(app, "shop")
        sleep(1)
        app.swipeDown(velocity: .slow)
        sleep(1)
        let reply = app.textViews.matching(NSPredicate(
            format: "value CONTAINS %@", japanese ? "合計を修正しました" : "Fixed the total")).firstMatch
        XCTAssert(reply.waitForExistence(timeout: 3))
        reply.coordinate(withNormalizedOffset: CGVector(dx: 0.3, dy: 0.3))
            .press(forDuration: 1, thenDragTo: reply.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.96)))
        let copy = app.menuItems[japanese ? "コピー" : "Copy"].firstMatch
        XCTAssert(copy.waitForExistence(timeout: 3))
        try check(app, "18i-selected")
        copy.tap()
        // A tap elsewhere ends the selection.
        app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.25)).tap()
        sleep(1)
        try check(app, "18j-selection-ended")
        // It leaves the keyboard to the field, and takes it away by being selected.
        composerField(app).tap()
        XCTAssert(app.keyboards.firstMatch.waitForExistence(timeout: 5))
        sleep(1)
        app.textViews.matching(NSPredicate(format: "value BEGINSWITH %@", japanese ? "テストは14件" : "All 14 tests")).firstMatch
            .press(forDuration: 1.2)
        XCTAssert(copy.waitForExistence(timeout: 3))
        try check(app, "18k-selected-while-writing")
    }

    /// Something typed while a turn runs: Stop becomes Add to Queue.
    @MainActor func test18dTurnAddToQueue() throws {
        let app = launch("thinking")
        open(app, "api-server")
        let field = app.descendants(matching: .any).matching(
            NSPredicate(format: "placeholderValue == %@", japanese ? "キューに追加する指示" : "Instruction to queue")).firstMatch
        XCTAssert(field.waitForExistence(timeout: 10))
        try check(app, "18d-turn-stop")
        field.tap()
        field.typeText("Also check the logs")
        sleep(1)
        try check(app, "18e-turn-add-to-queue")
    }

    /// What else runs, behind the status line's "more", during a turn.
    @MainActor func test26Running() throws {
        let app = launch("sessions")
        open(app, "api-server")
        sleep(1)
        let more = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", japanese ? "Bashを実行中" : "Running Bash")).firstMatch
        XCTAssert(more.waitForExistence(timeout: 5))
        more.tap()
        sleep(1)
        try check(app, "26-tasks-during-a-turn")
    }

    /// Background tasks after a Stop: the menu's item, the list, each kind of page, and the
    /// confirmations.
    @MainActor func test38Tasks() throws {
        let app = launch("tasks")
        open(app, "api-server")
        sleep(1)
        try check(app, "38a-after-a-stop")
        openMenu(app)
        try check(app, "38b-menu")
        app.buttons[japanese ? "名前を変更" : "Rename"].firstMatch.tap()
        XCTAssert(app.alerts.firstMatch.waitForExistence(timeout: 5))
        sleep(1)
        try check(app, "38b2-rename")
        app.alerts.buttons[japanese ? "キャンセル" : "Cancel"].firstMatch.tap()
        sleep(1)
        openMenu(app)
        app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", japanese ? "バックグラウンドタスク" : "Background Tasks")).firstMatch.tap()
        XCTAssert(app.navigationBars[tasksTitle].waitForExistence(timeout: 5))
        sleep(1)
        try check(app, "38c-tasks-medium")
        let bar = app.navigationBars[tasksTitle].coordinate(withNormalizedOffset: CGVector(dx: 0.3, dy: 0.2))
        bar.press(forDuration: 0.1, thenDragTo: bar.withOffset(CGVector(dx: 0, dy: -400)))
        sleep(1)
        try check(app, "38d-tasks")
        // From the top down: `page` only looks further down.
        page(app, japanese ? "割引を適用" : "Find every place")
        try check(app, "38g-subagent")
        back(app)
        page(app, japanese ? "開発サーバー" : "dev server")
        try check(app, "38e-command")
        back(app)
        page(app, japanese ? "すべてのテスト" : "Run all tests")
        try check(app, "38f-failed")
        back(app)
        page(app, japanese ? "エンドポイントのエラー" : "endpoint's errors")
        try check(app, "38g3-subagent-done")
        back(app)
        page(app, japanese ? "デプロイ" : "deploy")
        try check(app, "38h-wakeup")
        app.buttons[japanese ? "予定をキャンセル" : "Cancel Schedule"].firstMatch.tap()
        sleep(1)
        try check(app, "38i-wakeups-confirm")
        app.buttons[japanese ? "すべてキャンセル" : "Cancel All"].firstMatch.tap()
        sleep(1)
        page(app, japanese ? "Issue" : "issues")
        try check(app, "38j-cron")
        back(app)
        app.buttons[japanese ? "すべて停止" : "Stop All"].firstMatch.tap()
        sleep(1)
        try check(app, "38k-stop-all-confirm")
        app.buttons.matching(NSPredicate(format: "label == %@", japanese ? "すべて停止" : "Stop All"))
            .allElementsBoundByIndex.first { $0.isHittable }?.tap()
        sleep(2)
        try check(app, "38l-stopped")
    }

    /// What the Mac started, and a session with nothing in its background.
    @MainActor func test39TasksOfTheMac() throws {
        let app = launch("tasks")
        open(app, japanese ? "メモの日付順" : "Notes by date")
        sleep(1)
        openTasks(app)
        page(app, "http.server")
        try check(app, "39a-started-at-the-mac")
        app.buttons[japanese ? "停止" : "Stop"].firstMatch.tap()
        sleep(1)
        try check(app, "39b-started-at-the-mac-confirm")
        app.terminate()
        let other = launch("tasks")
        open(other, japanese ? "割引があるとき" : "Cart total")
        sleep(1)
        openTasks(other)
        try check(other, "39c-empty")
    }

    private var tasksTitle: String { japanese ? "バックグラウンドタスク" : "Background Tasks" }

    @MainActor private func openMenu(_ app: XCUIApplication) {
        // By its place: the system names it, in the simulator's language.
        app.navigationBars.buttons.allElementsBoundByIndex.last?.tap()
        sleep(1)
    }

    @MainActor private func openTasks(_ app: XCUIApplication) {
        openMenu(app)
        app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", tasksTitle)).firstMatch.tap()
        XCTAssert(app.navigationBars[tasksTitle].waitForExistence(timeout: 5))
        sleep(1)
    }

    /// Opens the page of the task whose row says `text`.
    @MainActor private func page(_ app: XCUIApplication, _ text: String) {
        // The list of the sheet, not the timeline behind it.
        let row = app.collectionViews.buttons.matching(NSPredicate(format: "label CONTAINS %@", text)).firstMatch
        // One below the end of the screen may not be there yet.
        for _ in 0..<4 where !row.waitForExistence(timeout: 2) || !reachable(row, app) { app.swipeUp(velocity: .slow) }
        XCTAssert(row.exists, text)
        row.tap()
        sleep(1)
    }

    @MainActor private func back(_ app: XCUIApplication) {
        // The sheet's bar comes after the session's behind it.
        app.navigationBars.allElementsBoundByIndex.last?.buttons.firstMatch.tap()
        sleep(1)
    }

    /// Notices: one said three times, one to act on, and an instruction the Mac refused.
    @MainActor func test27Notices() throws {
        let app = launch("sessions")
        open(app, "docs")
        sleep(2)
        try check(app, "27-notices-refused")
        let why = app.buttons[japanese ? "理由" : "Why"].firstMatch
        if why.waitForExistence(timeout: 3) {
            why.tap()
            sleep(1)
            try check(app, "27b-refused-why")
        }
    }

    /// Sessions that can't take an instruction: one that has ended, the Mac not connected,
    /// and an empty one.
    @MainActor func test28SessionStates() throws {
        var app = launch("sessions")
        openMac(app, "Studio Mac")
        openEnded(app)
        tapSession(app, "playground")
        sleep(1)
        try check(app, "28-session-ended")
        app = launch("connections")
        openMac(app, "Office Mac")
        tapSession(app, japanese ? "ログイン画面" : "Login screen")
        sleep(1)
        try check(app, "28b-session-not-connected")
        app = launch("connections")
        openMac(app, "Studio Mac")
        tapSession(app, japanese ? "ログイン画面" : "Login screen")
        sleep(1)
        try check(app, "28c-session-empty")
    }

    /// The `/` palette: every command of a session, then filtered as the name is
    /// typed; in one attached at an older Mac, the commands it can't run, greyed out with why.
    @MainActor func test29SlashPalette() throws {
        var app = launch("sessions")
        open(app, "shop")
        var field = composerField(app)
        XCTAssert(field.waitForExistence(timeout: 10))
        field.tap()
        field.typeText("/")
        XCTAssert(app.staticTexts[japanese ? "コマンド" : "Commands"].waitForExistence(timeout: 5))
        sleep(1)
        try check(app, "29-slash-palette")
        // The field has lost its placeholder: type into what has the focus.
        app.typeText("re")
        sleep(1)
        try check(app, "29b-slash-filtered")
        app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", japanese ? "スラッシュ review-pr" : "slash review-pr"))
            .firstMatch.tap()
        sleep(1)
        try check(app, "29c-slash-chosen")
        // The built-in ones, the app's own last.
        app.typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: 10))
        scrollPalette(app, times: 6)
        sleep(1)
        try check(app, "29g-slash-built-in")
        app = launch("old-mac")
        openMac(app, "Old Mac")
        tapSession(app, "my-app")
        field = composerField(app)
        XCTAssert(field.waitForExistence(timeout: 10))
        field.tap()
        field.typeText("/")
        sleep(2)
        // The built-in ones, below the session's own.
        scrollPalette(app, times: 3)
        sleep(1)
        try check(app, "29d-slash-disabled")
    }

    /// What `/btw` and `/diff` said, with `/compact` under way; above them, a command sent from
    /// here and what `/context` said.
    @MainActor func test29eCommandOutput() throws {
        let app = launch("commands")
        open(app, "shop")
        sleep(2)
        try check(app, "29e-command-output-compacting")
        app.swipeDown(velocity: .slow)
        sleep(1)
        try check(app, "29f-command-context")
    }

    /// Side chats: that one was answered, the menu, one with answers and one waiting for its
    /// answer, with the keyboard; one Codex is writing; one that failed; and none yet, during a
    /// turn, opened with `/btw`.
    @MainActor func test38SideChat() throws {
        let item = japanese ? "サイドチャット" : "Side Chat"
        // The menu's button, last in the bar (its name differs by language).
        @MainActor func menu(_ app: XCUIApplication) {
            sleep(1)
            let bar = app.navigationBars.firstMatch.buttons
            bar.element(boundBy: bar.count - 1).tap()
            sleep(1)
        }
        @MainActor func sheet(_ app: XCUIApplication) {
            menu(app)
            app.buttons[item].firstMatch.tap()
            XCTAssert(app.navigationBars[item].waitForExistence(timeout: 5))
            sleep(1)
        }
        var app = launch("side")
        open(app, "shop")
        sleep(1)
        try check(app, "38-side-answered")
        menu(app)
        try check(app, "38b-side-menu")
        app.buttons[item].firstMatch.tap()
        sleep(2)
        try check(app, "38c-side-chat")
        let field = app.descendants(matching: .any).matching(
            NSPredicate(format: "placeholderValue == %@", japanese ? "サイドチャットで質問" : "Ask a side question")).firstMatch
        XCTAssert(field.waitForExistence(timeout: 5))
        field.tap()
        field.typeText(japanese ? "そのテストは必要？" : "Is a test for it worth it?")
        sleep(1)
        try check(app, "38d-side-keyboard")
        app.buttons.matching(identifier: japanese ? "送信" : "Send").allElementsBoundByIndex.last { $0.isHittable }?.tap()
        sleep(1)
        try check(app, "38e-side-waiting")
        app = launch("side")
        open(app, "notes")
        sheet(app)
        try check(app, "38f-side-writing")
        app = launch("side")
        open(app, "docs")
        sheet(app)
        try check(app, "38g-side-failed")
        app = launch("side")
        open(app, "api-server")
        let composer = composerField(app)
        XCTAssert(composer.waitForExistence(timeout: 10))
        composer.tap()
        composer.typeText("/bt")
        sleep(1)
        try check(app, "38h-side-palette")
        app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", japanese ? "スラッシュ btw" : "slash btw"))
            .firstMatch.tap()
        XCTAssert(app.navigationBars[item].waitForExistence(timeout: 5))
        sleep(2)
        try check(app, "38i-side-empty")
        app = launch("voice")
        open(app, "shop")
        sheet(app)
        try check(app, "38j-side-dictation")
    }

    /// Scrolls the `/` palette's list up, found by its Built-in header once: as it scrolls, the
    /// header goes out of it.
    @MainActor private func scrollPalette(_ app: XCUIApplication, times: Int) {
        let list = app.scrollViews.containing(.staticText, identifier: japanese ? "組み込み" : "Built-in").firstMatch
        XCTAssert(list.waitForExistence(timeout: 5))
        let frame = list.frame
        let origin = app.coordinate(withNormalizedOffset: .zero)
        for _ in 0..<times {
            origin.withOffset(CGVector(dx: frame.midX, dy: frame.maxY - 20))
                .press(forDuration: 0.05, thenDragTo: origin.withOffset(CGVector(dx: frame.midX, dy: frame.minY + 10)))
        }
    }

    /// The composer in one line and once it is tapped, its mode button and that one's sheet:
    /// Claude Code's modes, then Codex's, in a session launched in its auto-review mode.
    @MainActor func test30Modes() throws {
        var app = launch("sessions")
        open(app, "shop")
        let mode = app.buttons[japanese ? "権限モード" : "Permission Mode"].firstMatch
        XCTAssert(composerField(app).waitForExistence(timeout: 10))
        XCTAssertFalse(mode.exists)
        sleep(1)
        try check(app, "30d-composer-one-line")
        composerField(app).tap()
        XCTAssert(mode.waitForExistence(timeout: 5))
        sleep(1)
        try check(app, "30e-composer-tapped")
        mode.tap()
        XCTAssert(app.navigationBars[japanese ? "モードを選択" : "Choose Mode"].waitForExistence(timeout: 5))
        sleep(1)
        try check(app, "30-mode-sheet-claude")
        app = launch("modes")
        open(app, "blog")
        let codexMode = app.buttons[japanese ? "権限モード" : "Permission Mode"].firstMatch
        XCTAssert(composerField(app).waitForExistence(timeout: 10))
        composerField(app).tap()
        XCTAssert(codexMode.waitForExistence(timeout: 5))
        sleep(1)
        try check(app, "30b-composer-codex-mode")
        codexMode.tap()
        XCTAssert(app.navigationBars[japanese ? "モードを選択" : "Choose Mode"].waitForExistence(timeout: 5))
        sleep(1)
        try check(app, "30c-mode-sheet-codex")
    }

    /// The session list's sections, with Ended open; what a row's swipe and menu offer (End,
    /// or Resume in Ended), End's confirmation while a turn runs and while none does, the
    /// screen that ends several, and a Mac with no session.
    @MainActor func test31Sections() throws {
        var app = launch("resume")
        openMac(app, "Studio Mac")
        sleep(1)
        try check(app, "31-sessions-sections")
        openEnded(app)
        app.swipeUp(velocity: .slow)
        sleep(1)
        try check(app, "31b-sessions-ended-open")

        app = launch("sessions")
        openMac(app, "Studio Mac")
        var row = sessionRow(app, "api-server")
        row.swipeLeft()
        sleep(1)
        try check(app, "31c-sessions-swipe-end")
        app.buttons[japanese ? "終了" : "End"].firstMatch.tap()
        sleep(1)
        try check(app, "31d-end-running")

        app = launch("sessions")
        openMac(app, "Studio Mac")
        row = sessionRow(app, "shop")
        row.press(forDuration: 1.2)
        sleep(1)
        try check(app, "31e-sessions-menu-end")
        app.buttons[japanese ? "終了" : "End"].firstMatch.tap()
        sleep(1)
        // Nothing is lost by it: no confirmation.
        XCTAssertFalse(app.staticTexts[japanese ? "このセッションを終了しますか？" : "End this session?"].exists)

        app = launch("sessions")
        openPage(app, "Studio Mac")
        let several = app.buttons[japanese ? "セッションを終了…" : "End Sessions…"].firstMatch
        for _ in 0..<8 where !reachable(several, app) { app.swipeUp(velocity: .slow) }
        several.tap()
        XCTAssert(app.navigationBars[japanese ? "セッションを終了" : "End Sessions"].waitForExistence(timeout: 5))
        sleep(1)
        try check(app, "31g-end-several")

        app = launch("sections")
        openMac(app, "Mac mini")
        sleep(1)
        try check(app, "31h-sessions-empty")
    }

    /// Ending what is open at the Mac: a session's confirmation, the screen of one ended while
    /// it is open there, and several at once, with two of one name told apart by their
    /// directories.
    @MainActor func test37EndOpenAtMac() throws {
        var app = launch("at-mac")
        openMac(app, "Studio Mac")
        let row = sessionRow(app, "shop")
        row.swipeLeft()
        sleep(1)
        app.buttons[japanese ? "終了" : "End"].firstMatch.tap()
        sleep(1)
        try check(app, "37-end-open-at-mac")

        app = launch("at-mac")
        openMac(app, "Studio Mac")
        openEnded(app)
        tapSession(app, "report")
        sleep(1)
        try check(app, "37b-ended-open-at-mac")
        app.buttons[japanese ? "再開" : "Resume"].firstMatch.tap()
        XCTAssert(app.navigationBars[japanese ? "再開" : "Resume"].waitForExistence(timeout: 5))
        sleep(1)
        try check(app, "37c-resume-open-at-mac")

        app = launch("at-mac")
        openPage(app, "Studio Mac")
        let several = app.buttons[japanese ? "セッションを終了…" : "End Sessions…"].firstMatch
        for _ in 0..<8 where !reachable(several, app) { app.swipeUp(velocity: .slow) }
        several.tap()
        XCTAssert(app.navigationBars[japanese ? "セッションを終了" : "End Sessions"].waitForExistence(timeout: 5))
        // The sessions behind the sheet have rows of these names too.
        let cell = { (text: String) in
            app.cells.containing(NSPredicate(format: "label CONTAINS %@", text)).allElementsBoundByIndex.first { $0.isHittable }
        }
        let name = japanese ? "テストを直す" : "Fix the tests"
        for place in ["work/api", "oss/api"] {
            // Name and directory are read as one.
            let row = app.descendants(matching: .any)
                .matching(NSPredicate(format: "label CONTAINS %@ AND label CONTAINS %@", name, place)).firstMatch
            XCTAssert(row.exists, place)
        }
        cell("oss/api")?.tap()
        cell("shop")?.tap()
        sleep(1)
        try check(app, "37d-end-several-same-name")
        app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", japanese ? "選択した項目を終了" : "End Selected")).firstMatch.tap()
        sleep(1)
        try check(app, "37e-end-several-open-at-mac")
    }

    /// A Mac with denrei 0.1.4: a session attached there has Disconnect, one started from the
    /// app has End, and one disconnected is in Ended.
    @MainActor func test36OldMac() throws {
        var app = launch("old-mac")
        openMac(app, "Old Mac")
        sleep(1)
        var row = sessionRow(app, "my-app")
        row.press(forDuration: 1.2)
        sleep(1)
        try check(app, "36b-old-mac-menu")
        app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.08)).tap()
        sleep(1)
        row.swipeLeft()
        sleep(1)
        try check(app, "36-old-mac-swipe")
        app.buttons[japanese ? "接続解除" : "Disconnect"].firstMatch.tap()
        sleep(1)
        try check(app, "36c-old-mac-disconnect")

        app = launch("old-mac")
        openMac(app, "Old Mac")
        openEnded(app)
        row = sessionRow(app, "playground")
        row.tap()
        sleep(1)
        try check(app, "36d-old-mac-ended")
    }

    /// Resuming: an ended session's swipe, menu, screen and Resume sheet; then New session's
    /// past conversations of the directory picked.
    @MainActor func test32Resume() throws {
        var app = launch("resume")
        let billing = japanese ? "請求書の税計算" : "Invoice tax"
        var row = endedRow(app, billing)
        row.press(forDuration: 1.2)
        sleep(1)
        try check(app, "32-sessions-resume-menu")
        app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.08)).tap()
        sleep(1)
        // The tap may have scrolled the list to its top.
        row = sessionRow(app, billing)
        row.tap()
        sleep(2)
        try check(app, "32c-session-ended-resume")
        app.buttons[japanese ? "再開" : "Resume"].firstMatch.tap()
        XCTAssert(app.navigationBars[japanese ? "再開" : "Resume"].waitForExistence(timeout: 5))
        sleep(1)
        try check(app, "32d-resume-sheet")

        app = launch("resume")
        row = endedRow(app, billing)
        row.swipeLeft()
        sleep(1)
        try check(app, "32b-sessions-resume-swipe")

        // One with settings of its own: it goes on with them.
        app = launch("resume")
        row = endedRow(app, "checkout")
        row.press(forDuration: 1.2)
        sleep(1)
        app.buttons[japanese ? "再開" : "Resume"].firstMatch.tap()
        XCTAssert(app.navigationBars[japanese ? "再開" : "Resume"].waitForExistence(timeout: 5))
        sleep(1)
        try check(app, "32f-resume-sheet-launched")
    }

    /// New session's choice of conversation: the form's row, the screen it opens (one open at
    /// the Mac in what denrei can't close, or in use, can't be picked), its search and next page, and the form with a
    /// past one picked.
    @MainActor func test34Conversations() throws {
        let app = launch("sessions")
        openMac(app, "Studio Mac")
        app.navigationBars.buttons[japanese ? "新規セッション" : "New Session"].firstMatch.tap()
        XCTAssert(app.staticTexts["my-app"].waitForExistence(timeout: 10))
        app.staticTexts["my-app"].firstMatch.tap()
        sleep(1)
        let row = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", japanese ? "会話" : "Conversation")).firstMatch
        for _ in 0..<8 where !(row.exists && row.isHittable) { app.swipeUp(velocity: .slow) }
        sleep(1)
        try check(app, "34-new-session")
        row.tap()
        XCTAssert(app.navigationBars[japanese ? "会話" : "Conversation"].waitForExistence(timeout: 5))
        sleep(1)
        try check(app, "34b-conversations")
        let more = app.buttons[japanese ? "さらに読み込む" : "Load More"].firstMatch
        for _ in 0..<12 where !(more.exists && more.isHittable) { app.swipeUp(velocity: .slow) }
        try check(app, "34c-conversations-end")
        more.tap()
        XCTAssert(more.waitForNonExistence(timeout: 5))
        let field = app.searchFields.firstMatch
        field.tap()
        field.typeText("v7")
        sleep(1)
        try check(app, "34d-conversations-search")
        let past = app.buttons.matching(NSPredicate(format: "label CONTAINS 'v7'")).firstMatch
        past.tap()
        XCTAssert(app.navigationBars[japanese ? "新規セッション" : "New Session"].waitForExistence(timeout: 5))
        sleep(1)
        try check(app, "34e-new-session-resumes")
        XCTAssert(row.label.contains("v7"))
        // Ones a terminal at the Mac has open: closed there for this, one that works after asking.
        for (en, ja, name) in [("Speed up the image", "画像のアップロード", "34f-new-session-open-at-mac"),
                               ("Test the retry", "支払いの再試行", "34g-new-session-works-at-mac")] {
            row.tap()
            let open = app.buttons.matching(NSPredicate(format: "label CONTAINS %@", japanese ? ja : en)).firstMatch
            XCTAssert(open.waitForExistence(timeout: 5))
            open.tap()
            XCTAssert(app.navigationBars[japanese ? "新規セッション" : "New Session"].waitForExistence(timeout: 5))
            sleep(1)
            try check(app, name)
        }
        app.navigationBars.buttons[japanese ? "起動" : "Launch"].firstMatch.tap()
        sleep(1)
        try check(app, "34h-new-session-stop-what-runs")
    }

    /// New session with a resume the Mac didn't answer: Change the Request picks its agent, its
    /// directory and its conversation again.
    @MainActor func test35UnansweredResume() throws {
        let app = launch("resume")
        openMac(app, "Studio Mac")
        app.navigationBars.buttons[japanese ? "新規セッション" : "New Session"].firstMatch.tap()
        XCTAssert(app.staticTexts["my-app"].waitForExistence(timeout: 10))
        let change = app.buttons[japanese ? "リクエストを変更" : "Change the Request"].firstMatch
        for _ in 0..<8 where !(change.exists && change.isHittable) { app.swipeUp(velocity: .slow) }
        try check(app, "35-unanswered-resume")
        change.tap()
        let row = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", japanese ? "会話" : "Conversation")).firstMatch
        for _ in 0..<8 where !(row.exists && row.isHittable) { app.swipeDown(velocity: .slow) }
        sleep(1)
        XCTAssert(row.label.contains("v7"), row.label)
        try check(app, "35b-unanswered-resume-changed")
        // Another directory gives it up.
        app.staticTexts["my-app"].firstMatch.tap()
        sleep(1)
        XCTAssertFalse(row.label.contains("v7"), row.label)
        // The sessions behind the sheet have one of that name too.
        app.staticTexts.matching(identifier: "api-server").allElementsBoundByIndex.first { $0.isHittable }?.tap()
        sleep(1)
        XCTAssertFalse(row.label.contains("v7"), row.label)
    }

    /// A launched Claude Code session open at the Mac: its row, and its screen with the Mac's
    /// turn and an instruction that waits; the session's menu, and Open on Mac's sheet with
    /// the command that opens it there.
    @MainActor func test33OpenAtMac() throws {
        var app = launch("at-mac")
        openMac(app, "Studio Mac")
        sleep(1)
        try check(app, "33-sessions-open-at-mac")
        tapSession(app, "shop")
        sleep(2)
        try check(app, "33b-session-open-at-mac")

        // The Claude app at the Mac answers in it, or has something of its own under way.
        // It works in the terminal, is to be closed there once done, or can't be closed from here.
        for (demo, name) in [("at-mac-app", "33f-session-claude-app-answers"),
                             ("at-mac-app-background", "33g-session-claude-app-background"),
                             ("at-mac-busy", "33h-session-works-at-mac"), ("at-mac-waits", "33j-session-once-mac-is-done"),
                             ("at-mac-suspended", "33k-session-suspended-at-mac"),
                             ("at-mac-several", "33l-session-in-two-terminals")] {
            app = launch(demo)
            open(app, "shop")
            sleep(1)
            try check(app, name)
            guard demo == "at-mac-busy" else { continue }
            app.buttons[japanese ? "ここで続ける…" : "Continue Here…"].firstMatch.tap()
            sleep(1)
            try check(app, "33i-stop-what-runs-at-mac")
        }

        app = launch("sessions")
        open(app, "shop")
        sleep(1)
        // The menu's button, last in the bar (its name differs by language).
        let bar = app.navigationBars.firstMatch.buttons
        bar.element(boundBy: bar.count - 1).tap()
        sleep(1)
        try check(app, "33c-session-menu-open-on-mac")
        app.buttons[japanese ? "Macで開く" : "Open on Mac"].firstMatch.tap()
        XCTAssert(app.navigationBars[japanese ? "Macで開く" : "Open on Mac"].waitForExistence(timeout: 5))
        sleep(1)
        try check(app, "33d-open-on-mac-sheet")

        // A Codex session on this Mac: open there and here at the same time.
        app = launch("modes")
        open(app, "blog")
        sleep(1)
        let menu = app.navigationBars.firstMatch.buttons
        menu.element(boundBy: menu.count - 1).tap()
        sleep(1)
        app.buttons[japanese ? "Macで開く" : "Open on Mac"].firstMatch.tap()
        XCTAssert(app.navigationBars[japanese ? "Macで開く" : "Open on Mac"].waitForExistence(timeout: 5))
        sleep(1)
        try check(app, "33e-open-on-mac-codex")
    }

    /// A Codex session whose conversation the ChatGPT app has open: its row and its card, a copy
    /// made with what was written, and what becomes of the original; New Session's past
    /// conversations and form; a copy that can't be made.
    @MainActor func test39Copy() throws {
        let copy = japanese ? "チャットを分岐" : "Continue in a Copy"
        func write(_ app: XCUIApplication) {
            let field = app.descendants(matching: .any).matching(
                NSPredicate(format: "placeholderValue == %@", japanese ? "分岐先への指示" : "Instruction for the copy")).firstMatch
            XCTAssert(field.waitForExistence(timeout: 5))
            field.tap()
            field.typeText("Add the author to each entry")
            sleep(1)
        }
        var app = launch("in-app")
        openMac(app, "Studio Mac")
        _ = sessionRow(app, "RSS")
        try check(app, "39-sessions-in-app")
        tapSession(app, "RSS")
        sleep(1)
        try check(app, "39b-session-in-app")
        write(app)
        try check(app, "39c-session-in-app-written")
        app.buttons[copy].firstMatch.tap()
        let made = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH 'Copy: '")).firstMatch
        XCTAssert(made.waitForExistence(timeout: 10))
        sleep(2)
        try check(app, "39d-copy")
        app.navigationBars.buttons.firstMatch.tap()
        sleep(1)
        openEnded(app)
        try check(app, "39e-sessions-copied")
        tapSession(app, "RSS")
        sleep(1)

        app = launch("archived")
        openMac(app, "Studio Mac")
        _ = sessionRow(app, "RSS")
        try check(app, "39l-sessions-archived")
        tapSession(app, "RSS")
        sleep(1)
        try check(app, "39m-session-archived")

        app = launch("in-app-busy")
        open(app, "RSS")
        sleep(1)
        try check(app, "39f-session-works-in-app")
        app.navigationBars.buttons.firstMatch.tap()
        tapSession(app, "infra")
        sleep(1)
        try check(app, "39g-session-in-another-codex")

        app = launch("in-app-fails")
        open(app, "RSS")
        write(app)
        app.buttons[copy].firstMatch.tap()
        XCTAssert(app.alerts.firstMatch.waitForExistence(timeout: 10))
        sleep(1)
        try check(app, "39h-copy-failed")
        app.alerts.buttons.firstMatch.tap()
        sleep(1)
        try check(app, "39i-copy-failed-kept")

        app = launch("in-app")
        openMac(app, "Studio Mac")
        app.navigationBars.buttons[japanese ? "新規セッション" : "New Session"].firstMatch.tap()
        XCTAssert(app.staticTexts["my-app"].waitForExistence(timeout: 10))
        app.buttons["Codex"].firstMatch.tap()
        sleep(2)
        app.staticTexts["my-app"].firstMatch.tap()
        let row = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", japanese ? "会話" : "Conversation")).firstMatch
        for _ in 0..<8 where !(row.exists && row.isHittable) { app.swipeUp(velocity: .slow) }
        sleep(1)
        row.tap()
        sleep(1)
        try check(app, "39j-conversations-in-app")
        app.buttons.matching(NSPredicate(format: "label CONTAINS %@", japanese ? "CDN" : "CDN")).firstMatch.tap()
        sleep(1)
        try check(app, "39k-new-session-read")
    }

    /// The row of a session in Ended, the section opened.
    @MainActor private func endedRow(_ app: XCUIApplication, _ name: String) -> XCUIElement {
        openMac(app, "Studio Mac")
        openEnded(app)
        return sessionRow(app, name)
    }

    /// Opens the Ended section of the session list shown.
    @MainActor private func openEnded(_ app: XCUIApplication) {
        let ended = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", japanese ? "終了済み" : "Ended")).firstMatch
        for _ in 0..<12 where !reachable(ended, app) { app.swipeUp(velocity: .slow) }
        // Once the list has stopped scrolling: a tap before only stops it.
        sleep(1)
        ended.tap()
        sleep(1)
    }

    /// The composer's field, by its placeholder: idle, or with a turn running.
    @MainActor private func composerField(_ app: XCUIApplication) -> XCUIElement {
        let placeholders = japanese ? ["指示を入力", "キューに追加する指示"] : ["Type an instruction", "Instruction to queue"]
        return app.descendants(matching: .any).matching(NSPredicate(format: "placeholderValue IN %@", placeholders)).firstMatch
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
        // For a look at how the words appear, recorded from outside.
        if environment["DENREI_TALK"] != nil { sleep(8) }
    }

    @MainActor func test10Launch() throws {
        let app = launch("sessions")
        openMac(app, "Studio Mac")
        app.navigationBars.buttons[japanese ? "新規セッション" : "New Session"].firstMatch.tap()
        XCTAssert(app.staticTexts["my-app"].waitForExistence(timeout: 10))
        try check(app, "10a-launch-directories")
        app.staticTexts["my-app"].firstMatch.tap()
        sleep(1)
        try check(app, "10-launch")
        let all = app.buttons[japanese ? "すべてのディレクトリ" : "All Directories"].firstMatch
        all.tap()
        XCTAssert(app.searchFields.firstMatch.waitForExistence(timeout: 5))
        sleep(1)
        try check(app, "10e-launch-all-directories")
        app.staticTexts["feed-reader"].firstMatch.tap()
        // In the form now, before the latest.
        XCTAssert(all.waitForExistence(timeout: 5) && app.staticTexts["feed-reader"].exists)
        sleep(1)
        try check(app, "10f-launch-other-directory")
    }

    /// New session for Codex: the AI Model picker with the models of its catalog, and the
    /// Effort picker with the levels of the model picked.
    @MainActor func test10bLaunchCodexModels() throws {
        let app = launch("sessions")
        openMac(app, "Studio Mac")
        app.navigationBars.buttons[japanese ? "新規セッション" : "New Session"].firstMatch.tap()
        XCTAssert(app.staticTexts["my-app"].waitForExistence(timeout: 10))
        app.buttons["Codex"].firstMatch.tap()
        app.staticTexts["my-app"].firstMatch.tap()
        let starting = { (label: String) in app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", label)).firstMatch }
        openGroup(app, starting(japanese ? "モデルと権限" : "Model and Permissions"))
        let model = starting(japanese ? "AIモデル" : "AI Model")
        for _ in 0..<4 where !reachable(model, app) { app.swipeUp(velocity: .slow) }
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
        openMac(app, "Studio Mac")
        app.navigationBars.buttons[japanese ? "新規セッション" : "New Session"].firstMatch.tap()
        XCTAssert(app.staticTexts["my-app"].waitForExistence(timeout: 10))
        app.buttons["Claude Code"].firstMatch.tap()
        app.staticTexts["my-app"].firstMatch.tap()
        let starting = { (label: String) in app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", label)).firstMatch }
        openGroup(app, starting(japanese ? "モデルと権限" : "Model and Permissions"))
        let model = starting(japanese ? "AIモデル" : "AI Model")
        for _ in 0..<4 where !reachable(model, app) { app.swipeUp(velocity: .slow) }
        model.tap()
        sleep(1)
        try check(app, "10d-launch-claude-models")
    }

    @MainActor func test11Settings() throws {
        let app = launch("sessions")
        openTab(app, "設定", "Settings")
        sleep(1)
        try check(app, "11-settings")
        // The other look than the simulator's, for the screens, a sheet and its menu too.
        let dark = look.contains("dark")
        let other = dark ? (japanese ? "ライト" : "Light") : (japanese ? "ダーク" : "Dark")
        let picker = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", japanese ? "外観" : "Appearance")).firstMatch
        picker.tap()
        sleep(1)
        try check(app, "11b-settings-appearance")
        app.buttons[other].firstMatch.tap()
        sleep(1)
        try check(app, "11c-settings-appearance-other")
        openTab(app, "セッション", "Sessions")
        sleep(1)
        try check(app, "11d-sessions-appearance-other")
        app.navigationBars.buttons[japanese ? "新規セッション" : "New Session"].firstMatch.tap()
        sleep(1)
        try check(app, "11e-sheet-appearance-other")
    }

    /// Many sessions, by state and by project (the `many` demo).
    @MainActor func test12ManySessions() throws {
        let app = launch("many")
        XCTAssert(chip(app, "Studio Mac").waitForExistence(timeout: 20))
        sleep(1)
        try check(app, "12-many")
        let by = app.buttons[japanese ? "区切り" : "Group By"].firstMatch
        by.tap()
        sleep(1)
        try check(app, "12b-many-menu")
        app.buttons[japanese ? "プロジェクト" : "Project"].firstMatch.tap()
        sleep(1)
        try check(app, "12c-many-projects")
        app.swipeUp()
        sleep(1)
        try check(app, "12d-many-projects-end")
    }

    /// The Macs in each state of their connection (the `connections` demo): their cards, the one
    /// list, and each Mac's page.
    @MainActor func test20Connections() throws {
        let app = launch("connections")
        XCTAssert(chip(app, "Studio Mac").waitForExistence(timeout: 20))
        sleep(1)
        try check(app, "20-sessions-states")
        openTab(app, "Mac", "Macs")
        sleep(1)
        try check(app, "20b-macs-states")
        for n in 1...3 {
            app.swipeUp(velocity: .slow)
            sleep(1)
            try check(app, "20c-macs-states-\(n)")
        }
    }

    /// Each Mac's page, by how it is connected.
    @MainActor func test22MacPages() throws {
        for (mac, name) in [
            ("Studio Mac", "22g-mac-connected"), ("Mac mini", "22h-mac-disk-low"),
            ("MacBook Air", "22-mac-connecting"), ("iMac", "22b-mac-looking"),
            ("Office Mac", "22c-mac-failed"), ("Home Mac", "22d-mac-local-only"),
            ("Old iMac", "22e-mac-outdated"), ("Lab Mac", "22f-mac-through-hub"),
        ] {
            let app = launch("connections")
            openPage(app, mac)
            sleep(1)
            try check(app, name)
        }
    }

    /// Where connecting failed, on each Mac's page (the `failures` demo).
    @MainActor func test23Failures() throws {
        for (n, mac) in ["Mac mini", "Studio Mac", "Office Mac", "iMac", "Lab Mac", "Old iMac"].enumerated() {
            let app = launch("failures")
            openPage(app, mac)
            sleep(1)
            try check(app, "23-mac-failure-\(n + 1)")
        }
    }

    /// A Mac named otherwise on its page: Rename, and the Macs and the sessions with the name.
    @MainActor func test21RenameMac() throws {
        let app = launch("many"), rename = japanese ? "名前を変更" : "Rename", new = japanese ? "会社のMac" : "Work Mac"
        openPage(app, "Mac mini")
        let row = app.buttons[rename].firstMatch
        for _ in 0..<8 where !reachable(row, app) { app.swipeUp(velocity: .slow) }
        sleep(1)
        try check(app, "21-mac-page-end")
        row.tap()
        let alert = app.alerts.firstMatch
        XCTAssert(alert.waitForExistence(timeout: 5))
        sleep(1)
        try check(app, "21b-mac-rename")
        let field = alert.textFields.firstMatch
        field.typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: 12) + new)
        alert.buttons[rename].tap()
        XCTAssert(app.navigationBars[new].waitForExistence(timeout: 5))
        app.navigationBars[new].buttons.firstMatch.tap()
        sleep(1)
        try check(app, "21c-macs-renamed")
        openTab(app, "セッション", "Sessions")
        sleep(1)
        try check(app, "21d-sessions-renamed")
    }

    /// The list while the Macs are connected to: with the sessions seen before, and with none yet.
    @MainActor func test25Connecting() throws {
        var app = launch("reconnecting")
        XCTAssert(chip(app, "Studio Mac").waitForExistence(timeout: 20))
        sleep(1)
        try check(app, "25-sessions-reconnecting")
        chip(app, "Studio Mac").tap()
        sleep(1)
        try check(app, "25a-sessions-reconnecting-picked")
        app = launch("connecting")
        XCTAssert(chip(app, "Studio Mac").waitForExistence(timeout: 20))
        sleep(1)
        try check(app, "25b-sessions-connecting")
        app = launch("connections")
        openMac(app, "Office Mac")
        sleep(1)
        try check(app, "25c-sessions-failed")
    }

    @MainActor func test24NoMac() throws {
        let app = launch("empty")
        XCTAssert(app.navigationBars.firstMatch.waitForExistence(timeout: 20))
        sleep(1)
        try check(app, "24-no-macs")
    }

    @MainActor func test25SettingsEnd() throws {
        let app = launch("sessions")
        openTab(app, "設定", "Settings")
        sleep(1)
        for _ in 0..<3 { app.swipeUp(velocity: .slow) }
        sleep(1)
        try check(app, "25-settings-about")
    }

    // MARK: Steps

    /// Opens a group of New session's form, below the directories.
    @MainActor private func openGroup(_ app: XCUIApplication, _ group: XCUIElement) {
        for _ in 0..<8 where !reachable(group, app) { app.swipeUp(velocity: .slow) }
        sleep(1)
        group.tap()
        sleep(1)
    }

    /// The Mac above the list of sessions, to see only its own.
    @MainActor private func chip(_ app: XCUIApplication, _ mac: String) -> XCUIElement { app.buttons[mac].firstMatch }

    /// Lists the sessions of one Mac.
    @MainActor private func openMac(_ app: XCUIApplication, _ mac: String) {
        XCTAssert(chip(app, "Studio Mac").waitForExistence(timeout: 20))
        let one = chip(app, mac), row = chip(app, "Studio Mac").frame.midY
        for _ in 0..<6 where !(one.exists && one.frame.maxX < app.frame.maxX) {
            let from = app.coordinate(withNormalizedOffset: .zero).withOffset(CGVector(dx: app.frame.maxX - 60, dy: row))
            from.press(forDuration: 0.05, thenDragTo: from.withOffset(CGVector(dx: -220, dy: 0)))
        }
        one.tap()
        XCTAssert(one.isSelected)
    }

    @MainActor private func openTab(_ app: XCUIApplication, _ ja: String, _ en: String) {
        // An iPad has its tabs at the top, in no tab bar that a test finds.
        let among = UIDevice.current.userInterfaceIdiom == .pad ? app.buttons : app.tabBars.buttons
        let tab = among[japanese ? ja : en].firstMatch
        XCTAssert(tab.waitForExistence(timeout: 20))
        tab.tap()
    }

    /// Opens a Mac's own page.
    @MainActor private func openPage(_ app: XCUIApplication, _ mac: String) {
        openTab(app, "Mac", "Macs")
        // One further down isn't there until the list is scrolled to it.
        let card = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", mac)).firstMatch
        _ = card.waitForExistence(timeout: 5)
        for _ in 0..<8 where !reachable(card, app) { app.swipeUp(velocity: .slow) }
        card.tap()
        XCTAssert(app.navigationBars[mac].waitForExistence(timeout: 10))
    }

    @MainActor private func launch(_ demo: String) -> XCUIApplication {
        let app = XCUIApplication()
        app.launchEnvironment["DENREI_DEMO_SCREENS"] = demo
        if let talk = environment["DENREI_TALK"] { app.launchEnvironment["DENREI_DEMO_TALK"] = talk }
        app.launchArguments = japanese
            ? ["-AppleLanguages", "(ja)", "-AppleLocale", "ja_JP"] : ["-AppleLanguages", "(en)", "-AppleLocale", "en_US"]
        if large {
            app.launchArguments += ["-UIPreferredContentSizeCategoryName", "UICTContentSizeCategoryAccessibilityXXXL"]
        }
        app.launch()
        return app
    }

    @MainActor private func open(_ app: XCUIApplication, _ session: String) {
        XCTAssert(chip(app, "Studio Mac").waitForExistence(timeout: 20))
        tapSession(app, session)
    }

    /// Scrolls to the session's row, named by its title or its directory: at the largest text
    /// size, few rows show at a time.
    @MainActor private func tapSession(_ app: XCUIApplication, _ session: String) {
        sessionRow(app, session).tap()
    }

    @MainActor private func sessionRow(_ app: XCUIApplication, _ session: String) -> XCUIElement {
        let row = app.buttons.matching(NSPredicate(format: "label CONTAINS %@", session)).firstMatch
        _ = row.waitForExistence(timeout: 3)
        for _ in 0..<12 where !reachable(row, app) { app.swipeUp(velocity: .slow) }
        return row
    }

    /// Whether it can be touched: one below the screen, or under the home indicator or the tabs, may
    /// count as hittable.
    @MainActor private func reachable(_ element: XCUIElement, _ app: XCUIApplication) -> Bool {
        element.exists && element.isHittable && element.frame.maxY < app.frame.maxY - (app.tabBars.firstMatch.exists ? 100 : 40)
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
