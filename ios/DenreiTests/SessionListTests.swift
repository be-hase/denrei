@testable import DenreiKit
import Foundation
import Testing
@testable import Denrei

/// The session list: which section a session is in, what a device may do with it, and what is
/// said of one that ends. Sessions started from the app, and those of a Mac with denrei 0.1.4
/// or older, which may be attached at the Mac.
@MainActor
struct SessionListTests {
    private func session(_ fields: String, agent: String = "claude", launch: String? = nil) throws -> SessionModel {
        let reference = launch.map { #","launch":{"id":"k1","# + $0 + "}" } ?? ""
        let json = #"{"t":"welcome","host":{"name":"mac"},"clock":1,"sessions":[{"id":"\#(agent):6f1e","agent":"\#(agent)","cwd":"/w/app","last_seq":1,"#
            + fields + reference + "}]}"
        guard case .welcome(let w) = try ServerMessage(json: Data(json.utf8)), let s = w.sessions.first else {
            throw DenreiError.malformed("welcome")
        }
        return SessionModel(summary: s)
    }

    private func event(_ seq: Int, _ fields: String) throws -> Event {
        let json = #"{"t":"event","s":"claude:6f1e","seq":\#(seq),"at":1,"# + fields + "}"
        guard case .event(let e) = try ServerMessage(json: Data(json.utf8)) else { throw DenreiError.malformed("event") }
        return e
    }

    /// The notices of a session's timeline.
    private func notices(_ events: [String]) throws -> [String] {
        let s = try session(#""surface":"launched","rc":true,"status":"active","turn":"idle""#)
        for (i, fields) in events.enumerated() { try s.apply(event(i + 1, fields), live: true) }
        return s.items.compactMap { if case .notice(let text, _) = $0.kind { text } else { nil } }
    }

    @Test func aSessionIsInOneOfFourSections() throws {
        func section(rc: Bool = true, status: String = "active", turn: String = "idle", surface: String = "launched") throws -> SessionSection {
            try session(#""surface":"\#(surface)","rc":\#(rc),"status":"\#(status)","turn":"\#(turn)""#).summary.section
        }
        #expect(SessionSection.allCases == [.needsYou, .running, .idle, .ended])
        for surface in ["launched", "terminal", "desktop"] {
            #expect(try section(turn: "awaiting_approval", surface: surface) == .needsYou)
            #expect(try section(turn: "running", surface: surface) == .running)
            #expect(try section(turn: "stopping", surface: surface) == .running)
            #expect(try section(surface: surface) == .idle)
            // rc off, whatever turn it still shows, and closed.
            for turn in ["idle", "running", "stopping", "awaiting_approval"] {
                #expect(try section(rc: false, turn: turn, surface: surface) == .ended)
            }
            #expect(try section(rc: false, status: "closed", surface: surface) == .ended)
        }
    }

    @Test func oneStartedFromTheAppIsEndedThenResumed() throws {
        let host = FakeHosts().connection
        host.models = [.claude: [], .codex: []]
        host.resumeAgents = [.claude, .codex]
        for agent in ["claude", "codex"] {
            let held = agent == "claude" ? #""held":"daemon""# : #""attach_hint":"codex resume 6f1e""#
            for turn in ["idle", "running", "awaiting_approval"] {
                let s = try session(#""surface":"launched","rc":true,"status":"active","turn":"\#(turn)""#, agent: agent, launch: held)
                #expect(s.actions(in: host) == [.end, .rename] && s.hasSettings)
            }
            for status in ["active", "closed"] {
                let s = try session(#""surface":"launched","rc":false,"status":"\#(status)","turn":"idle""#, agent: agent, launch: held)
                #expect(s.actions(in: host) == [.resume, .rename] && !s.hasSettings)
                #expect(s.endedText(in: host) == String(localized: "This session has ended."))
            }
        }
        // Before the Mac has answered whether it resumes: where the conversation is says that
        // the Mac runs it itself, so nothing is left to end.
        let early = FakeHosts().connection
        let ended = try session(#""surface":"launched","rc":false,"status":"active","turn":"idle""#, launch: #""held":"released""#)
        #expect(ended.actions(in: early) == [.rename])
    }

    @Test func oneAttachedAtAnOlderMacIsDisconnected() throws {
        let host = FakeHosts().connection
        // The Mac answered, and resumes nothing.
        host.models = [.claude: [], .codex: []]
        for surface in ["terminal", "desktop"] {
            let on = try session(#""surface":"\#(surface)","rc":true,"status":"active","turn":"running""#)
            #expect(on.actions(in: host) == [.disconnect, .rename])
            #expect(on.disconnectMessage(in: host).contains(String(localized: "Its agent keeps running at the Mac. To continue on this device later, close the session at the Mac, update Denrei for Mac, and resume it here.")))
            // Off: its agent may have it open there still.
            let off = try session(#""surface":"\#(surface)","rc":false,"status":"active","turn":"idle""#)
            #expect(off.actions(in: host) == [.rename] && off.maybeOpenAtMac)
            #expect(off.endedText(in: host) == String(localized: "This session has ended here. It may still be open at the Mac."))
            // Closed at the Mac: resumed once the Mac is updated.
            let closed = try session(#""surface":"\#(surface)","rc":false,"status":"closed","turn":"idle""#)
            #expect(closed.actions(in: host) == [.rename] && !closed.maybeOpenAtMac)
            #expect(closed.endedText(in: host) == String(localized: "This session has ended. Update Denrei for Mac to resume it here."))
        }
        // One it started from the app: End, also while its agent may still run after it.
        let launched = try session(#""surface":"launched","rc":true,"status":"active","turn":"idle""#, launch: #""attach_hint":"claude attach 6f1e""#)
        #expect(launched.actions(in: host) == [.end, .rename])
        let left = try session(#""surface":"launched","rc":false,"status":"active","turn":"idle""#, launch: #""attach_hint":"claude attach 6f1e""#)
        #expect(left.summary.section == .ended && left.actions(in: host) == [.end, .rename])
        #expect(left.endedText(in: host) == String(localized: "Its agent may still be running on the Mac. End the session to stop it."))
        // The Mac updated, which the app asks for: those it had attached are resumed.
        #expect(host.asksAgain(.claude))
        host.resumeAgents = [.claude]
        #expect(!host.asksAgain(.claude))
        let off = try session(#""surface":"terminal","rc":false,"status":"active","turn":"idle""#)
        #expect(off.actions(in: host) == [.resume, .rename])
    }

    @Test func endSaysWhatStopsAndThatTheConversationStays() throws {
        let host = FakeHosts().connection
        let fields = #""surface":"launched","rc":true,"status":"active","turn":"#
        let idle = try session(fields + #""idle""#)
        let stays = String(localized: "The conversation stays, and you can resume it at any time.")
        #expect(idle.endMessage(in: host) == String(localized: "Its agent stops on the Mac.") + "\n" + stays)
        // A turn, or a background task it left running; what is only scheduled isn't under way.
        let interrupted = String(localized: "Its agent stops on the Mac, and the work under way is interrupted.") + "\n" + stays
        #expect(try session(fields + #""running""#).endMessage(in: host) == interrupted)
        #expect(try session(fields + #""awaiting_approval""#).endMessage(in: host) == interrupted)
        #expect(try session(fields + #""idle","background":[{"id":"b","kind":"shell"}]"#).endMessage(in: host) == interrupted)
        let scheduled = try session(fields + #""idle","background":[{"id":"b","kind":"schedule"}]"#)
        #expect(scheduled.endMessage(in: host)
            == idle.endMessage(in: host) + "\n" + String(localized: "What is scheduled in it won't run while it's ended."))
        let waiting = try session(fields + #""idle","queue":1"#)
        #expect(waiting.endMessage(in: host).hasSuffix(String(localized: "Instructions still waiting are discarded.")))
        // It asks only when something is lost: an idle session can be resumed at any time.
        #expect(!idle.endAsks(in: host) && !idle.staysAtMac(in: host))
        #expect(scheduled.endAsks(in: host) && waiting.endAsks(in: host))
        for busy in [#""running""#, #""awaiting_approval""#, #""idle","background":[{"id":"b","kind":"shell"}]"#,
                     #""idle","subagents":[{"id":"s","agent_type":"Explore"}]"#] {
            #expect(try session(fields + busy).endAsks(in: host))
        }
        // An older Mac doesn't resume it here.
        host.models = [.claude: []]
        #expect(idle.endMessage(in: host).hasSuffix(String(localized: "The conversation stays, and you can continue it at the Mac.")))
        #expect(idle.endAsks(in: host))
    }

    /// What was started at the Mac goes on there: End says so, whatever runs.
    @Test func endingWhatTheMacRunsSaysThatItStays() throws {
        let host = FakeHosts().connection
        let on = #""surface":"launched","rc":true,"status":"active","turn":"#
        let stays = String(localized: "This session ends here, and its conversation stays open at the Mac.")
        let there = try session(on + #""running","turn_at_mac":true,"background":[{"id":"k","kind":"subagent","by":"mac"}]"#)
        #expect(there.endAsks(in: host) && there.endMessage(in: host) == stays)
        // One that may be the session's, or a turn of its own, is.
        #expect(try session(on + #""idle","background":[{"id":"k","kind":"shell","by":"unsure"}]"#).endAsks(in: host))
        #expect(try session(on + #""running","background":[{"id":"k","kind":"shell","by":"mac"}]"#).endAsks(in: host))
        #expect(try session(on + #""running","turn_at_mac":true"#).staysAtMac(in: host))
        #expect(try !session(on + #""running","background":[{"id":"k","kind":"shell","by":"mac"}]"#).staysAtMac(in: host))
        #expect(try session(on + #""idle","background":[{"id":"k","kind":"shell","by":"mac"}]"#).staysAtMac(in: host))
        let atMac = #""held":"mac","mac":{"place":"terminal","state":"busy"}"#
        #expect(try session(on + #""idle","queue":1"#, launch: atMac).staysAtMac(in: host))
        // Its schedule goes on there too.
        let scheduled = try session(on + #""idle","background":[{"id":"b","kind":"schedule"}]"#, launch: atMac)
        #expect(scheduled.endAsks(in: host) && scheduled.endMessage(in: host) == stays)
        #expect(try session(on + #""idle","queue":1"#, launch: atMac).endAsks(in: host))
    }

    /// A turn at the Mac puts the session where a turn of its own would.
    @Test func aTurnAtTheMacShowsAsOne() throws {
        func atMac(_ state: String) throws -> SessionModel {
            try session(#""surface":"launched","rc":true,"status":"active","turn":"idle""#,
                        launch: #""held":"mac","mac":{"place":"terminal","state":"\#(state)","since":1000}"#)
        }
        let busy = try atMac("busy"), waiting = try atMac("waiting")
        #expect(busy.summary.section == .running && busy.activity == .thinking)
        #expect(busy.activitySince == Date(timeIntervalSince1970: 1))
        #expect(waiting.summary.section == .needsYou && waiting.activity == .waitingAtMac)
        for state in ["idle", "background", "suspended", "unknown"] {
            let s = try atMac(state)
            #expect(s.summary.section == .idle && s.activity == nil && !s.turnRuns)
        }
        // Its tool calls stay open, and it can't be stopped from here.
        #expect(busy.turnRuns && waiting.turnRuns && !busy.stoppable)
    }

    @Test func oneOpenAtTheMacStaysOpenThere() throws {
        let host = FakeHosts().connection
        host.models = [.claude: []]
        host.resumeAgents = [.claude]
        let on = #""surface":"launched","rc":true,"status":"active","turn":"idle""#
        let atMac = try session(on, launch: #""held":"mac""#)
        let stays = String(localized: "This session ends here, and its conversation stays open at the Mac.")
        #expect(atMac.endMessage(in: host) == stays && atMac.endAsks(in: host))
        // Ended: until the Mac says it was closed there.
        let ended = try session(#""surface":"launched","rc":false,"status":"active","turn":"idle""#, launch: #""held":"mac""#)
        #expect(ended.maybeOpenAtMac && ended.actions(in: host) == [.resume, .rename])
        #expect(ended.endedText(in: host) == String(localized: "This session has ended here. It may still be open at the Mac."))
        ended.summary.launchHeld = "released"
        #expect(!ended.maybeOpenAtMac && ended.endedText(in: host) == String(localized: "This session has ended."))

        func item(_ open: Bool) -> EndSessionsView.Item {
            .init(target: .launch("k\(open)"), title: "a", agent: .claude, path: "/w/a", staysAtMac: open)
        }
        let some = EndSessionsView.endMessage([item(true), item(false)], in: host)
        #expect(some.hasPrefix(String(localized: "Their agents stop on the Mac, and work under way is interrupted.")))
        #expect(some.hasSuffix(String(localized: "The ones open at the Mac stay open there.")))
        #expect(EndSessionsView.endMessage([item(true)], in: host)
            == String(localized: "These sessions end here, and their conversations stay open at the Mac."))
        #expect(!EndSessionsView.endMessage([item(false)], in: host).contains(String(localized: "The ones open at the Mac stay open there.")))
    }

    @Test func endNamesTheLaunchItWasAskedFor() throws {
        let host = FakeHosts().connection
        func welcome(_ launch: String) -> Data {
            Data(#"{"t":"welcome","clock":1,"host":{"name":"mac","version":"1"},"sessions":[{"id":"claude:6f1e","agent":"claude","cwd":"/w/app","surface":"launched","rc":true,"status":"active","turn":"idle","last_seq":1\#(launch)}]}"#.utf8)
        }
        host.demo([welcome(#","launch":{"id":"k1","held":"daemon"}"#)])
        let asked = host.endRequest(try #require(host.sessions["claude:6f1e"]))
        // Another device ended it and resumed the conversation while the confirmation was up.
        host.demo([welcome(#","launch":{"id":"k2","held":"daemon"}"#)])
        guard case .sessionEnd(.launch("k1")) = asked.command else { Issue.record("\(asked.command)"); return }
        guard case .sessionEnd(.launch("k2")) = host.endCommand(session: "claude:6f1e") else { Issue.record("not the new one"); return }
        #expect(EndSessionsView.items(host).map(\.target) == [.launch("k2")])
        // No launch known: by the session.
        host.demo([welcome("")])
        guard case .sessionEnd(.session("claude:6f1e")) = host.endCommand(session: "claude:6f1e") else { Issue.record("not by session"); return }
    }

    @Test func sessionsToEndInWorktreesAreToldApart() {
        let item = { (id: String, title: String, path: String) in
            EndSessionsView.Item(target: .session(id), title: title, agent: .claude, path: path)
        }
        let whats = EndSessionsView.whats([
            item("a", "Fix", "/w/app/.claude/worktrees/calm-red-fox"), item("b", "Fix", "/w/app/.claude/worktrees/shy-blue-owl"),
            item("c", "Other", "/w/app/.claude/worktrees/old-green-elk"), item("d", "Site", "/w/site"),
        ])
        let worktree = "Claude Code · app · " + String(localized: "Worktree")
        #expect(whats == [
            .session("a"): worktree + " · calm-red-fox", .session("b"): worktree + " · shy-blue-owl",
            .session("c"): worktree, .session("d"): "Claude Code · site",
        ])
    }

    @Test func sessionsToEndAreToldApartByTheirDirectories() throws {
        #expect(EndSessionsView.places(["/Users/me/work/api", "/Users/me/oss/api", "/Users/me/src/shop"]) == [
            "/Users/me/work/api": "work/api", "/Users/me/oss/api": "oss/api", "/Users/me/src/shop": "shop",
        ])
        #expect(EndSessionsView.places(["/Users/me/a/x/api", "/Users/me/b/x/api"]) == [
            "/Users/me/a/x/api": "a/x/api", "/Users/me/b/x/api": "b/x/api",
        ])
        // Nothing more to tell them by: the whole path. One directory twice is one place.
        #expect(EndSessionsView.places(["/api", "/w/api", "/w/api"]) == ["/api": "/api", "/w/api": "/w/api"])

        let host = FakeHosts().connection
        func s(_ id: String, _ dir: String, _ held: String) -> String {
            #"{"id":"claude:\#(id)","agent":"claude","cwd":"/Users/me/\#(dir)","title":"Fix the tests","surface":"launched","rc":true,"status":"active","turn":"idle","launch":{"id":"k\#(id)","held":"\#(held)"}}"#
        }
        host.demo([Data(#"{"t":"welcome","clock":1,"host":{"name":"mac","version":"1"},"sessions":[\#(s("1", "work/api", "mac")),\#(s("2", "oss/api", "daemon"))]}"#.utf8)])
        let items = EndSessionsView.items(host)
        #expect(items.map(\.title) == ["Fix the tests", "Fix the tests"])
        #expect(items.map(\.detail) == ["Claude Code · oss/api", "Claude Code · work/api · " + String(localized: "Open at the Mac")])
    }

    @Test func theTimelineSaysStartedResumedAndEnded() throws {
        #expect(try notices([
            #""kind":"session.connected","by":"device""#,
            #""kind":"session.connected","by":"device""#,
            #""kind":"session.disconnected","by":"device","reason":"ended from iPhone","detail":{"code":"ended_from","device":"iPhone"}"#,
        ]) == [
            String(localized: "Session started from a device"), String(localized: "Session resumed from a device"),
            String(localized: "Session ended from \("iPhone")"),
        ])
        // An older Mac's remote control turned on and off.
        #expect(try notices([
            #""kind":"session.connected","by":"pc""#,
            #""kind":"session.disconnected","by":"device","reason":"turned off from a device","detail":{"code":"turned_off_from_device"}"#,
            #""kind":"session.connected","by":"pc""#,
            #""kind":"session.disconnected","by":"pc","reason":"turned off at the PC","detail":{"code":"turned_off_at_pc"}"#,
            #""kind":"session.disconnected","by":"pc","reason":"the disk is full""#,
        ]) == [
            String(localized: "Session started at the Mac"), String(localized: "Session ended from a device"),
            String(localized: "Session resumed at the Mac"), String(localized: "Session ended at the Mac"),
            String(localized: "Session ended: \("the disk is full")"),
        ])
        // A Mac updated from one: what was attached there has ended, with how to go on.
        let attached = try notices([
            #""kind":"session.disconnected","by":"pc","reason":"it was started at the Mac","detail":{"code":"started_at_mac"}"#,
            #""kind":"session.disconnected","by":"pc","reason":"ended at the Mac with denrei end","detail":{"code":"ended_at_mac"}"#,
        ])
        #expect(attached[0] == String(localized: "Session ended: \(MacText("", detail: .object(["code": .string("started_at_mac")])).userText)"))
        #expect(attached[1] == String(localized: "Session ended at the Mac"))
    }

    @Test func anInstructionDiscardedAsTheSessionEndedSaysSo() {
        func why(_ reason: [String: JSONValue]) -> String {
            SessionModel.why(MacText("rc was turned off (x)", detail: .object(["code": .string("rc_turned_off"), "reason": .object(reason)])))
        }
        let ended = MacText("", detail: .object(["code": .string("session_ended")])).userText
        #expect(why(["code": .string("turned_off_from_device")]) == ended)
        #expect(why(["code": .string("session_ended")]) == ended)
        #expect(why(["code": .string("ended_from"), "device": .string("iPhone")]).contains("iPhone"))
        #expect(SessionModel.why(MacText("20 instructions are already waiting")) == "20 instructions are already waiting")
    }
}
