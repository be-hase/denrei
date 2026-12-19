#if DEBUG
import CryptoKit
import DenreiKit
import Foundation
import SwiftUI
import UserNotifications

/// Debug builds only: the app with made-up Macs and sessions, for screenshots and
/// accessibility checks in the simulator (DenreiScreens, ios/DenreiScreens/Screens.swift). Turned
/// on by `DENREI_DEMO_SCREENS` in the launch environment; nothing connects, and nothing is stored but
/// the notification's record and the Live Activity.
enum Demo: String {
    /// The Macs and their sessions.
    case sessions
    /// The six words of a pairing.
    case pairing
    /// An instruction with an image in the composer.
    case composer
    /// Dictation under way in every composer.
    case voice
    /// A Live Activity of the running session.
    case activity
    /// An approval's notification, as the extension shows it.
    case notification
    /// The running session thinking, with an instruction from here queued.
    case thinking

    #if targetEnvironment(simulator)
    static let current = ProcessInfo.processInfo.environment["DENREI_DEMO_SCREENS"].flatMap(Demo.init)
    #else
    /// Never on a device, where the app's stores hold a real Mac's records.
    static let current: Demo? = nil
    #endif

    /// What the people and the agents of the demo write, in the app's language.
    private static func say(_ en: String, _ ja: String) -> String {
        Bundle.main.preferredLocalizations.first == "ja" ? ja : en
    }

    static var dictated: String {
        say("Add a test for the empty cart, and ", "カートが空のときのテストを追加して、")
    }

    /// Fills `model` with the demo's Macs.
    @MainActor
    static func fill(_ model: AppModel) {
        guard let demo = current else { return }
        let keys = DeviceKeys(signer: P256.Signing.PrivateKey(), boxKey: P256.KeyAgreement.PrivateKey().publicKey)
        let studio = host("Studio Mac", keys)
        studio.demo(studioMessages(), path: .local)
        studio.demoAnswer = answer
        let mini = host("Mac mini", keys)
        mini.demo([welcome("Mac mini", [])], path: .internet("host/srflx"))
        let office = host("Office Mac", keys)
        office.demo(failed: ConnectionError.noAnswer)
        model.demo([studio, mini, office])
        switch demo {
        case .composer:
            guard let session = studio.sessions["claude:shop"] else { return }
            session.draft = say("The button is cut off on small screens, as in this image. Can you fix it?",
                                "小さい画面だと、この画像のようにボタンが切れます。直してください。")
            session.images.add(picture())
        case .activity:
            guard let session = studio.sessions["claude:api"] else { return }
            Task {
                try? await Task.sleep(for: .seconds(1))
                model.liveActivities.start(session, on: studio, byHand: true)
            }
        case .notification:
            Task { await notify(host: studio) }
        case .thinking:
            guard let session = studio.sessions["claude:api"] else { return }
            let text = say("Also add a test for an empty request body.", "空のリクエストボディのテストも追加して。")
            let queued = session.promptAttempt(text: text, attachments: [])
            session.promptHanded(queued)
            studio.demo([
                json(["t": "event", "s": "claude:api", "seq": 500, "at": now - 20_000, "kind": "tool.finished",
                      "tool_use_id": "t2", "ok": true, "excerpt": "test result: ok. 48 passed"]),
                json(["t": "event", "s": "claude:api", "seq": 501, "at": now - 10_000, "kind": "prompt.state",
                      "command_id": queued.commandID, "state": "queued", "position": 1]),
            ])
        case .sessions, .pairing, .voice:
            break
        }
    }

    // MARK: The Macs

    @MainActor
    private static func host(_ name: String, _ keys: DeviceKeys) -> HostConnection {
        HostConnection(
            host: PairedHost(key: P256.Signing.PrivateKey().publicKey, name: name,
                             boxKey: P256.KeyAgreement.PrivateKey().publicKey, discoveryKey: nil),
            keys: keys)
    }

    private static func json(_ object: [String: Any]) -> Data {
        (try? JSONSerialization.data(withJSONObject: object)) ?? Data()
    }

    private static let now = Date.now.unixMilliseconds

    private static func summary(
        _ id: String, _ agent: String, _ dir: String, turn: String = "idle", surface: String = "terminal",
        label: String? = nil, rc: Bool = true
    ) -> [String: Any] {
        var s: [String: Any] = [
            "id": id, "agent": agent, "cwd": "/Users/me/src/\(dir)", "surface": surface, "rc": rc, "status": "active",
            "turn": turn, "synced": true, "last_seq": 1000,
        ]
        if let label { s["label"] = label }
        if surface == "launched" { s["launch"] = ["id": "k3v9q2xa", "attach_hint": "claude attach 6f1e"] }
        return s
    }

    private static func welcome(_ name: String, _ sessions: [[String: Any]]) -> Data {
        json(["t": "welcome", "clock": now, "host": ["name": name, "version": "0.1.0"], "sessions": sessions])
    }

    private static func studioMessages() -> [Data] {
        let sessions = [
            summary("claude:login", "claude", "my-app", turn: "awaiting_approval", label: say("Login screen", "ログイン画面")),
            summary("codex:site", "codex", "website", turn: "awaiting_approval"),
            summary("claude:api", "claude", "api-server", turn: "running"),
            summary("claude:shop", "claude", "shop", surface: "launched"),
            summary("codex:notes", "codex", "notes", surface: "desktop"),
            summary("claude:old", "claude", "playground", rc: false),
        ]
        var seq = 0
        func event(_ s: String, _ kind: String, minutes: Double, _ fields: [String: Any]) -> Data {
            seq += 1
            return json(
                fields.merging([
                    "t": "event", "s": s, "seq": seq, "at": now - Int64(minutes * 60_000), "kind": kind,
                ]) { a, _ in a })
        }
        var out = [welcome("Studio Mac", sessions)]
        // An approval of a command, with what Allow for this session adds.
        out += [
            event("claude:login", "prompt.state", minutes: 6, ["command_id": "demo-login", "state": "delivered"]),
            event("claude:login", "message.user", minutes: 6, [
                "origin": "device", "command_id": "demo-login",
                "text": say("Run the login tests, and fix what fails.", "ログインのテストを実行して、失敗したら直して。"),
            ]),
            event("claude:login", "turn.updated", minutes: 6, ["state": "running", "gen": 4, "origin": "device"]),
            event("claude:login", "tool.started", minutes: 5, [
                "tool_use_id": "t1", "name": "Read", "summary": "Read /Users/me/src/my-app/Sources/Login/LoginView.swift",
                "input": ["file_path": "/Users/me/src/my-app/Sources/Login/LoginView.swift"],
            ]),
            event("claude:login", "tool.finished", minutes: 5, ["tool_use_id": "t1", "ok": true]),
            event("claude:login", "message.assistant", minutes: 1, [
                "final": false, "markdown": say("I'll run the login tests first.", "まずログインのテストを実行します。"),
            ]),
            event("claude:login", "approval.requested", minutes: 1, [
                "n": 9, "tool": "Bash", "summary": "Bash: Run the login tests",
                "input": ["command": "swift test --filter LoginTests --parallel 2>&1 | tail -n 40", "description": "Run the login tests"],
                "command": "swift test --filter LoginTests --parallel 2>&1 | tail -n 40", "cwd": "/Users/me/src/my-app",
                "options": ["allow", "allow_session", "deny"], "wait_until": now + 540_000, "displayable": true,
                "digest": "d1",
                "session_rules": [["type": "addRules", "behavior": "allow", "destination": "session",
                                   "rules": [["toolName": "Bash", "ruleContent": "swift test:*"]]]],
            ]),
        ]
        // An approval of an edit.
        out += [
            event("codex:site", "message.user", minutes: 12, [
                "origin": "pc", "text": say("Make the page title shorter.", "ページのタイトルを短くして。"),
            ]),
            event("codex:site", "approval.requested", minutes: 3, [
                "n": 4, "tool": "apply_patch", "summary": "apply_patch", "input": ["path": "index.html"],
                "diff": "--- a/index.html\n+++ b/index.html\n@@ -3,5 +3,5 @@\n <head>\n   <meta charset=\"utf-8\">\n-  <title>Welcome to our website</title>\n+  <title>Our website</title>\n   <link rel=\"stylesheet\" href=\"site.css\">\n </head>",
                "cwd": "/Users/me/src/website", "options": ["allow", "deny"], "wait_until": now + 400_000, "displayable": true,
                "digest": "d2",
            ]),
        ]
        // A turn that runs.
        out += [
            event("claude:api", "turn.updated", minutes: 2, ["state": "running", "gen": 7, "origin": "device"]),
            event("claude:api", "message.assistant", minutes: 2, [
                "final": false, "markdown": say("Adding the endpoint and its tests.", "エンドポイントとテストを追加しています。"),
            ]),
            event("claude:api", "tool.started", minutes: 1, [
                "tool_use_id": "t2", "name": "Bash", "summary": "Bash: Run all tests", "input": ["command": "cargo test --workspace", "description": "Run all tests"],
            ]),
        ]
        // A finished turn: Markdown, tool rows and a diff.
        out += [
            event("claude:shop", "message.user", minutes: 20, [
                "origin": "device", "text": say("The total is wrong when the cart has a discount.", "割引があるとカートの合計がおかしいので直して。"),
                "attachments": [["id": "aaaaaaaaaaaaaaaa", "mime": "image/jpeg", "bytes": 48_000, "width": 1170, "height": 2532,
                                 "thumb": picture().base64EncodedString()]],
            ]),
            event("claude:shop", "tool.started", minutes: 19, [
                "tool_use_id": "t3", "name": "Grep", "summary": "Grep discount", "input": ["pattern": "discount", "path": "src"],
            ]),
            event("claude:shop", "tool.finished", minutes: 19, ["tool_use_id": "t3", "ok": true, "excerpt": "src/cart.ts:12\nsrc/cart.ts:31"]),
            event("claude:shop", "tool.started", minutes: 18, [
                "tool_use_id": "t4", "name": "Edit", "summary": "Edit /Users/me/src/shop/src/cart.ts", "input": ["file_path": "/Users/me/src/shop/src/cart.ts"],
                "diff": "@@ -10,6 +10,7 @@\n export function total(cart: Cart): number {\n-  return cart.items.reduce((sum, i) => sum + i.price, 0) - cart.discount;\n+  const items = cart.items.reduce((sum, i) => sum + i.price * i.count, 0);\n+  return Math.max(0, items - cart.discount);\n }",
            ]),
            event("claude:shop", "tool.finished", minutes: 18, ["tool_use_id": "t4", "ok": true]),
            event("claude:shop", "tool.started", minutes: 17, [
                "tool_use_id": "t5", "name": "Bash", "summary": "Bash: npm test -- cart", "input": ["command": "npm test -- cart"],
            ]),
            event("claude:shop", "tool.finished", minutes: 16, [
                "tool_use_id": "t5", "ok": true, "excerpt": "Tests: 14 passed, 14 total",
            ]),
            event("claude:shop", "message.assistant", minutes: 15, [
                "final": true,
                "markdown": say(
                    """
                    ## Fixed the total

                    The total ignored how many of each item there are. Now:

                    - each price is multiplied by its **count**
                    - the total never goes below zero

                    ```ts
                    total({ items, discount: 500 }) // 1500
                    ```

                    | Case | Before | Now |
                    | --- | --- | --- |
                    | 2 items | 500 | 1500 |
                    | Big discount | -200 | 0 |

                    All 14 tests pass.
                    """,
                    """
                    ## 合計を修正しました

                    商品の個数が計算に入っていませんでした。修正後は次のようになります。

                    - 価格に**個数**を掛けます
                    - 合計は0より小さくなりません

                    ```ts
                    total({ items, discount: 500 }) // 1500
                    ```

                    | ケース | 修正前 | 修正後 |
                    | --- | --- | --- |
                    | 2個 | 500 | 1500 |
                    | 大きい割引 | -200 | 0 |

                    テストは14件すべて成功しました。
                    """),
            ]),
        ]
        out += [
            event("codex:notes", "message.assistant", minutes: 180, [
                "final": true, "markdown": say("The notes are sorted by date now.", "メモを日付順に並べました。"),
            ]),
            event("claude:old", "message.assistant", minutes: 1500, [
                "final": true, "markdown": say("Done.", "完了しました。"),
            ]),
            json(["t": "caught_up"]),
        ]
        return out
    }

    // MARK: Answers

    /// What the Mac answers to the commands the screens send by themselves.
    @MainActor
    private static func answer(_ op: Command.Op) -> CommandResult? {
        var data: [String: Any]?
        if case .launchCandidates = op {
            data = ["candidates": [("my-app", true, 0.1), ("api-server", true, 1), ("shop", true, 5), ("notes", false, 30)].map {
                ["name": $0.0, "path": "/Users/me/src/\($0.0)", "git": $0.1, "last_used": now - Int64($0.2 * 3_600_000)] as [String: Any]
            }]
        }
        if case .launchModels(.claude) = op {
            data = ["models": [("claude-opus-5-5", "Opus 5.5"), ("claude-fable-5-2", "Fable 5.2"),
                               ("claude-sonnet-5-5", "Sonnet 5.5"), ("claude-haiku-5-5", "Haiku 5.5")].map {
                ["model": $0.0, "name": $0.1, "efforts": ["low", "medium", "high", "xhigh", "max"]] as [String: Any]
            }]
        }
        if case .launchModels(.codex) = op {
            data = ["models": [
                ["model": "gpt-5.2-codex", "name": "GPT-5.2-Codex", "default_effort": "medium",
                 "efforts": ["low", "medium", "high", "xhigh", "persistent"]],
                ["model": "gpt-5.2", "name": "GPT-5.2", "default_effort": "medium", "efforts": ["low", "medium", "high", "xhigh"]],
                ["model": "gpt-5.1-codex-mini", "name": "GPT-5.1-Codex-Mini", "default_effort": "medium",
                 "efforts": ["medium", "high"]],
            ]]
        }
        guard let data else { return nil }
        return try? JSONDecoder().decode(CommandResult.self, from: json(["t": "result", "ok": true, "data": data]))
    }

    /// The approval's alert as the Mac seals it, shown as the notification extension does.
    @MainActor
    private static func notify(host: HostConnection) async {
        let center = UNUserNotificationCenter.current()
        guard (try? await center.requestAuthorization(options: [.alert, .sound])) == true else { return }
        let command = "swift test --filter LoginTests --parallel"
        let alert = json([
            "t": "alert", "id": Base64URL.encode(Data(repeating: 7, count: 16)), "kind": "approval", "s": "claude:login",
            "agent": "claude", "dir": "my-app", "level": "active", "title": "Claude · my-app needs approval",
            "body": "Bash: \(command)", "complete": true,
            "event": [
                "t": "event", "s": "claude:login", "seq": 900, "at": now, "kind": "approval.requested", "n": 9, "tool": "Bash",
                "summary": "Bash: \(command)", "input": ["command": command], "command": command, "cwd": "/Users/me/src/my-app",
                "options": ["allow", "allow_session", "deny"], "wait_until": now + 540_000, "displayable": true, "digest": "d1",
                "session_rules": [["type": "addRules", "behavior": "allow", "destination": "session",
                                   "rules": [["toolName": "Bash", "ruleContent": "swift test:*"]]]],
            ] as [String: Any],
        ])
        guard let content = AlertContent(json: alert) else { return }
        let shown = AlertPlan.present(content, host: host.host.id, now: unixNow(), approvalsOpenApp: false)
        let sealed = Data((0..<32).map { _ in UInt8.random(in: 0...255) })
        if let record = shown.record {
            try? AlertRecords(directory: SharedPaths.alerts).put(record, key: AlertRecords.key(sealed: sealed))
        }
        let note = UNMutableNotificationContent()
        note.title = shown.title
        note.body = shown.body
        note.categoryIdentifier = shown.category ?? ""
        note.userInfo = ["denrei": ["v": 1, "f": host.id, "s": Base64URL.encode(sealed)]]
        try? await center.add(UNNotificationRequest(
            identifier: "denrei.demo", content: note, trigger: UNTimeIntervalNotificationTrigger(timeInterval: 12, repeats: false)))
    }

    /// A picture drawn here: a phone's screen with a button cut off.
    private static func picture() -> Data {
        let size = CGSize(width: 240, height: 320)
        return UIGraphicsImageRenderer(size: size).jpegData(withCompressionQuality: 0.8) { context in
            UIColor.systemTeal.setFill()
            context.fill(CGRect(origin: .zero, size: size))
            UIColor.white.setFill()
            UIBezierPath(roundedRect: CGRect(x: 24, y: 40, width: 192, height: 120), cornerRadius: 14).fill()
            UIColor.systemOrange.setFill()
            UIBezierPath(roundedRect: CGRect(x: 120, y: 240, width: 200, height: 48), cornerRadius: 24).fill()
        }
    }
}

/// The pairing sheet at its six words.
struct DemoPairing: View {
    var body: some View {
        Color.clear.sheet(isPresented: .constant(true)) {
            NavigationStack {
                Form {
                    PairingWords(words: ["orbit", "velvet", "maple", "canyon", "lantern", "thimble"])
                    Section {
                        Button("Words match") {}
                        Button("Cancel", role: .cancel) {}
                    }
                }
                .navigationTitle("Pair a Mac")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) { Button("Close") {} }
                }
            }
        }
    }
}
#endif
