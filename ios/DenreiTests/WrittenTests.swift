@testable import DenreiKit
import SwiftUI
import Testing
import UIKit
@testable import Denrei

/// What is written goes along when a session or New Session gives way to another.
@Suite(.serialized) @MainActor
struct WrittenTests {
    private static let old = "claude:a"

    private func summary(_ id: String, _ status: String = "active", launch: String = "l1") -> String {
        #"{"id":"\#(id)","agent":"claude","cwd":"/src/shop","surface":"launched","rc":\#(status == "active"),"status":"\#(status)","turn":"idle","title":"クーポン欄の追加","launch":{"id":"\#(launch)","held":"daemon"}}"#
    }

    private func connection(_ hosts: FakeHosts, _ status: String = "active") -> HostConnection {
        let host = hosts.connection
        host.demo([
            Data(#"{"t":"welcome","host":{"name":"Desk"},"sessions":[\#(summary(Self.old, status))]}"#.utf8), Data(#"{"t":"caught_up"}"#.utf8),
        ], path: .local)
        return host
    }

    private func result(_ json: String) -> CommandResult? { try? JSONDecoder().decode(CommandResult.self, from: Data(json.utf8)) }

    @Test func newSessionsGoesToTheSessionOpenedInItsPlace() throws {
        let hosts = FakeHosts()
        let host = connection(hosts)
        let session = try #require(host.sessions[Self.old])
        session.draft = "まず"
        let form = host.newSession()
        form.prompt = "テストを直して"
        form.images.keep(["u1"], from: host.host.id)
        form.give(to: session)
        form.closed(locked: false)
        #expect(session.draft == "まず テストを直して" && session.images.chips.map(\.uploadedID) == ["u1"] && form.images.isEmpty)
    }

    /// A session's, and New Session's.
    @Test func whatIsWrittenIsThereWhenTheAppStartsAgain() async throws {
        let mac = FakeHosts().connection.host
        let directory = URL.temporaryDirectory.appending(path: UUID().uuidString)
        let file = directory.appending(path: mac.id.bytes.map { String(format: "%02x", $0) }.joined() + ".json")
        func start() -> HostConnection {
            let host = HostConnection(host: mac, drafts: KeptDrafts(host: mac.id, directory: directory))
            host.demo([
                Data(#"{"t":"welcome","host":{"name":"Desk"},"sessions":[\#(summary(Self.old))]}"#.utf8), Data(#"{"t":"caught_up"}"#.utf8),
            ], path: .local)
            return host
        }
        let before = start()
        before.sessions[Self.old]?.draft = "テストを直して"
        #expect(await eventually { FileManager.default.fileExists(atPath: file.path) }, "by itself")
        before.newSession().prompt = "READMEも"
        before.drafts?.write()
        #expect(try file.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup == true)
        let after = start()
        #expect(after.sessions[Self.old]?.draft == "テストを直して" && after.newSession().prompt == "READMEも")
        after.launching.forget()
        #expect(!FileManager.default.fileExists(atPath: file.path))
        #expect(start().sessions[Self.old]?.draft == "")
    }

    /// Whether the new session starts, and whether the list was full.
    @Test(arguments: [(true, false), (false, false), (true, true)])
    func whatFollowsClearGoesToTheNewSession(starts: Bool, full: Bool) async throws {
        let hosts = FakeHosts()
        let host = connection(hosts)
        let session = try #require(host.sessions[Self.old])
        var (ends, refused) = (0, !full)
        host.demoAnswer = { op in
            switch op {
            case .launchStart:
                defer { refused = true }
                return self.result(refused ? #"{"ok":true,"data":{"launch":"k1"}}"# : #"{"ok":false,"code":"limit"}"#)
            case .sessionEnd:
                ends += 1
                return self.result(#"{"ok":true}"#)
            default: return nil
            }
        }
        session.draft = "/clear テストを直して"
        session.images.keep(["u1"], from: host.host.id)
        async let renewed: Void = host.renew(session, end: session.endCommand, args: "テストを直して")
        #expect(await eventually { host.openLaunch == "k1" })
        #expect(session.draft == "/clear テストを直して", "until it has started")
        let state = starts ? #""state":"bound","session":"claude:b""# : #""state":"failed","reason":"no""#
        host.demo([
            Data(#"{"t":"event","s":"claude:b","seq":1,"at":2,"kind":"session.updated",\#(summary("claude:b", launch: "k1").dropFirst())"#.utf8),
            Data(#"{"t":"event","s":"","seq":9,"at":9,"kind":"launch.updated","launch":"k1","agent":"claude","path":"/src/shop","device":"d",\#(state)}"#.utf8),
        ], path: .local)
        try await renewed
        let new = try #require(host.sessions["claude:b"])
        #expect(ends == (starts ? 1 : 0))
        let (with, without) = starts ? (new, session) : (session, new)
        #expect(with.draft == (starts ? "テストを直して" : "/clear テストを直して") && with.images.chips.count == 1)
        #expect(without.draft.isEmpty && without.images.isEmpty)
    }

    /// What is written meanwhile in its place stays, its images too; written on, it all goes.
    @Test(arguments: [true, false]) func whatIsWrittenWhileItStarts(replaced: Bool) async throws {
        let hosts = FakeHosts()
        let host = connection(hosts)
        let session = try #require(host.sessions[Self.old])
        host.demoAnswer = { op in
            if case .launchStart = op { return self.result(#"{"ok":true,"data":{"launch":"k1"}}"#) }
            return self.result(#"{"ok":true}"#)
        }
        session.draft = "/clear 直して"
        session.images.keep(["u1"], from: host.host.id)
        async let renewed: Void = host.renew(session, end: session.endCommand, args: "直して")
        #expect(await eventually { host.openLaunch == "k1" })
        session.draft = replaced ? "別の指示" : "/clear 直して、テストも"
        session.images.putBack(["u2"], from: host.host.id)
        host.demo([
            Data(#"{"t":"event","s":"claude:b","seq":1,"at":2,"kind":"session.updated",\#(summary("claude:b", launch: "k1").dropFirst())"#.utf8),
            Data(#"{"t":"event","s":"","seq":9,"at":9,"kind":"launch.updated","launch":"k1","agent":"claude","path":"/src/shop","device":"d","state":"bound","session":"claude:b"}"#.utf8),
        ], path: .local)
        try await renewed
        let new = try #require(host.sessions["claude:b"])
        #expect(new.draft == (replaced ? "直して" : "直して、テストも") && session.draft == (replaced ? "別の指示" : ""))
        #expect(new.images.chips.first?.uploadedID == "u1" && new.images.chips.count == (replaced ? 1 : 2) && session.images.chips.count == (replaced ? 1 : 0))
        for (now, follows) in [("/clear a b\n", "a b"), ("/clear", ""), ("/clear\na", "a"), ("/clearer a", nil), ("a /clear", nil)] {
            session.draft = now
            #expect(session.follows("/clear a") == follows && session.follows("") == nil)
        }
    }

    /// An ended session's screen has it, and its composer again once resumed. Drawn into `DENREI_PICTURES` if that is given.
    @Test func anEndedSessionShowsWhatIsWritten() async throws {
        let hosts = FakeHosts()
        let host = connection(hosts, "closed")
        let session = try #require(host.sessions[Self.old])
        host.demoAnswer = { _ in self.result(#"{"ok":true,"data":{"models":[],"resume":true}}"#) }
        await host.loadModels(.claude)
        #expect(session.may.resume)
        session.draft = "期限切れのクーポンのテストも追加して。\nそれと、READMEの使い方も直しておいて。"
        defer {
            host.demo([
                Data(#"{"t":"event","s":"\#(Self.old)","seq":2,"at":2,"kind":"session.updated",\#(summary(Self.old, launch: "l2").dropFirst())"#.utf8),
            ], path: .local)
            #expect(!session.may.resume && host.sessions[Self.old] === session && session.draft.hasPrefix("期限切れ"))
        }
        guard let out = ProcessInfo.processInfo.environment["DENREI_PICTURES"].map({ URL(fileURLWithPath: $0) }) else { return }
        let window = UIWindow(windowScene: try #require(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first))
        window.makeKeyAndVisible()
        defer { window.isHidden = true }
        let directory = URL.temporaryDirectory.appending(path: UUID().uuidString)
        let model = AppModel(
            store: HostStore(url: directory.appending(path: "hosts.json"), secrets: MemorySecrets()),
            outbox: Outbox(url: directory.appending(path: "outbox.json")), unpairings: Unpairings(secrets: MemorySecrets()),
            identity: { SoftwareDeviceKeys().deviceKeys }, open: FakeDevice.open)
        model.demo([host])
        for style in [UIUserInterfaceStyle.light, .dark] {
            window.overrideUserInterfaceStyle = style
            window.rootViewController = UIHostingController(
                rootView: NavigationStack { SessionView(host: host, session: session) }.environment(model).environment(AppLock()))
            try await Task.sleep(for: .seconds(1))
            let png = UIGraphicsImageRenderer(bounds: window.bounds).pngData { _ in window.drawHierarchy(in: window.bounds, afterScreenUpdates: true) }
            try png.write(to: out.appending(path: "ended-\(style == .dark ? "dark" : "light").png"))
        }
    }
}
