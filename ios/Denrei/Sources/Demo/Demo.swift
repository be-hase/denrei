#if DEBUG
import CryptoKit
import DenreiKit
import Foundation
import SwiftUI

/// Debug builds only: the app with made-up Macs and sessions, for screenshots and
/// accessibility checks in the simulator (DenreiScreens, ios/DenreiScreens/Screens.swift). Turned
/// on by `DENREI_DEMO_SCREENS` in the launch environment; nothing connects, and nothing is stored.
enum Demo: String {
    /// The Macs and their sessions.
    case sessions
    /// The same without the docs session: every section of the list fits on an iPhone's screen.
    case sections
    /// Many sessions, several in each project.
    case many
    /// Macs that can't be connected to, each for another reason.
    case failures
    /// The six words of a pairing.
    case pairing
    /// An instruction with an image in the composer.
    case composer
    /// Dictation under way in every composer.
    case voice
    /// The running session thinking, with an instruction from here queued.
    case thinking
    /// A Mac in each state of its connection, and one being removed from.
    case connections
    /// The app is back in front: every Mac is being connected to again.
    case reconnecting
    /// The app was just started: two Macs are being connected to, and nothing is known of them yet.
    case connecting
    /// No Mac paired.
    case empty
    /// A Codex session in its auto-review mode, besides the others.
    case modes
    /// Slash commands in the shop session: one sent from here, what `/context` said, and
    /// `/compact` under way.
    case commands
    /// Replies that name a page and an image on the Mac.
    case files
    /// The same, with three images.
    case images
    /// Side chats: one answered while its sheet was closed (shop), one being written (the Codex
    /// notes), one that failed (docs); none yet in the others.
    case side
    /// A closed session whose conversation can be resumed, besides the others, and a resume
    /// asked for in New Session that the Mac didn't answer.
    case resume
    /// The shop session open at the Mac, so instructions wait for it to be closed there; one
    /// ended while it is; and two sessions of one name.
    case atMac = "at-mac"
    /// It works in the terminal; it is to be closed there once it is done; it is suspended there;
    /// it is open in two terminals.
    case atMacBusy = "at-mac-busy"
    case atMacWaits = "at-mac-waits"
    case atMacSuspended = "at-mac-suspended"
    case atMacSeveral = "at-mac-several"
    /// The shop session while the Claude app at the Mac answers in it, or has something of its
    /// own under way.
    case atMacApp = "at-mac-app"
    case atMacAppBackground = "at-mac-app-background"
    /// The API session after a Stop, with what goes on in its background; and what the Mac
    /// started in a Codex session.
    case tasks
    /// Besides the others, a Codex session whose conversation the ChatGPT app has open: idle there,
    /// with a turn of it running (another Codex, for one more session), and where Codex refuses the
    /// copy. Continue in a Copy makes one, but for the last.
    case inApp = "in-app"
    case inAppBusy = "in-app-busy"
    case inAppFails = "in-app-fails"
    /// The same session, its conversation archived.
    case archived = "archived"
    /// Besides the others, a Mac with denrei 0.1.4: sessions attached there with its commands,
    /// one of them disconnected, and one started from the app.
    case oldMac = "old-mac"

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
        Settings.shared.sessionsByProject = false
        Settings.shared.appearance = .system
        switch demo {
        case .many: return many(model)
        case .failures: return failures(model)
        case .empty: return
        case .connecting:
            let hosts = ["Studio Mac", "Mac mini"].map(host)
            for host in hosts { host.demo(connecting: .offered, for: 2) }
            return model.demo(hosts)
        case .connections: return connections(model)
        default: break
        }
        let studio = host("Studio Mac")
        studio.demo(studioMessages(shop: demo.shopAtMac, docs: demo != .sections), path: .local)
        studio.demoAnswer = answer
        let mini = host("Mac mini")
        mini.demo([welcome("Mac mini", demo == .sections ? [] : [
            summary("claude:feeds", "claude", "feed-reader", turn: "running", title: say("Import OPML files", "OPMLの取り込み")),
            summary("codex:backup", "codex", "backup", title: say("Nightly backup script", "夜間バックアップのスクリプト")),
        ])], path: .internet("host/srflx"))
        if demo != .sections {
            mini.demo([said("claude:feeds", say("Reading the folders of the file.", "ファイルのフォルダを読み込んでいます。"), 90_000),
                       said("codex:backup", say("The script runs at 3 every night.", "毎晩3時に動くようにしました。"), 5_400_000)],
                      path: .internet("host/srflx"))
        }
        mini.demoAnswer = answer
        let office = host("Office Mac")
        office.demo([welcome("Office Mac", demo == .sections ? [] : [
            summary("claude:report", "claude", "reports", title: say("Quarterly charts", "四半期のグラフ")),
        ])])
        if demo != .sections {
            office.demo([said("claude:report", say("Three charts are in `charts/`.", "`charts/` に3つのグラフを作りました。"), 9_000_000)])
        }
        office.demo(failed: ConnectionFailed("no_answer"))
        model.demo([studio, mini, office])
        switch demo {
        case .reconnecting:
            studio.demo(connecting: nil, for: 1)
            mini.demo(connecting: .offered, for: 2)
            office.demo(connecting: .offered, for: 2)
        case .oldMac:
            let old = host("Old Mac")
            old.demo(oldMessages(), path: .local)
            old.demoAnswer = oldAnswer
            model.demo([studio, mini, office, old])
        case .composer:
            guard let session = studio.sessions[shop] else { return }
            session.draft = say("The button is cut off on small screens, as in this image. Can you fix it?",
                                "小さい画面だと、この画像のようにボタンが切れます。直してください。")
            session.images.add(picture())
        case .thinking:
            guard let session = studio.sessions["claude:api"] else { return }
            let text = say("Also add a test for an empty request body.", "空のリクエストボディのテストも追加して。")
            guard let queued = session.promptAttempt(text: text, attachments: []) else { return }
            session.promptHanded(queued)
            studio.demo([
                json(["t": "event", "s": "claude:api", "seq": 500, "at": now - 20_000, "kind": "tool.finished",
                      "tool_use_id": "t2", "ok": true, "excerpt": "test result: ok. 48 passed"]),
                json(["t": "event", "s": "claude:api", "seq": 501, "at": now - 10_000, "kind": "prompt.state",
                      "command_id": queued.commandID, "state": "queued", "position": 1]),
            ])
        case .sessions:
            // An instruction the Mac refused after it was queued: its row says why, with Send
            // Again.
            guard let session = studio.sessions["claude:docs"] else { return }
            let text = say("Also add an example for each endpoint, with the request and the response.",
                           "各エンドポイントに、リクエストとレスポンスの例も追加して。")
            guard let refused = session.promptAttempt(text: text, attachments: []) else { return }
            session.promptHanded(refused)
            session.promptSettled(refused)
            studio.demo([
                json(["t": "event", "s": "claude:docs", "seq": 500, "at": now - 120_000, "kind": "prompt.state",
                      "command_id": refused.commandID, "state": "rejected", "reason": "20 instructions are already waiting",
                      "detail": ["code": "queue_full", "waiting": 20]]),
            ], path: .local)
        case .commands:
            studio.demo(commandsMessages())
        case .files:
            studio.demo(filesMessages(images: ["chart.png"]))
        case .images:
            studio.demo(filesMessages(images: ["chart.png", "by-week.png", "by-product.png"]))
        case .side:
            studio.demo(sideMessages())
        case .tasks:
            studio.demo(tasksMessages())
        case .modes:
            let s = "codex:blog"
            studio.demo([
                json(summary(s, "codex", "blog",
                             settings: ["model": "gpt-5.2-codex", "effort": "medium", "mode": "auto"])
                    .merging(["t": "event", "s": s, "seq": 1, "at": now - 600_000, "kind": "session.updated"]) { a, _ in a }),
                json(["t": "event", "s": s, "seq": 2, "at": now - 540_000, "kind": "message.user", "origin": "device",
                      "text": say("Add an RSS feed.", "RSSフィードを追加して。")]),
                json(["t": "event", "s": s, "seq": 3, "at": now - 300_000, "kind": "message.assistant", "final": true,
                      "markdown": say("Added `feed.xml`, built from the posts' front matter.",
                                      "記事のフロントマターから `feed.xml` を作るようにしました。")]),
            ])
        case .resume:
            studio.launching.keep(unanswered: LaunchRequest(
                agent: .codex, candidate: LaunchCandidate(name: "api-server", path: "/Users/me/src/api-server", lastUsed: 0, git: true),
                worktree: false, prompt: say("Now the tests.", "次はテストをお願い。"),
                resume: "first-5", resumeTitle: say("Upgrade the router to v7", "ルーターをv7に上げる")))
            let s = "claude:7c2e41d0-billing"
            var closed = summary(s, "claude", "billing", title: say("Invoice tax", "請求書の税計算"), rc: false,
                                 held: "released")
            closed["status"] = "closed"
            // One with settings of its own.
            let l = "claude:9d1b07aa-checkout"
            var launched = summary(l, "claude", "checkout", rc: false,
                                   settings: ["model": "claude-opus-5-5", "effort": "high", "mode": "acceptEdits"],
                                   held: "released")
            launched["status"] = "closed"
            studio.demo([
                json(launched.merging([
                    "t": "event", "s": l, "seq": 1, "at": now - 10_800_000, "kind": "session.updated",
                ]) { a, _ in a }),
                json(closed.merging([
                    "t": "event", "s": s, "seq": 1, "at": now - 7_200_000, "kind": "session.updated",
                ]) { a, _ in a }),
                json(["t": "event", "s": s, "seq": 2, "at": now - 7_500_000, "kind": "message.user", "origin": "device",
                      "text": say("Add tax to the invoice total.", "請求書の合計に税を加えて。")]),
                json(["t": "event", "s": s, "seq": 3, "at": now - 7_300_000, "kind": "message.assistant", "final": true,
                      "markdown": say("Done: `total()` now adds the tax rate of the invoice's region.",
                                      "対応しました。`total()` が請求書の地域の税率を加えるようにしました。")]),
            ])
        case .atMac, .atMacBusy, .atMacWaits, .atMacSuspended, .atMacSeveral, .atMacApp, .atMacAppBackground:
            // A turn said in the terminal at the Mac, shown as the Mac's, then an instruction
            // from here that waits for the conversation to be closed there.
            guard let session = studio.sessions[shop] else { return }
            let text = say("Then add a test for an expired coupon.", "期限切れのクーポンのテストも追加して。")
            guard let queued = session.promptAttempt(text: text, attachments: []) else { return }
            session.promptHanded(queued)
            let left = "claude:5f0c93be-report"
            let more = [
                summary("claude:fix-work", "claude", "work/api", title: say("Fix the tests", "テストを直す")),
                summary("claude:fix-oss", "claude", "oss/api", title: say("Fix the tests", "テストを直す")),
                summary(left, "claude", "report", title: say("Monthly report", "月次レポート"), rc: false, held: "mac",
                        mac: ["place": "terminal", "state": "idle", "take_over": true, "hold": "h4"]),
            ]
            studio.demo(more.map { s in
                json(s.merging(["t": "event", "s": s["id"] ?? "", "seq": 1, "at": now - 5_400_000, "kind": "session.updated"]) { a, _ in a })
            } + [
                json(["t": "event", "s": left, "seq": 2, "at": now - 5_400_000, "kind": "message.assistant", "final": true,
                      "markdown": say("The report is in `report.md`.", "レポートを `report.md` に書きました。")]),
                json(["t": "event", "s": left, "seq": 3, "at": now - 5_300_000, "kind": "session.disconnected", "by": "device",
                      "reason": "ended from iPhone", "detail": ["code": "ended_from", "device": "iPhone"]]),
                json(["t": "event", "s": shop, "seq": 700, "at": now - 240_000, "kind": "message.user", "origin": "pc",
                      "text": say("Does the discount apply before or after tax?", "割引は税の前と後のどちらに適用される？")]),
                json(["t": "event", "s": shop, "seq": 701, "at": now - 200_000, "kind": "message.assistant", "final": true,
                      "markdown": say("Before tax: `total()` subtracts the discount, and `tax()` works on what is left.",
                                      "税の前です。`total()` が割引を引き、残りに `tax()` が税をかけます。")]),
                json(["t": "event", "s": shop, "seq": 702, "at": now - 60_000, "kind": "prompt.state",
                      "command_id": queued.commandID, "state": "queued", "position": 1,
                      "reason": "queued; it waits for the Mac",
                      "detail": ["code": demo == .atMacApp || demo == .atMacAppBackground ? "queued_for_claude_app" : "queued_at_mac"]]),
            ])
        case .inApp, .inAppBusy, .inAppFails, .archived:
            let busy = demo == .inAppBusy
            studio.demo(feedMessages(state: demo == .archived ? nil : busy ? "busy" : "idle", other: busy))
            studio.demoAnswer = { [weak studio] op in
                guard case .launchStart(_, _, _, let prompt, _, _, _, _, true, _) = op else { return answer(op) }
                Task {
                    try? await Task.sleep(for: .seconds(1.5))
                    studio?.demo(demo == .inAppFails ? [copyLaunch("failed")] : copyMessages(prompt ?? ""), path: .local)
                }
                return try? JSONDecoder().decode(
                    CommandResult.self, from: json(["t": "result", "ok": true, "data": ["launch": "k5c2q7copy"]]))
            }
        case .sections, .many, .failures, .pairing, .voice, .connections, .reconnecting, .connecting, .empty:
            break
        }
    }

    private static let feed = "codex:019b2c4d-0000-7000-8000-00000000feed"
    private static let feedCopy = "codex:019b2c4d-0000-7000-8000-00000000c0de"
    private static var feedTitle: String { say("Add an RSS feed to the blog", "ブログにRSSフィードを追加") }
    private static var feedCopyTitle: String { "Copy: " + feedTitle }

    /// What was said in the blog session, from `seq` on, as `origin`'s.
    private static func feedTurns(_ s: String, _ seq: Int, origin: String) -> [Data] {
        [
            json(["t": "event", "s": s, "seq": seq, "at": now - 5_400_000, "kind": "message.user", "origin": origin,
                  "text": say("Add an RSS feed with the latest 20 posts.", "最新20件の記事のRSSフィードを追加して。")]),
            json(["t": "event", "s": s, "seq": seq + 1, "at": now - 5_300_000, "kind": "message.assistant", "final": true,
                  "markdown": say("Done: `/feed.xml` lists the latest 20 posts, and each page links to it.",
                                  "追加しました。`/feed.xml` に最新20件の記事が並び、各ページからリンクしています。")]),
        ]
    }

    /// The blog session, whose conversation the ChatGPT app has open, and with `other` one that
    /// another Codex has.
    /// `state`: what the ChatGPT app does in it; nil, archived.
    private static func feedMessages(state: String?, other: Bool) -> [Data] {
        let app: [String: Any]? = state.map { ["place": "codex_app", "state": $0, "app": "ChatGPT", "copy": true] }
        var blog = summary(feed, "codex", "blog", title: feedTitle,
                                settings: ["model": "gpt-5.2-codex", "effort": "medium", "mode": "manual"],
                                mac: app)
        if state == nil, var launch = blog["launch"] as? [String: Any] {
            launch["archived"] = true
            blog["launch"] = launch
        }
        var out = [json(blog.merging(["t": "event", "s": feed, "seq": 1, "at": now - 5_000_000, "kind": "session.updated"]) { a, _ in a })]
        out += feedTurns(feed, 2, origin: "device")
        if other {
            let s = "codex:019b2c4d-0000-7000-8000-00000000beef"
            out.append(json(summary(s, "codex", "infra", title: say("Clean up the old backups", "古いバックアップの整理"),
                                    mac: ["place": "codex", "state": "idle", "copy": true])
                .merging(["t": "event", "s": s, "seq": 1, "at": now - 5_100_000, "kind": "session.updated"]) { a, _ in a }))
        }
        return out
    }

    private static func copyLaunch(_ state: String) -> Data {
        var e: [String: Any] = ["t": "event", "s": "", "seq": 900, "at": now, "kind": "launch.updated", "launch": "k5c2q7copy",
                                "agent": "codex", "path": "/Users/me/src/blog", "worktree": false, "state": state, "device": "iPhone"]
        if state == "failed" {
            e["reason"] = "the conversation is still in its first turn, so there is nothing to copy yet; try again once that is done"
            e["detail"] = ["code": "copy_nothing_yet"]
        } else {
            e["session"] = feedCopy
        }
        return json(e)
    }

    /// The copy of the blog session, made with instruction `prompt`, and the end of the original's.
    private static func copyMessages(_ prompt: String) -> [Data] {
        let settings: [String: Any] = ["model": "gpt-5.2-codex", "effort": "medium", "mode": "manual"]
        func event(_ s: String, _ seq: Int, _ kind: String, _ fields: [String: Any]) -> Data {
            json(fields.merging(["t": "event", "s": s, "seq": seq, "at": Date.now.unixMilliseconds, "kind": kind]) { a, _ in a })
        }
        var copy = summary(feedCopy, "codex", "blog", turn: prompt.isEmpty ? "idle" : "running", title: feedCopyTitle, settings: settings)
        copy["launch"] = ["id": "k5c2q7copy", "settings": settings]
        var out = [
            event(feedCopy, 1, "session.updated", copy),
            copyLaunch("bound"),
            event(feedCopy, 2, "session.connected", ["by": "device"]),
            event(feedCopy, 3, "notice", ["level": "info", "code": "session.copied", "text": "This is a copy.",
                                          "detail": ["code": "copied", "title": feedTitle]]),
        ]
        out += feedTurns(feedCopy, 4, origin: "pc")
        if !prompt.isEmpty {
            out += [
                event(feedCopy, 6, "message.user", ["origin": "device", "text": prompt]),
                event(feedCopy, 7, "turn.updated", ["state": "running", "gen": 1, "origin": "device"]),
            ]
        }
        out += [
            event(feed, 6, "session.disconnected", [
                "by": "device", "reason": "it goes on in the copy", "detail": ["code": "continued_in_copy", "title": feedCopyTitle],
            ]),
            event(feed, 7, "session.updated", summary(feed, "codex", "blog", title: feedTitle, rc: false, settings: settings)),
        ]
        return out
    }

    /// Studio Mac on the local network, a hub; Mac mini over the internet; Lab Mac (local
    /// network only) through Studio Mac; MacBook Air connecting, waiting for its answer; iMac
    /// still looked for; Office Mac failed; Mac Pro not tried yet; Home Mac (local network
    /// only, its hub link off) away; Old iMac to update; and an old MacBook being told of its
    /// unpairing.
    @MainActor
    private static func connections(_ model: AppModel) {
        let few = [
            summary("claude:a", "claude", "my-app", label: say("Login screen", "ログイン画面")),
            summary("codex:b", "codex", "notes"),
        ]
        let studio = host("Studio Mac")
        studio.demo([welcome("Studio Mac", few, ["hub": true, "addrs": ["192.168.1.10:7300"]])], path: .local)
        let mini = host("Mac mini")
        mini.demo([welcome("Mac mini", [])], path: .internet("host/srflx"))
        used(studio)
        used(mini, free: 41, busy: true)
        let lab = host("Lab Mac")
        lab.demo([welcome("Lab Mac", few, ["internet": false, "addrs": ["192.168.1.30:7300"]])])
        lab.demo(throughHub: "Studio Mac")
        used(lab, free: 9, busy: true, battery: (0.07, false, false))
        let air = host("MacBook Air")
        air.demo([welcome("MacBook Air", few)])
        air.demo(connecting: .noAnswerYet, for: 24)
        let imac = host("iMac")
        imac.demo([welcome("iMac", few)])
        imac.demo(connecting: nil, for: 3)
        let office = host("Office Mac")
        office.demo([welcome("Office Mac", few)])
        office.demo(failed: ConnectionFailed("no_answer"))
        let pro = host("Mac Pro")
        pro.demo([welcome("Mac Pro", few)])
        pro.demoOffline()
        let home = host("Home Mac")
        home.demo([welcome("Home Mac", few, ["internet": false, "addrs": ["10.0.0.5:7300"]])])
        home.demoOffline()
        let old = host("Old iMac")
        old.demo([welcome("Old iMac", [])])
        old.demo(outdated: .mac)
        let hosts = [studio, mini, lab, air, imac, office, pro, home, old]
        model.demo(hosts)
        model.demo(unpairing: [PendingUnpairing(id: "demo-unpairing", name: "MacBook Pro")])
    }

    // MARK: The Macs

    @MainActor
    private static func host(_ name: String) -> HostConnection {
        HostConnection(
            host: PairedHost(key: P256.Signing.PrivateKey().publicKey, name: name,
                             boxKey: P256.KeyAgreement.PrivateKey().publicKey, discoveryKey: nil))
    }

    /// A Mac for each place where connecting fails.
    @MainActor private static func failures(_ model: AppModel) {
        let all: [(mac: String, code: String, hub: String?)] = [
            ("Mac mini", "relay", nil), ("Studio Mac", "relay_offline", nil), ("Office Mac", "no_direct_path", nil),
            ("iMac", "not_found", nil), ("Lab Mac", "relay_offline", "Studio Mac"), ("Old iMac", "hub_unreachable", "Studio Mac"),
        ]
        model.demo(all.map {
            let mac = host($0.mac)
            mac.demo(failed: ConnectionFailed($0.code), hub: $0.hub)
            return mac
        })
    }

    /// The one reply of a session, `ago` ms before.
    @MainActor private static func many(_ model: AppModel) {
        let macs = [host("Studio Mac"), host("Mac mini"), host("Office Mac")]
        for (n, mac) in macs.enumerated() {
            let its = work.filter { $0.mac == n }
            mac.demo([welcome(mac.hostName, its.map {
                summary($0.id, String($0.id.prefix { $0 != ":" }), $0.dir, turn: $0.turn, title: $0.title)
            })] + its.map { said($0.id, $0.line, $0.minutes * 60_000) }, path: n == 0 ? .local : .internet("host/srflx"))
            mac.demoAnswer = answer
        }
        macs[2].demo(failed: ConnectionFailed("no_answer"))
        model.demo(macs)
    }

    /// The sessions of `many`, with the Mac of each.
    private static let work: [(id: String, dir: String, turn: String, minutes: Int64, title: String, line: String, mac: Int)] = [
        ("claude:login", "my-app", "awaiting_approval", 1, say("Fix the login tests", "ログイン画面のテストを直す"), say("I'll run the login tests first.", "まずログインのテストを実行します。"), 0),
        ("codex:site", "website", "awaiting_approval", 3, say("Shorter page title", "ページタイトルの短縮"), say("Two titles would fit.", "候補は2つあります。"), 0),
        ("claude:api", "api-server", "running", 1, say("Discount endpoint", "割引のエンドポイント"), say("Adding the endpoint and its tests.", "エンドポイントとテストを追加しています。"), 0),
        ("claude:feeds", "feed-reader", "running", 1, say("Import OPML files", "OPMLの取り込み"), say("Reading the folders of the file.", "ファイルのフォルダを読み込んでいます。"), 1),
        ("codex:lazy", "website", "running", 4, say("Load images late", "画像の遅延読み込み"), say("Going through the list pages.", "一覧ページから順に置き換えています。"), 0),
        ("claude:update", "my-app", "idle", 12, say("Use the new endpoint in the app", "新しいエンドポイントに合わせてアプリを更新"), say("The app uses the new endpoint.", "新しいエンドポイントに切り替えました。"), 0),
        ("claude:total", "api-server", "idle", 15, say("Cart total with a discount", "割引があるときの合計"), say("Fractions are rounded down.", "端数は切り捨てにしました。"), 0),
        ("claude:dark", "my-app/.claude/worktrees/calm-river", "idle", 40, say("Colors in dark mode", "ダークモードの色"), say("Two places in the settings are fixed.", "設定画面の2か所を直しました。"), 0),
        ("codex:deps", "api-server", "idle", 65, say("Update the dependencies", "依存ライブラリの更新"), say("All tests pass.", "テストはすべて通っています。"), 0),
        ("claude:badge", "feed-reader", "idle", 125, say("Badge with unread items", "未読件数のバッジ"), say("It shows 99+ at most.", "件数は最大99+で表示します。"), 1),
        ("claude:form", "website", "idle", 185, say("Contact form", "問い合わせフォーム"), say("Added the page after sending.", "送信後の画面を追加しました。"), 0),
        ("claude:start", "my-app", "idle", 310, say("Faster start", "起動を速くする"), say("It starts about 40% faster.", "起動時間が約4割短くなりました。"), 0),
        ("codex:sort", "feed-reader", "idle", 1500, say("Order of search results", "検索の並び順"), say("The newest come first.", "新しい順に並ぶようにしました。"), 1),
        ("claude:readme", "api-server", "idle", 1600, say("Tidy up the README", "READMEの整理"), say("The steps are three now.", "手順を3つにまとめました。"), 0),
    ]

    private static func said(_ session: String, _ text: String, _ ago: Int64) -> Data {
        json(["t": "event", "s": session, "seq": 1, "at": now - ago, "kind": "message.assistant", "final": true, "markdown": text])
    }

    private static func json(_ object: [String: Any]) -> Data {
        (try? JSONSerialization.data(withJSONObject: object)) ?? Data()
    }

    private static let now = Date.now.unixMilliseconds

    /// The shop session: Claude Code's session id follows the agent.
    private static let shop = "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c"

    private static func summary(
        _ id: String, _ agent: String, _ dir: String, turn: String = "idle", surface: String = "launched",
        label: String? = nil, title: String? = nil, rc: Bool = true, more: [String: Any] = [:], settings: [String: Any]? = nil,
        restart: String? = nil, held: String? = "daemon", mac: [String: Any]? = nil
    ) -> [String: Any] {
        var s: [String: Any] = [
            "id": id, "agent": agent, "cwd": "/Users/me/src/\(dir)", "surface": surface, "rc": rc, "status": "active",
            "turn": turn, "synced": true, "last_seq": 1000,
        ]
        if let label { s["label"] = label }
        if let title { s["title"] = title }
        if surface == "launched" {
            var launch: [String: Any] = ["id": "k3v9q2xa-\(dir)", "attach_hint": hint(agent)]
            // Where a Claude Code conversation is: the Mac's denrei runs it, as a rule.
            if agent == "claude", let held { launch["held"] = held }
            if let mac { launch["mac"] = mac }
            if let settings { launch["settings"] = settings }
            if let restart { launch["restarting"] = true; launch["restart_reason"] = restart }
            s["launch"] = launch
        }
        s.merge(more) { a, _ in a }
        return s
    }

    /// What has the shop session at the Mac, if anything does.
    private var shopAtMac: [String: Any]? {
        switch self {
        case .atMac: ["place": "terminal", "state": "idle", "take_over": true, "hold": "h1"]
        case .atMacBusy: ["place": "terminal", "state": "busy", "take_over": true, "hold": "h1"]
        case .atMacWaits: ["place": "terminal", "state": "busy", "take_over": true, "hold": "h1", "when_idle": true]
        case .atMacSuspended: ["place": "terminal", "state": "suspended"]
        case .atMacSeveral: ["place": "terminal", "state": "idle"]
        case .atMacApp: ["place": "claude_app", "state": "busy"]
        case .atMacAppBackground: ["place": "claude_app", "state": "background"]
        default: nil
        }
    }

    /// The command that continues a launched session at the Mac.
    private static func hint(_ agent: String) -> String {
        agent == "codex"
            ? "codex resume 019b2c4d-0000-7000-8000-000000000002" : "claude --resume b3372839-fda9-47d8-b7f2-3e6aa5b5761c"
    }

    private static func welcome(_ name: String, _ sessions: [[String: Any]], _ more: [String: Any] = [:]) -> Data {
        var host: [String: Any] = ["name": name, "version": "0.2.12", "notify": true]
        host.merge(more) { a, _ in a }
        return json(["t": "welcome", "clock": now, "host": host, "sessions": sessions])
    }

    private static func studioMessages(shop atMac: [String: Any]?, docs: Bool) -> [Data] {
        var sessions = [
            summary("claude:login", "claude", "my-app", turn: "awaiting_approval", label: say("Login screen", "ログイン画面")),
            summary("codex:site", "codex", "website", turn: "awaiting_approval", title: say("Shorter page title", "ページタイトルの短縮")),
            summary("claude:api", "claude", "api-server", turn: "running", title: say("Discount endpoint", "割引のエンドポイント"), more: [
                "background": [["id": "b1", "kind": "shell", "description": "npm run dev"]],
                "subagents": [["id": "s1", "agent_type": "Explore"]],
            ]),
            summary(shop, "claude", "shop", title: say("Cart total with a discount", "割引があるときの合計"),
                    more: ["queue": atMac == nil ? 0 : 1],
                    settings: ["model": "claude-opus-5-5", "effort": "high"], held: atMac == nil ? "daemon" : "mac", mac: atMac),
            // Named after its directory, as an older denrei for Mac did: its instruction shows.
            summary("claude:docs", "claude", "docs", title: "docs"),
            summary("codex:notes", "codex", "notes", title: say("Notes by date", "メモの日付順")),
            summary("claude:old", "claude", "playground", title: say("Try the new API", "新しいAPIを試す"), rc: false, held: "released"),
        ]
        if !docs { sessions.removeAll { $0["id"] as? String == "claude:docs" } }
        var seq = 0
        func event(_ s: String, _ kind: String, minutes: Double, _ fields: [String: Any]) -> Data {
            seq += 1
            return json(
                fields.merging([
                    "t": "event", "s": s, "seq": seq, "at": now - Int64(minutes * 60_000), "kind": kind,
                ]) { a, _ in a })
        }
        var out = [welcome("Studio Mac", sessions, ["side_chat": true, "prompt_cancel": true])]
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
                "n": 9, "tool": "Bash", "summary": say("Bash: Run the login tests", "Bash: ログインのテストを実行"),
                "input": ["command": "swift test --filter LoginTests --parallel 2>&1 | tail -n 40",
                          "description": say("Run the login tests", "ログインのテストを実行")],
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
                "tool_use_id": "t2", "name": "Bash", "summary": say("Bash: Run all tests", "Bash: すべてのテストを実行"),
                "input": ["command": "cargo test --workspace", "description": say("Run all tests", "すべてのテストを実行")],
            ]),
        ]
        // Finished turns: Markdown, tool rows and a diff; the latest folds its tools.
        out += [
            event(shop, "prompt.state", minutes: 40, ["command_id": "demo-shop-0", "state": "delivered"]),
            event(shop, "message.user", minutes: 40, [
                "origin": "device", "command_id": "demo-shop-0",
                "text": say("What does the cart test cover?", "カートのテストは何を確認していますか？"),
            ]),
            event(shop, "tool.started", minutes: 39, [
                "tool_use_id": "t0", "name": "Read", "summary": "Read /Users/me/src/shop/test/cart.test.ts",
                "input": ["file_path": "/Users/me/src/shop/test/cart.test.ts"],
            ]),
            event(shop, "tool.finished", minutes: 39, ["tool_use_id": "t0", "ok": true]),
            event(shop, "message.assistant", minutes: 38, [
                "final": true,
                "markdown": say("It checks adding and removing items, but not discounts.",
                                "商品の追加と削除は確認していますが、割引は確認していません。"),
            ]),
            event(shop, "prompt.state", minutes: 20, ["command_id": "demo-shop-1", "state": "delivered"]),
            event(shop, "message.user", minutes: 20, [
                "origin": "device", "command_id": "demo-shop-1",
                "text": say("The total is wrong when the cart has a discount.", "割引があるとカートの合計がおかしいので直して。"),
                "attachments": [["id": "aaaaaaaaaaaaaaaa", "mime": "image/jpeg", "bytes": 48_000, "width": 1170, "height": 2532,
                                 "thumb": picture().base64EncodedString()]],
            ]),
            event(shop, "tool.started", minutes: 19, [
                "tool_use_id": "t3", "name": "Grep", "summary": "Grep discount", "input": ["pattern": "discount", "path": "src"],
            ]),
            event(shop, "tool.finished", minutes: 19, ["tool_use_id": "t3", "ok": true, "excerpt": "src/cart.ts:12\nsrc/cart.ts:31"]),
            event(shop, "tool.started", minutes: 19, [
                "tool_use_id": "t3b", "name": "Read", "summary": "Read /Users/me/src/shop/src/cart.ts",
                "input": ["file_path": "/Users/me/src/shop/src/cart.ts"],
            ]),
            event(shop, "tool.finished", minutes: 19, ["tool_use_id": "t3b", "ok": true]),
            event(shop, "message.assistant", minutes: 18, [
                "final": false, "markdown": say("The count isn't used. Fixing `total`.", "個数が使われていません。`total`を直します。"),
            ]),
            event(shop, "tool.started", minutes: 18, [
                "tool_use_id": "t4", "name": "Edit", "summary": "Edit /Users/me/src/shop/src/cart.ts", "input": ["file_path": "/Users/me/src/shop/src/cart.ts"],
                "diff": "@@ -10,6 +10,7 @@\n export function total(cart: Cart): number {\n-  return cart.items.reduce((sum, i) => sum + i.price, 0) - cart.discount;\n+  const items = cart.items.reduce((sum, i) => sum + i.price * i.count, 0);\n+  return Math.max(0, items - cart.discount);\n }",
            ]),
            event(shop, "tool.finished", minutes: 18, ["tool_use_id": "t4", "ok": true]),
            event(shop, "tool.started", minutes: 17, [
                "tool_use_id": "t4b", "name": "Bash", "summary": "Bash: npm run lint", "input": ["command": "npm run lint"],
            ]),
            event(shop, "tool.finished", minutes: 17, [
                "tool_use_id": "t4b", "ok": false, "excerpt": "src/cart.ts:12:9  error  'items' is never reassigned",
            ]),
            event(shop, "tool.started", minutes: 17, [
                "tool_use_id": "t5", "name": "Bash", "summary": "Bash: npm test -- cart", "input": ["command": "npm test -- cart"],
            ]),
            event(shop, "tool.finished", minutes: 16, [
                "tool_use_id": "t5", "ok": true, "excerpt": "Tests: 14 passed, 14 total",
            ]),
            event(shop, "message.assistant", minutes: 15, [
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
        // Notices: the same one said again, and one to act on.
        out += !docs ? [] : [
            event("claude:docs", "prompt.state", minutes: 90, ["command_id": "demo-docs-1", "state": "delivered"]),
            event("claude:docs", "message.user", minutes: 90, [
                "origin": "device", "command_id": "demo-docs-1",
                "text": say("Update the README for the new endpoints.", "新しいエンドポイントに合わせてREADMEを更新して。"),
            ]),
            event("claude:docs", "tool.started", minutes: 89, [
                "tool_use_id": "d1", "name": "Edit", "summary": "Edit /Users/me/src/docs/README.md",
                "input": ["file_path": "/Users/me/src/docs/README.md"],
                "diff": "@@ -1,3 +1,4 @@\n # API\n-GET /cart\n+GET /cart\n+POST /cart/discount\n",
            ]),
            event("claude:docs", "tool.finished", minutes: 89, ["tool_use_id": "d1", "ok": true]),
            event("claude:docs", "message.assistant", minutes: 88, [
                "final": true, "markdown": say("The README lists the new endpoint.", "READMEに新しいエンドポイントを追加しました。"),
            ]),
            event("claude:docs", "session.connected", minutes: 60, ["by": "device"]),
            event("claude:docs", "session.connected", minutes: 45, ["by": "device"]),
            event("claude:docs", "session.connected", minutes: 30, ["by": "device"]),
            event("claude:docs", "notice", minutes: 29, [
                "level": "warn", "code": "claude_not_resumed",
                "text": "Denrei didn't resume Claude Code (its transcript wasn't found). The next instruction tries again; it can also be continued at the Mac with claude attach 6f1e.",
                "detail": ["code": "claude_not_resumed", "reason": "its transcript wasn't found", "hint": "claude attach 6f1e"],
            ]),
        ]
        out += [
            event("codex:notes", "message.assistant", minutes: 180, [
                "final": true, "markdown": say("The notes are sorted by date now.", "メモを日付順に並べました。"),
            ]),
            event("claude:old", "message.assistant", minutes: 1500, [
                "final": true, "markdown": say("Done.", "完了しました。"),
            ]),
            event("claude:old", "session.disconnected", minutes: 1490, [
                "by": "device", "reason": "ended from iPhone", "detail": ["code": "ended_from", "device": "iPhone"],
            ]),
            json(["t": "caught_up"]),
        ]
        return out
    }

    /// A Mac with denrei 0.1.4: a Claude Code session attached in a terminal, a Codex one in the
    /// desktop app, one disconnected and maybe still open there, and one started from the app.
    private static func oldMessages() -> [Data] {
        let sessions = [
            summary("claude:term", "claude", "my-app", surface: "terminal", label: say("Login screen", "ログイン画面")),
            summary("codex:desk", "codex", "notes", surface: "desktop"),
            summary("claude:app", "claude", "website", title: say("Shorter page title", "ページタイトルの短縮"), held: nil),
            summary("claude:left", "claude", "playground", surface: "terminal", rc: false),
        ]
        var seq = 0
        func event(_ s: String, _ kind: String, minutes: Double, _ fields: [String: Any]) -> Data {
            seq += 1
            return json(fields.merging([
                "t": "event", "s": s, "seq": seq, "at": now - Int64(minutes * 60_000), "kind": kind,
            ]) { a, _ in a })
        }
        return [
            welcome("Old Mac", sessions, ["version": "0.1.4"]),
            event("claude:term", "session.connected", minutes: 12, ["by": "pc"]),
            event("claude:term", "message.user", minutes: 11, [
                "origin": "device", "text": say("Run the login tests.", "ログインのテストを実行して。"),
            ]),
            event("claude:term", "message.assistant", minutes: 10, [
                "final": true, "markdown": say("All 12 tests pass.", "テストは12件すべて成功しました。"),
            ]),
            event("codex:desk", "message.user", minutes: 60, [
                "origin": "pc", "text": say("Sort the notes by date.", "メモを日付順に並べて。"),
            ]),
            event("claude:left", "session.connected", minutes: 200, ["by": "pc"]),
            event("claude:left", "message.user", minutes: 190, [
                "origin": "pc", "text": say("Try the new API.", "新しいAPIを試して。"),
            ]),
            event("claude:left", "message.assistant", minutes: 189, [
                "final": true, "markdown": say("It answers in 40 ms.", "40ミリ秒で応答します。"),
            ]),
            event("claude:left", "session.disconnected", minutes: 180, [
                "by": "device", "reason": "turned off from a device", "detail": ["code": "turned_off_from_device"],
            ]),
            json(["t": "caught_up"]),
        ]
    }

    private static func sideMessages() -> [Data] {
        var seq = 600
        func event(_ s: String, _ id: String, _ state: String, _ fields: [String: Any]) -> Data {
            seq += 1
            return json(fields.merging([
                "t": "event", "s": s, "seq": seq, "at": now - 60_000, "kind": "side.updated",
                "side": "demo-\(s)", "command_id": id, "state": state,
            ]) { a, _ in a })
        }
        return [
            event(shop, "q1", "asking", ["question": say("Is applyCoupon used anywhere else?",
                                                         "applyCoupon はほかでも使われている？")]),
            event(shop, "q1", "answered", ["answer": say(
                "Only in `src/checkout.ts`, once, when the order is placed.",
                "`src/checkout.ts` で1回、注文の確定時にだけ使われています。")]),
            event(shop, "q2", "asking", ["question": say("And what happens with two coupons?",
                                                         "クーポンが2枚のときはどうなる？")]),
            event(shop, "q2", "answered", ["answer": say(
                """
                They are applied in order, each to what is left:

                1. the **percentage** coupon first
                2. then the **fixed amount**, down to 0

                No test covers this yet.
                """,
                """
                順に、残りの金額へ適用されます。

                1. 先に**割合**のクーポン
                2. 次に**定額**のクーポン（0円まで）

                このケースのテストはまだありません。
                """)]),
            event("codex:notes", "q3", "asking", ["question": say("How are notes without a date sorted?",
                                                                  "日付のないメモはどう並ぶ？")]),
            json(["t": "side.partial", "s": "codex:notes", "side": "demo-codex:notes", "command_id": "q3",
                  "text": say("They come last, by file name. `sortNotes` in `src/notes.ts` gives a note without",
                              "最後に、ファイル名の順で並びます。`src/notes.ts` の `sortNotes` は、日付のないメモに")]),
            event("claude:docs", "q4", "asking", ["question": say("Which endpoints have no example?",
                                                                  "例がないエンドポイントはどれ？")]),
            event("claude:docs", "q4", "failed", ["reason": "it didn't finish in time", "detail": ["code": "command_slow"]]),
        ]
    }

    /// After the shop's turns: `/review-pr 42` sent from here and answered, `/context`, and
    /// `/compact` restarting Claude Code.
    private static func commandsMessages() -> [Data] {
        var seq = 600
        func event(_ minutes: Double, _ kind: String, _ fields: [String: Any]) -> Data {
            seq += 1
            return json(fields.merging([
                "t": "event", "s": shop, "seq": seq, "at": now - Int64(minutes * 60_000), "kind": kind,
            ]) { a, _ in a })
        }
        return [
            event(9, "prompt.state", ["command_id": "demo-shop-2", "state": "delivered"]),
            event(9, "message.user", [
                "origin": "device", "command_id": "demo-shop-2", "text": "/review-pr 42",
                "command": ["name": "review-pr", "args": "42"],
            ]),
            event(7, "message.assistant", [
                "final": true,
                "markdown": say(
                    "PR #42 looks good. One thing: `applyCoupon` doesn't check the coupon's end date.",
                    "PR #42 は概ね問題ありません。1点だけ、`applyCoupon` がクーポンの有効期限を確認していません。"),
            ]),
            event(3, "command.output", [
                "command_id": "demo-shop-3", "name": "context",
                "text": """
                    **Context Usage** · claude-opus-5-5 · 46.2k/200k tokens (23%)

                    | Category | Tokens | Share |
                    | --- | --- | --- |
                    | System prompt | 3.1k | 1.6% |
                    | System tools | 11.8k | 5.9% |
                    | Memory files | 2.4k | 1.2% |
                    | Messages | 28.9k | 14.5% |
                    | Free space | 153.8k | 76.9% |
                    """,
            ]),
            event(2, "command.output", [
                "command_id": "demo-shop-btw", "name": "btw",
                "args": say("Is applyCoupon used anywhere else?", "applyCoupon はほかでも使われている？"),
                "text": say("Only in `src/checkout.ts`, once, when the order is placed.",
                            "`src/checkout.ts` で1回、注文の確定時にだけ使われています。"),
            ]),
            event(1, "command.output", [
                "command_id": "demo-shop-diff", "name": "diff", "format": "diff",
                "text": """
                    diff --git a/src/cart.ts b/src/cart.ts
                    index 3b18e51..a1f9c02 100644
                    --- a/src/cart.ts
                    +++ b/src/cart.ts
                    @@ -10,6 +10,7 @@
                     export function total(cart: Cart): number {
                    -  return cart.items.reduce((sum, i) => sum + i.price, 0) - cart.discount;
                    +  const items = cart.items.reduce((sum, i) => sum + i.price * i.count, 0);
                    +  return Math.max(0, items - cart.discount);
                     }
                    diff --git a/test/cart.test.ts b/test/cart.test.ts
                    index 77c2d1e..90b4e3a 100644
                    --- a/test/cart.test.ts
                    +++ b/test/cart.test.ts
                    @@ -21,3 +21,7 @@
                     it("adds items", () => {
                       expect(total(cart)).toBe(1500);
                     });
                    +
                    +it("never goes below zero", () => {
                    +  expect(total({ items: [], discount: 500 })).toBe(0);
                    +});
                    """,
            ]),
            json(summary(shop, "claude", "shop", title: say("Cart total with a discount", "割引があるときの合計"),
                         settings: ["model": "claude-opus-5-5", "effort": "high"],
                         restart: "compact").merging([
                "t": "event", "s": shop, "seq": 610, "at": now - 20_000, "kind": "session.updated",
            ]) { a, _ in a }),
        ]
    }

    // MARK: Background tasks

    private static func tasksMessages() -> [Data] {
        func updated(_ s: [String: Any], _ seq: Int) -> Data {
            json(s.merging(["t": "event", "s": s["id"] ?? "", "seq": seq, "at": now - 5000, "kind": "session.updated"]) { a, _ in a })
        }
        let named = { (tasks: [[String: Any]]) in
            tasks.filter { ["running", "scheduled"].contains($0["state"] as? String) }.map {
                ["id": $0["id"] ?? "", "kind": $0["kind"] ?? "", "description": $0["title"] ?? ""]
            }
        }
        return [
            json(["t": "event", "s": "claude:api", "seq": 500, "at": now - 8000, "kind": "tool.finished",
                  "tool_use_id": "t2", "ok": false]),
            json(["t": "event", "s": "claude:api", "seq": 501, "at": now - 7000, "kind": "notice", "level": "info",
                  "code": "turn.stopped", "text": "Stopped.", "detail": ["code": "stopped"]]),
            json(["t": "event", "s": "claude:api", "seq": 502, "at": now - 7000, "kind": "turn.updated", "state": "idle",
                  "gen": 7, "origin": "device"]),
            updated(summary("claude:api", "claude", "api-server", title: say("Discount endpoint", "割引のエンドポイント"),
                            more: ["background": named(tasks("claude:api"))]), 503),
            updated(summary("codex:notes", "codex", "notes", title: say("Notes by date", "メモの日付順"),
                            more: ["background": named(tasks("codex:notes"))]), 504),
        ]
    }

    /// The tasks stopped or cancelled here.
    @MainActor private static var ended: Set<String> = []

    /// What `tasks.list` says of a session.
    private static func tasks(_ session: String) -> [[String: Any]] {
        func minutes(_ m: Double) -> Int64 { now - Int64(m * 60_000) }
        switch session {
        case "claude:api":
            let wakeup: (String, String, Int64) -> [String: Any] = { id, title, at in
                ["id": id, "kind": "schedule", "state": "scheduled", "title": title, "next_at": at, "cancel": "together"]
            }
            return [
                ["id": "b1", "kind": "shell", "state": "running", "title": say("Start the dev server", "開発サーバーを起動"),
                 "command": "npm run dev -- --port 4000", "started_at": minutes(14.2), "can_stop": true],
                ["id": "a1", "kind": "subagent", "state": "running",
                 "title": say("Find every place a discount is applied", "割引を適用している箇所をすべて探す"),
                 "agent_type": "Explore", "started_at": minutes(0.8), "can_stop": true, "calls": 5, "tool": "Bash"],
                wakeup("w1", say("Check whether the deploy finished", "デプロイが終わったか確認する"), now + 1_200_000),
                wakeup("w2", say("Check the build", "ビルドを確認する"), now + 3_000_000),
                ["id": "c1", "kind": "schedule", "state": "scheduled", "title": say("Summarize the new issues", "新しいIssueをまとめる"),
                 "next_at": now + 32_400_000, "recurring": true, "cancel": "ask"],
                ["id": "b0", "kind": "shell", "state": "failed", "title": say("Run all tests", "すべてのテストを実行"),
                 "command": "cargo test --workspace", "exit": 101, "started_at": minutes(9), "ended_at": minutes(6.6)],
                ["id": "a0", "kind": "subagent", "state": "done", "title": say("Review the endpoint's errors", "エンドポイントのエラーを確認"),
                 "agent_type": "general-purpose", "started_at": minutes(12), "ended_at": minutes(10.5)],
                ["id": "b2", "kind": "shell", "state": "stopped", "title": say("Watch the logs", "ログを監視"),
                 "command": "tail -f log/dev.log", "started_at": minutes(31), "ended_at": minutes(20)],
            ]
        case "codex:notes":
            return [["id": "m1", "kind": "shell", "state": "running", "title": "python3 -m http.server 8000",
                     "started_at": minutes(42), "can_stop": true, "by": "mac"]]
        default: return []
        }
    }

    /// What `task.log` says of a subagent.
    private static func log(_ task: String) -> [[String: Any]] {
        func call(_ id: Int, _ name: String, _ about: String, _ input: [String: Any], _ more: [String: Any] = ["ok": true]) -> [String: Any] {
            ["id": "\(id)", "kind": "tool", "name": name, "summary": "\(name) \(about)", "input": input].merging(more) { _, b in b }
        }
        let root = "/Users/me/src/api-server/src"
        switch task {
        case "a1":
            return [
                ["id": "0", "kind": "prompt", "text": say(
                    "Find every place in this repository where a discount is applied to an amount. Look at the cart, the checkout, the receipts and the e-mails.\n\nFor each, give the file and line, what amount it changes, and whether it rounds.\n\nOnly read: change nothing.",
                    "このリポジトリで、金額に割引を適用している箇所をすべて探してください。カート、決済、領収書、メールを見てください。\n\nそれぞれについて、ファイルと行、変更される金額、端数処理の有無を挙げてください。\n\n読むだけにして、何も変更しないでください。")],
                ["id": "1", "kind": "text", "text": say("I'll search for the discount code first.", "まず割引に関するコードを検索します。")],
                call(2, "Grep", "discount", ["pattern": "discount"], ["ok": true, "excerpt": "src/cart.ts\nsrc/checkout.ts\nsrc/receipt.ts"]),
                call(3, "Read", "\(root)/cart.ts", ["file_path": "\(root)/cart.ts"]),
                call(4, "Read", "\(root)/mail/receipt.ts", ["file_path": "\(root)/mail/receipt.ts"], ["ok": false, "excerpt": "File does not exist."]),
                ["id": "5", "kind": "text", "text": say(
                    "Two places so far: `applyDiscount` in **cart.ts** and the total in **receipt.ts**. I'll check how each rounds.",
                    "これまでに2か所あります。**cart.ts**の`applyDiscount`と、**receipt.ts**の合計です。端数処理を確認します。")],
                call(6, "Read", "\(root)/receipt.ts", ["file_path": "\(root)/receipt.ts"]),
                call(7, "Bash", "", ["command": "git log --oneline -5 -- src/receipt.ts"],
                     ["summary": "Bash: git log --oneline -5 -- src/receipt.ts", "open": true]),
            ]
        case "a0":
            return [
                ["id": "0", "kind": "prompt", "text": say("Check what the discount endpoint answers for bad input.", "割引エンドポイントが不正な入力に何を返すか確認してください。")],
                call(1, "Read", "\(root)/routes/discount.ts", ["file_path": "\(root)/routes/discount.ts"]),
                ["id": "2", "kind": "text", "text": say(
                    "The endpoint answers 400 for an unknown code and 409 for one already used. An expired code still gets 200: it needs a check.",
                    "エンドポイントは、不明なコードに400、使用済みのコードに409を返します。期限切れのコードには200を返すので、確認の追加が必要です。")],
            ]
        default: return []
        }
    }

    /// What `task.output` says of a task; `nil` for one with none.
    private static func output(_ task: String) -> String? {
        switch task {
        case "b1":
            """
              VITE v7.2.1  ready in 412 ms

              ➜  Local:   http://localhost:4000/
              ➜  press h + enter to show help
            14:02:11 GET /api/carts/18 200 12ms
            14:02:12 GET /api/discounts?code=SPRING 200 8ms
            14:03:40 POST /api/carts/18/discount 200 31ms
            14:03:41 GET /api/carts/18 200 9ms
            14:05:02 [warn] coupon SPRING expires in 2 days
            14:05:02 GET /api/carts/21 200 11ms
            """
        case "a1":
            """
            Grep discount
            Read /Users/me/src/api-server/src/cart.ts
            Read /Users/me/src/api-server/src/checkout.ts

            """ + say("Two places so far: the cart total and the receipt.", "これまでに2か所：カートの合計と領収書です。")
        case "b0":
            """
            running 48 tests
            ................................F...............
            failures:

            ---- discount::rejects_expired stdout ----
            assertion `left == right` failed
              left: 200
             right: 422

            test result: FAILED. 47 passed; 1 failed
            """
        case "m1": "Serving HTTP on :: port 8000 (http://[::]:8000/) ..."
        default: nil
        }
    }

    // MARK: Answers

    /// A Mac's battery: how full, and whether it is plugged in and charging.
    private typealias Battery = (charge: Double, pluggedIn: Bool, charging: Bool)

    /// What a Mac says of its use at `at`: of one with `free` GB of its disk left, and with much to do when `busy`.
    private static func usage(at: Date, free: Int64 = 95, busy: Bool = false, battery: Battery? = nil) -> [String: Any] {
        let t = at.timeIntervalSince1970
        let wave = sin(t / 9) * 0.12 + sin(t / 3.1) * 0.07 + sin(t / 23) * 0.08
        var all: [String: Any] = ["cpu": max(0.02, (busy ? 0.72 : 0.27) + wave),
                "memory": ["used": Int64((busy ? 14.6 : 10.9) * 1_073_741_824 * (1 + sin(t / 31) * 0.03)), "total": Int64(17_179_869_184)],
                "disk": ["free": free * 1_000_000_000, "total": Int64(494_384_795_648)]]
        if let battery { all["battery"] = ["charge": battery.charge, "plugged_in": battery.pluggedIn, "charging": battery.charging] }
        return all
    }

    /// Shows the page of `mac` as after two minutes on it, whenever it is opened.
    @MainActor
    private static func used(_ mac: HostConnection, free: Int64 = 95, busy: Bool = false, battery: Battery? = nil) {
        mac.demoAnswer = { [weak mac] op in
            guard case .hostUsage = op else { return answer(op) }
            let opened = mac?.usage.memory.isEmpty == true
            for ago in stride(from: 124.0, to: 0, by: -2) where opened {
                let at = Date.now.addingTimeInterval(-ago)
                guard let said = try? JSONDecoder().decode(JSONValue.self, from: json(usage(at: at, free: free, busy: busy, battery: battery))),
                      let shown: MacUsage = SessionCore.ask(CoreCall("usage", with: said)) else { continue }
                mac?.usage.take(shown, at: at)
            }
            return try? JSONDecoder().decode(CommandResult.self, from: json(["t": "result", "ok": true, "data": usage(at: .now, free: free, busy: busy, battery: battery)]))
        }
    }

    /// What the Mac answers to the commands the screens send by themselves.
    @MainActor
    private static func answer(_ op: Command.Op) -> CommandResult? {
        var data: [String: Any]?
        if case .launchCandidates = op {
            data = ["candidates": [("my-app", true, 0.1), ("api-server", true, 1), ("shop", true, 5), ("notes", false, 30), ("website", true, 52), ("feed-reader", true, 75), ("dotfiles", true, 170)].map {
                ["name": $0.0, "path": "/Users/me/src/\($0.0)", "git": $0.1, "last_used": now - Int64($0.2 * 3_600_000)] as [String: Any]
            }]
        }
        if case .hostUsage = op { data = usage(at: .now) }
        if case .launchModels(.claude) = op {
            data = ["models": [("claude-opus-5-5", "Opus 5.5"), ("claude-fable-5-2", "Fable 5.2"),
                               ("claude-sonnet-5-5", "Sonnet 5.5"), ("claude-haiku-5-5", "Haiku 5.5")].map {
                var m: [String: Any] = ["model": $0.0, "name": $0.1, "efforts": ["low", "medium", "high", "xhigh", "max"]]
                // The model Claude Code runs when none is set.
                if $0.0 == "claude-opus-5-5" { m["default"] = true }
                return m
            }, "permission_modes": ["manual", "acceptEdits", "plan", "auto", "dontAsk"], "resume": true]
        }
        if case .launchDefaults(let agent, _) = op {
            data = ["defaults": agent == .codex ? ["model": "gpt-5.2-codex", "effort": "medium", "mode": "manual"]
                                                : ["model": "claude-opus-5-5", "effort": "high", "mode": "auto"]]
        }
        if case .launchModels(.codex) = op {
            data = ["models": [
                ["model": "gpt-5.2-codex", "name": "GPT-5.2-Codex", "default_effort": "medium",
                 "efforts": ["low", "medium", "high", "xhigh", "persistent"]],
                ["model": "gpt-5.2", "name": "GPT-5.2", "default_effort": "medium", "efforts": ["low", "medium", "high", "xhigh"]],
                ["model": "gpt-5.1-codex-mini", "name": "GPT-5.1-Codex-Mini", "default_effort": "medium",
                 "efforts": ["medium", "high"]],
            ], "permission_modes": ["manual", "auto", "plan"], "resume": true, "copy": true]
        }
        if case .launchHistory(let agent, _, let cursor) = op {
            typealias Past = (title: String?, hours: Double, more: [String: Any])
            let first: [Past] = agent == .codex ? [
                // Open in the ChatGPT app, or in another Codex: these open to be read.
                (feedTitle, 0.4, ["id": String(feed.dropFirst(6)), "running": true, "at_mac": true,
                                  "mac": ["place": "codex_app", "state": "idle", "app": "ChatGPT", "copy": true]]),
                (say("Move the images to a CDN", "画像をCDNに移す"), 0.5,
                 ["running": true, "at_mac": true, "mac": ["place": "codex_app", "state": "busy", "app": "ChatGPT", "copy": true]]),
                (say("Clean up the old backups", "古いバックアップの整理"), 0.7,
                 ["running": true, "at_mac": true, "mac": ["place": "codex", "state": "idle", "copy": true]]),
                (say("Why is the build slow on CI?", "CIでビルドが遅いのはなぜ？"), 25, [:]),
            ] : [
                (say("Fix the login redirect loop", "ログインのリダイレクトループを直す"), 0.4, ["running": true]),
                // One the user went on with in a terminal at the Mac.
                (say("Speed up the image upload", "画像のアップロードを速くする"), 0.5,
                 ["running": true, "at_mac": true,
                  "mac": ["place": "terminal", "state": "idle", "take_over": true, "hold": "h2"]]),
                (say("Test the retry of failed payments", "支払いの再試行をテストする"), 0.55,
                 ["running": true, "at_mac": true,
                  "mac": ["place": "terminal", "state": "busy", "take_over": true, "hold": "h3"]]),
                // One the Claude app answers in.
                (say("Name the settings by what they do", "設定の名前を内容に合わせる"), 0.6,
                 ["running": true, "at_mac": true, "mac": ["place": "claude_app", "state": "busy"]]),
                (say("Add a dark mode toggle to Settings, and keep the choice across restarts of the app",
                     "設定にダークモードの切り替えを追加し、選んだ内容をアプリの再起動後も保持する"), 0.7, [:]),
                (say("Why is the build slow on CI?", "CIでビルドが遅いのはなぜ？"), 25, [:]),
                (say("Write the release notes for 2.4", "2.4のリリースノートを書く"), 26, [:]),
                (say("Upgrade the router to v7", "ルーターをv7に上げる"), 75, [:]),
                (nil, 100, [:]),
            ]
            let second: [Past] = [
                (say("Drop the old payment API", "古い決済APIを削除する"), 220, [:]),
                (say("Set up the project", "プロジェクトをセットアップする"), 400, [:]),
            ]
            let conversations = (cursor == nil ? first : second).enumerated().map { i, c -> [String: Any] in
                var e: [String: Any] = ["id": "\(cursor ?? "first")-\(i)", "updated_at": now - Int64(c.hours * 3_600_000)]
                e["title"] = c.title
                return e.merging(c.more) { _, b in b }
            }
            data = ["conversations": conversations]
            if cursor == nil { data?["cursor"] = "more" }
        }
        if case .commandsList(let session) = op {
            data = ["commands": commands(session), "fresh_at": now]
        }
        switch op {
        case .promptCancel, .sessionCommand, .sideAsk, .sideCancel, .sideClear: data = [:]
        default: break
        }
        switch op {
        case .tasksList(let session):
            data = ["tasks": tasks(session).map { task -> [String: Any] in
                guard ended.contains(task["id"] as? String ?? "") else { return task }
                return task.merging(["state": "stopped", "ended_at": now, "can_stop": false]) { _, b in b }
            }.filter { !($0["kind"] as? String == "schedule" && $0["state"] as? String == "stopped") }]
        case .taskOutput(_, let task):
            guard let text = output(task) else {
                return try? JSONDecoder().decode(CommandResult.self, from: json(["t": "result", "ok": true, "data": ["text": "", "state": "done"]]))
            }
            data = ["text": text, "state": "running", "truncated": task == "b1"]
        case .taskLog(_, let task, let page):
            var items = log(task)
            if case .latest(let after?) = page { items = Array(items.drop { $0["id"] as? String != after }.dropFirst()) }
            data = ["items": items, "state": task == "a1" ? "running" : "done"]
        case .taskStop(let session, let task, _):
            ended.formUnion(task.map { [$0] } ?? tasks(session).filter { $0["can_stop"] != nil && $0["by"] == nil }.compactMap { $0["id"] as? String })
            data = [:]
        case .fileGet(_, _, let path, _, _):
            let file = path.hasSuffix(".html") ? Data(page.utf8) : picture(path.hasSuffix("by-week.png") ? .systemIndigo : path.hasSuffix("by-product.png") ? .systemPink : .systemTeal)
            data = ["mime": path.hasSuffix(".html") ? "text/html" : "image/jpeg", "bytes": file.count, "version": "1",
                    "offset": 0, "data": file.base64EncodedString()]
        case .scheduleCancel(_, let task):
            ended.formUnion(task.hasPrefix("w") ? ["w1", "w2"] : [task])
            data = [:]
        default: break
        }
        guard let data else { return nil }
        return try? JSONDecoder().decode(CommandResult.self, from: json(["t": "result", "ok": true, "data": data]))
    }

    /// What a Mac with denrei 0.1.4 answers: the same, but that it doesn't resume conversations.
    @MainActor
    private static func oldAnswer(_ op: Command.Op) -> CommandResult? {
        switch op {
        case .launchModels:
            try? JSONDecoder().decode(CommandResult.self, from: json(["t": "result", "ok": true, "data": ["models": [Any]()]]))
        case .launchHistory: nil
        case .tasksList:
            try? JSONDecoder().decode(CommandResult.self, from: json(["t": "result", "ok": false, "code": "unsupported"]))
        default: answer(op)
        }
    }

    /// What `commands.list` lists: all of them in a session started from the app; in a
    /// terminal one, the commands only a launched session runs are greyed out.
    private static func commands(_ session: String) -> [[String: Any]] {
        let launched = !["claude:term", "codex:desk"].contains(session)
        func command(_ name: String, _ description: String, kind: String = "custom", source: String? = nil,
                     hint: String? = nil, run: String = "agent", why: String? = nil) -> [String: Any] {
            var c: [String: Any] = ["name": name, "description": description, "kind": kind, "run": run]
            if let source { c["source"] = source }
            if let hint { c["hint"] = hint }
            if let why { c["why"] = why }
            return c
        }
        if session.hasPrefix("codex:") {
            return [
                command("cgreet", say("Greet someone", "あいさつする"), kind: "skill", source: "user", hint: "<name>"),
                command("model", "choose what model and reasoning effort to use", kind: "builtin",
                        run: launched ? "settings" : "none", why: launched ? nil : "launched_only"),
                command("new", "start a new chat during a conversation", kind: "builtin",
                        run: launched ? "new_session" : "none", why: launched ? nil : "launched_only"),
                command("compact", "summarize conversation to prevent hitting the context limit", kind: "builtin",
                        run: launched ? "daemon" : "none", why: launched ? nil : "launched_only"),
                command("plan", "switch to Plan mode", kind: "builtin",
                        run: launched ? "settings" : "none", why: launched ? nil : "launched_only"),
                command("review", "review my current changes and find issues", kind: "builtin",
                        hint: "<optional instructions>", run: "daemon"),
                command("diff", "show git diff (including untracked files)", kind: "builtin", run: "daemon"),
            ]
        }
        let onlyLaunched = launched ? nil : "launched_only"
        return [
            command("review-pr", say("Review a pull request and list what to fix", "プルリクエストをレビューし、直すべき点を挙げる"),
                    source: "project", hint: "[number]"),
            command("release-notes", say("Write release notes from the commits since the last tag",
                                         "前回のタグ以降のコミットからリリースノートを書く"), source: "user"),
            command("deploy", say("Deploy to staging", "ステージングにデプロイする"), source: "user", run: "none",
                    why: "user_only"),
            command("lint-fix", say("Fix what the linter reports", "リンターの指摘を直す"), kind: "skill",
                    source: "plugin:frontend-tools"),
            command("compact", "Clear conversation history but keep a summary in context", kind: "builtin",
                    hint: "<optional custom summarization instructions>", run: launched ? "daemon" : "none",
                    why: onlyLaunched),
            command("context", "Visualize current context usage as a colored grid", kind: "builtin", run: "daemon"),
            command("diff", "View uncommitted changes", kind: "builtin", run: "daemon"),
            command("btw", "Ask a quick side question without interrupting the main conversation", kind: "builtin",
                    hint: "<question>", run: "daemon"),
            command("plan", "Enable plan mode", kind: "builtin", run: launched ? "settings" : "none", why: onlyLaunched),
            command("usage", "Show plan usage limits", kind: "builtin", run: "daemon"),
            command("model", "Set the AI model for Claude Code", kind: "builtin", hint: "[model]",
                    run: launched ? "settings" : "none", why: onlyLaunched),
            command("effort", "Set the reasoning effort", kind: "builtin", hint: "[level]",
                    run: launched ? "settings" : "none", why: onlyLaunched),
            command("clear", "Clear conversation history and free up context", kind: "builtin",
                    run: launched ? "new_session" : "none", why: onlyLaunched),
            command("code-review", "Review the changes on this branch", kind: "builtin", run: "agent"),
        ]
    }

    /// A picture drawn here: a phone's screen with a button cut off.
    /// A session whose replies name a page, then an image.
    private static func filesMessages(images: [String]) -> [Data] {
        let s = "claude:sales"
        func event(_ seq: Int, _ kind: String, minutes: Double, _ fields: [String: Any]) -> Data {
            json(fields.merging(["t": "event", "s": s, "seq": seq, "at": now - Int64(minutes * 60_000), "kind": kind]) { a, _ in a })
        }
        return [
            event(1, "session.updated", minutes: 9, summary(s, "claude", "sales")),
            event(2, "message.user", minutes: 9, ["origin": "device", "text": say(
                "Sum up last month's sales in an HTML report that's easy to read.", "先月の売上をまとめて、見やすいHTMLのレポートにして。")]),
            event(3, "tool.started", minutes: 7, [
                "tool_use_id": "p1", "name": "Bash", "summary": "Bash: python3 make_report.py", "input": ["command": "python3 make_report.py"],
            ]),
            event(4, "tool.finished", minutes: 6, ["tool_use_id": "p1", "ok": true]),
            event(5, "message.assistant", minutes: 5, [
                "final": true,
                "markdown": say(
                    "The report for November is in `reports/november.html`, and its chart in `reports/chart.png`.\n\n- Sales were **¥4.82M**, 12% up on the month before\n- Subscriptions grew the most",
                    "11月の売上レポートを`reports/november.html`に、グラフの画像を`reports/chart.png`に作りました。\n\n- 売上は**482万円**で、前の月より12%増えました\n- いちばん伸びたのは定期購入です"),
                "files": [
                    ["path": "/Users/me/src/sales/reports/november.html", "mime": "text/html", "bytes": 6120],
                ] + images.map { ["path": "/Users/me/src/sales/reports/\($0)", "mime": "image/png", "bytes": 240_000] },
            ]),
        ]
    }

    /// The page of `filesMessages`.
    private static var page: String {
        let rows = [(say("Subscriptions", "定期購入"), "214"), (say("Single items", "単品"), "168"), (say("Gifts", "ギフト"), "71"), (say("Other", "その他"), "29")]
        return """
            <!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
            <style>body{font:16px -apple-system;margin:0;background:#f6f5f1;color:#23302b}main{padding:24px 20px}
            small{color:#5f6d66}h1{font-size:26px;margin:4px 0 20px}h2{font-size:17px;margin:28px 0 12px}
            .c{background:#fff;border-radius:14px;padding:16px}.bars{display:flex;align-items:flex-end;gap:14px;height:150px}
            .bars div{flex:1;text-align:center;font-size:12px}.bars span{display:block;background:#1c7c54;border-radius:6px 6px 0 0;margin-bottom:6px}
            table{width:100%}td{padding:9px 0}td+td{text-align:right}</style>
            <main><small>\(say("November 2026", "2026年11月"))</small><h1>\(say("Sales Report", "売上レポート"))</h1>
            <h2>\(say("By week", "週ごとの推移"))</h2><div class="c bars">
            \([78, 92, 88, 122].enumerated().map { "<div><span style='height:\($1)px'></span>\($0 + 1)</div>" }.joined())</div>
            <h2>\(say("By product, in ¥10,000", "商品別（万円）"))</h2><div class="c"><table>
            \(rows.map { "<tr><td>\($0)<td>\($1)" }.joined())</table></div></main>
            """
    }

    private static func picture(_ color: UIColor = .systemTeal) -> Data {
        let size = CGSize(width: 240, height: 320)
        return UIGraphicsImageRenderer(size: size).jpegData(withCompressionQuality: 0.8) { context in
            color.setFill()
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
                    PairingWords(words: ["orbit", "velvet", "maple", "canyon", "lantern", "thimble"],
                                 mac: "Studio Mac")
                    Section {
                        ProminentButton("Words match") {}
                    }
                    .listRowBackground(Color.clear)
                    .listRowInsets(EdgeInsets())
                }
                .navigationTitle("Pair a Mac")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) { Button("Cancel") {} }
                }
            }
        }
    }
}
#endif
