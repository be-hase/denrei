@testable import DenreiKit
import SwiftUI
import Testing
import UIKit
@testable import Denrei

/// What comes at the end of a side chat or a timeline doesn't pull back a reader who scrolled up.
@Suite(.serialized) @MainActor
struct FollowsEndTests {
    @Test func onlyTheReaderLeavesTheEnd() {
        typealias Place = EndFollower.Place
        var f = EndFollower()
        // More at the end, a lot at once: still followed, also halfway through the scroll to it.
        f.moved(from: Place(top: 500, below: 0, height: 1000), to: Place(top: 500, below: 400, height: 1400))
        f.moved(from: Place(top: 500, below: 400, height: 1400), to: Place(top: 700, below: 200, height: 1400))
        #expect(f.follows)
        // A little up is still at the end; further isn't.
        f.moved(from: Place(top: 900, below: 0, height: 1400), to: Place(top: 850, below: 50, height: 1400))
        #expect(f.follows)
        f.moved(from: Place(top: 850, below: 50, height: 1400), to: Place(top: 780, below: 120, height: 1400))
        #expect(!f.follows)
        // Not by what comes, nor by scrolling down short of the end; at the end again.
        f.moved(from: Place(top: 780, below: 120, height: 1400), to: Place(top: 780, below: 320, height: 1600))
        f.moved(from: Place(top: 780, below: 320, height: 1600), to: Place(top: 900, below: 200, height: 1600))
        #expect(!f.follows)
        f.moved(from: Place(top: 900, below: 200, height: 1600), to: Place(top: 1050, below: 50, height: 1600))
        #expect(f.follows)
        // Taken back to the end: followed from there on, also on the way.
        f.moved(from: Place(top: 1050, below: 50, height: 1600), to: Place(top: 300, below: 800, height: 1600))
        #expect(!f.follows)
        f.returned()
        f.moved(from: Place(top: 300, below: 800, height: 1600), to: Place(top: 600, below: 500, height: 1600))
        #expect(f.follows)
        // Stopped there by the reader; at the end.
        f.rested(at: Place(top: 600, below: 500, height: 1600))
        #expect(!f.follows)
        f.rested(at: Place(top: 1050, below: 50, height: 1600))
        #expect(f.follows)
    }

    private func connected() throws -> (HostConnection, SessionModel) {
        let host = FakeHosts().connection
        host.demo([Data(#"{"t":"welcome","clock":1,"host":{"name":"mac"},"sessions":[{"id":"codex:a","agent":"codex","cwd":"/w","surface":"launched","rc":true,"status":"active","turn":"running","launch":{"id":"k"}}]}"#.utf8),
                   Data(#"{"t":"caught_up"}"#.utf8)], path: .local)
        host.demoAnswer = { _ in try? JSONDecoder().decode(CommandResult.self, from: Data(#"{"t":"result","ok":true}"#.utf8)) }
        return (host, try #require(host.sessions["codex:a"]))
    }

    private func model() throws -> AppModel {
        let directory = URL.temporaryDirectory.appending(path: "follows-end-\(UUID().uuidString)")
        return AppModel(
            store: HostStore(url: directory.appending(path: "hosts.json"), secrets: MemorySecrets()),
            outbox: Outbox(url: directory.appending(path: "outbox.json")), unpairings: Unpairings(secrets: MemorySecrets()),
            identity: { SoftwareDeviceKeys().deviceKeys }, open: FakeDevice.open)
    }

    /// Shows `view` in a window of its own.
    private func show(_ view: some View) throws -> UIWindow {
        let scene = try #require(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(rootView: view)
        window.makeKeyAndVisible()
        return window
    }

    /// The scroll view with the most to show under `view`, but for text fields.
    private func scrollView(in view: UIView) -> UIScrollView? {
        var found: [UIScrollView] = []
        func look(_ v: UIView) {
            if let s = v as? UIScrollView, !(s is UITextView) { found.append(s) }
            v.subviews.forEach(look)
        }
        look(view)
        return found.max { $0.contentSize.height < $1.contentSize.height }
    }

    /// How far from its end it is: a scroll to it stops short by the padding under it.
    private func below(_ s: UIScrollView) -> CGFloat {
        s.contentSize.height + s.adjustedContentInset.bottom - s.bounds.maxY
    }

    /// Follows `more` at the end of what `view` shows, doesn't once scrolled up, and does for
    /// `own`.
    private func check(_ view: some View, more: (Int) throws -> Void, own: () throws -> Void) async throws {
        let window = try show(view)
        defer { window.isHidden = true }
        #expect(await eventually { scrollView(in: window).map { $0.contentSize.height > 2 * $0.bounds.height && below($0) < 20 } ?? false })
        let scroll = try #require(scrollView(in: window))
        // Laid out and settled at the end.
        try await Task.sleep(for: .milliseconds(800))
        for i in 0..<4 {
            try more(i)
            try await Task.sleep(for: .milliseconds(120))
        }
        #expect(await eventually(.seconds(3)) { below(scroll) < 20 }, "at the end, it goes on there: \(below(scroll))")
        let up = scroll.contentOffset.y - 600
        scroll.setContentOffset(CGPoint(x: 0, y: up), animated: false)
        try await Task.sleep(for: .milliseconds(300))
        for i in 4..<8 {
            try more(i)
            try await Task.sleep(for: .milliseconds(150))
        }
        try await Task.sleep(for: .milliseconds(600))
        #expect(abs(scroll.contentOffset.y - up) < 40, "scrolled up, it stays: moved by \(scroll.contentOffset.y - up)")
        try own()
        #expect(await eventually(.seconds(3)) { below(scroll) < 20 }, "what is sent from here shows: \(below(scroll))")
    }

    /// The rows before the first come as the reader gets near it, and what they see stays.
    @Test func earlierRowsComeAsTheReaderNearsThem() async throws {
        let (host, session) = try connected()
        // One line each, so that the first rows there are don't fill much more than the screen.
        func reply(_ seq: Int) -> Data {
            Data(#"{"t":"event","s":"codex:a","seq":\#(seq),"at":\#(seq),"kind":"message.assistant","markdown":"Line \#(seq).","final":true}"#.utf8)
        }
        host.demo((1...149).map(reply))
        let window = try show(NavigationStack { SessionView(host: host, session: session) }.environment(try model()).environment(AppLock()))
        defer { window.isHidden = true }
        #expect(await eventually { scrollView(in: window).map { $0.contentSize.height > $0.bounds.height && below($0) < 20 } ?? false })
        let scroll = try #require(scrollView(in: window))
        try await Task.sleep(for: .milliseconds(800))
        #expect(below(scroll) < 20, "it stays at the end as more come before it: \(below(scroll))")
        let one = scroll.contentSize.height
        host.demo([reply(150)])
        try await Task.sleep(for: .milliseconds(800))
        let row = scroll.contentSize.height - one
        // Away from the end.
        scroll.contentOffset.y -= 400
        try await Task.sleep(for: .milliseconds(200))
        var grew = 0
        for n in 0..<80 where scroll.contentOffset.y > 0 {
            let before = below(scroll), height = scroll.contentSize.height
            scroll.contentOffset.y -= 200
            // More at the end, also as earlier ones come: what is read stays all the same.
            let grown = session.items.count
            if n % 3 == 0 { host.demo([reply(200 + n)]) }
            try await Task.sleep(for: .milliseconds(60))
            let more = CGFloat(session.items.count - grown) * row
            #expect(abs(below(scroll) - before - 200 - more) < 1, "moved by \(below(scroll) - before - more)")
            if scroll.contentSize.height > height { grew += 1 }
        }
        #expect(grew >= 3)
        // From the first row to the last, all are there.
        #expect(scroll.contentOffset.y <= 0)
        #expect(scroll.contentSize.height > 150 * 30)
    }

    @Test func aSideAnswerBeingWritten() async throws {
        let (host, session) = try connected()
        func say(_ fields: String) { host.demo([Data(("{" + fields + "}").utf8)]) }
        func update(_ id: String, _ state: String, _ more: String) {
            let seq = session.lastSeq + 1
            say(#""t":"event","s":"codex:a","seq":\#(seq),"at":\#(seq),"kind":"side.updated","side":"s1","command_id":"\#(id)","state":"\#(state)"\#(more)"#)
        }
        let long = Array(repeating: "A line of an answer long enough to read.", count: 60).joined(separator: "\\n\\n")
        update("c1", "asking", #","question":"One?""#)
        update("c1", "answered", #","answer":"\#(long)""#)
        update("c2", "asking", #","question":"Two?""#)
        try await check(SideChatSheet(host: host, session: session, vocabulary: [])) { i in
            let text = Array(repeating: "Another line.", count: (i + 1) * 4).joined(separator: "\\n\\n")
            say(#""t":"side.partial","s":"codex:a","side":"s1","command_id":"c2","text":"\#(text)""#)
        } own: {
            update("c2", "answered", #","answer":"Done.""#)
            host.ask("Three?", beside: session)
        }
    }

    @Test func aTimeline() async throws {
        let (host, session) = try connected()
        func reply(_ seq: Int) -> Data {
            let text = Array(repeating: "A line of a reply long enough to read.", count: 6).joined(separator: "\\n\\n")
            return Data(#"{"t":"event","s":"codex:a","seq":\#(seq),"at":\#(seq),"kind":"message.assistant","markdown":"\#(text)","final":true}"#.utf8)
        }
        host.demo((1...12).map(reply))
        try await check(NavigationStack { SessionView(host: host, session: session) }.environment(try model()).environment(AppLock())) { i in
            host.demo([reply(20 + i)])
        } own: {
            session.promptHanded(try #require(session.promptAttempt(text: "go on", attachments: [])))
        }
    }
}

/// Which rows of a long list there are.
@MainActor
struct LaidOutEndTests {
    private func ids(_ range: Range<Int>) -> [String] { range.map(String.init) }

    @Test func theLastRowsAre() {
        #expect(LaidOutEnd().start(of: []) == 0)
        #expect(LaidOutEnd().start(of: ids(0..<12)) == 0)
        #expect(LaidOutEnd().start(of: ids(0..<100)) == 60)
    }

    @Test func itStaysAtItsRowAsMoreCome() {
        let end = LaidOutEnd()
        #expect(end.start(of: ids(0..<100)) == 60)
        #expect(end.start(of: ids(0..<130)) == 60)
        // More before it, as earlier ones are read.
        #expect(end.start(of: ids(-50..<130)) == 110)
        // Too many: the last ones again.
        #expect(end.start(of: ids(0..<361)) == 321)
        #expect(end.start(of: ids(0..<362)) == 321)
        // Its row is gone.
        #expect(end.start(of: ids(1000..<1100)) == 60)
    }

    @Test func moreComeBeforeIt() {
        let end = LaidOutEnd()
        let all = ids(0..<70)
        #expect(end.start(of: all) == 30)
        end.extend()
        #expect(end.start(of: all) == 10)
        end.extend()
        #expect(end.start(of: all) == 0)
        // All of them, until there are too many.
        #expect(end.start(of: ids(0..<300)) == 0)
        #expect(end.start(of: ids(0..<301)) == 261)
    }

    @Test func aReaderFurtherUpKeepsTheirs() {
        let end = LaidOutEnd()
        #expect(end.start(of: ids(0..<100)) == 60)
        end.atEnd = false
        #expect(end.start(of: ids(0..<500)) == 60)
        // Its row became part of the one before it, and few are left.
        #expect(end.start(of: ids(0..<60)) { $0 == "60" ? 59 : nil } == 59)
        #expect(end.start(of: ids(0..<500)) == 59)
        // Its row alone went, as one that says a command runs.
        #expect(end.start(of: ids(0..<500).filter { $0 != "59" }) == 59)
        // The oldest rows went, it and those before it with them.
        #expect(end.start(of: ids(80..<580)) == 0)
        end.atEnd = true
        #expect(end.start(of: ids(80..<580)) == 460)
        // Another conversation altogether.
        end.atEnd = false
        #expect(end.start(of: ids(1000..<1100)) == 60)
    }
}
