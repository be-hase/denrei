@testable import DenreiKit
import Foundation
import Testing
@testable import Denrei

/// The session list: which section a session is in, what a device may do with it, and what is
/// said of one that ends. Sessions started from the app, and those of a Mac with denrei 0.1.4
/// or older, which may be attached at the Mac.
@MainActor
struct SessionListTests {
    /// `mac`: what its Mac has answered about what it takes, and resumes.
    private func session(_ fields: String, agent: String = "claude", launch: String? = nil, on mac: Mac = .silent) throws -> SessionModel {
        let reference = launch.map { #","launch":{"id":"k1","# + $0 + "}" } ?? ""
        let s = try SessionModel.told(
            #"{"id":"\#(agent):6f1e","agent":"\#(agent)","cwd":"/w/app","last_seq":1,"# + fields + reference + "}")
        if mac != .silent { s.host.models = [.claude: [], .codex: []] }
        if mac == .resumes { s.host.resumeAgents = [.claude, .codex] }
        return s
    }

    private enum Mac { case silent, resumesNothing, resumes }

    /// The notices of a session's timeline.
    private func notices(_ events: [String]) throws -> [String] {
        let s = try session(#""surface":"launched","rc":true,"status":"active","turn":"idle""#)
        for (i, fields) in events.enumerated() { s.apply(#"{"t":"event","s":"claude:6f1e","seq":\#(i + 2),"at":1,"# + fields + "}", live: true) }
        return s.items.compactMap { if case .notice(let said, _) = $0.kind { said.text } else { nil } }
    }

    @Test func aSessionIsInOneOfFourSections() throws {
        func section(rc: Bool = true, status: String = "active", turn: String = "idle", surface: String = "launched") throws -> SessionSection {
            try session(#""surface":"\#(surface)","rc":\#(rc),"status":"\#(status)","turn":"\#(turn)""#).section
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

    @Test func sessionsOfAProjectAreTogetherAndTheLatestFirst() throws {
        func session(_ id: String, _ cwd: String, _ at: Int, turn: String = "idle") throws -> SessionModel {
            let s = try SessionModel.told(
                #"{"id":"\#(id)","agent":"claude","cwd":"\#(cwd)","last_seq":1,"surface":"launched","rc":true,"status":"active","turn":"\#(turn)"}"#)
            s.apply(#"{"t":"event","s":"\#(id)","seq":2,"at":\#(at),"kind":"message.assistant","final":true,"markdown":"done"}"#, live: true)
            return s
        }
        let sessions = try [
            session("a", "/Users/me/src/shop", 1000), session("b", "/Users/me/src/notes", 3000),
            session("c", "/Users/other/src/shop/.claude/worktrees/calm-river", 4000),
            // Both run: the later one doesn't pass the other.
            session("d", "/Users/me/src/api", 5000, turn: "running"), session("e", "/Users/me/work/api", 6000, turn: "running"),
            session("f", "/Users/me/src/notes", 9000, turn: "awaiting_approval"),
        ]
        let said = SessionProject.grouped(sessions).map { $0.project.name + ": " + $0.sessions.map(\.id).joined(separator: " ") }
        #expect(said == ["src/api: d", "work/api: e", "notes: f b", "shop: c a"])
        #expect(SessionProject.grouped([]).isEmpty)
        // Whichever did something last, those that run are as placed as each other.
        #expect(sessions[3].placedAt == sessions[4].placedAt && sessions[1].placedAt > sessions[0].placedAt)
    }

    @Test func oneStartedFromTheAppIsEndedThenResumed() throws {
        for agent in ["claude", "codex"] {
            let held = agent == "claude" ? #""held":"daemon""# : #""attach_hint":"codex resume 6f1e""#
            for turn in ["idle", "running", "awaiting_approval"] {
                let s = try session(#""surface":"launched","rc":true,"status":"active","turn":"\#(turn)""#, agent: agent, launch: held, on: .resumes)
                #expect(s.actions == [.end, .rename] && s.may.settings)
            }
            for status in ["active", "closed"] {
                let s = try session(#""surface":"launched","rc":false,"status":"\#(status)","turn":"idle""#, agent: agent, launch: held, on: .resumes)
                #expect(s.actions == [.resume, .rename] && !s.may.settings)
                #expect(s.may.endedSays == String(localized: "This session has ended."))
            }
        }
        // Before the Mac has answered whether it resumes: where the conversation is says that
        // the Mac runs it itself, so nothing is left to end.
        let ended = try session(#""surface":"launched","rc":false,"status":"active","turn":"idle""#, launch: #""held":"released""#)
        #expect(ended.actions == [.rename])
    }

    @Test func oneAttachedAtAnOlderMacIsDisconnected() throws {
        // The Mac answered, and resumes nothing.
        func session(_ fields: String, launch: String? = nil) throws -> SessionModel {
            try self.session(fields, launch: launch, on: .resumesNothing)
        }
        for surface in ["terminal", "desktop"] {
            let on = try session(#""surface":"\#(surface)","rc":true,"status":"active","turn":"running""#)
            #expect(on.actions == [.disconnect, .rename])
            #expect(on.may.disconnectSays.contains(String(localized: "Its agent keeps running at the Mac. To continue on this device later, close the session at the Mac, update Denrei for Mac, and resume it here.")))
            // Off: its agent may have it open there still.
            let off = try session(#""surface":"\#(surface)","rc":false,"status":"active","turn":"idle""#)
            #expect(off.actions == [.rename] && off.may.maybeOpenAtMac)
            #expect(off.may.endedSays == String(localized: "This session has ended here. It may still be open at the Mac."))
            // Closed at the Mac: resumed once the Mac is updated.
            let closed = try session(#""surface":"\#(surface)","rc":false,"status":"closed","turn":"idle""#)
            #expect(closed.actions == [.rename] && !closed.may.maybeOpenAtMac)
            #expect(closed.may.endedSays == String(localized: "This session has ended. Update Denrei for Mac to resume it here."))
        }
        // One it started from the app: End, also while its agent may still run after it.
        let launched = try session(#""surface":"launched","rc":true,"status":"active","turn":"idle""#, launch: #""attach_hint":"claude attach 6f1e""#)
        #expect(launched.actions == [.end, .rename])
        let left = try session(#""surface":"launched","rc":false,"status":"active","turn":"idle""#, launch: #""attach_hint":"claude attach 6f1e""#)
        #expect(left.section == .ended && left.actions == [.end, .rename])
        #expect(left.may.endedSays == String(localized: "Its agent may still be running on the Mac. End the session to stop it."))
        // The Mac updated, which the app asks for: those it had attached are resumed.
        let off = try session(#""surface":"terminal","rc":false,"status":"active","turn":"idle""#)
        #expect(off.host.asksAgain(.claude))
        off.host.resumeAgents = [.claude]
        #expect(!off.host.asksAgain(.claude))
        #expect(off.actions == [.resume, .rename])
    }

    @Test func endSaysWhatStopsAndThatTheConversationStays() throws {
        let fields = #""surface":"launched","rc":true,"status":"active","turn":"#
        let idle = try session(fields + #""idle""#)
        let stays = String(localized: "The conversation stays, and you can resume it at any time.")
        #expect(idle.may.endSays == String(localized: "Its agent stops on the Mac.") + "\n" + stays)
        // A turn, or a background task it left running; what is only scheduled isn't under way.
        let interrupted = String(localized: "Its agent stops on the Mac, and the work under way is interrupted.") + "\n" + stays
        #expect(try session(fields + #""running""#).may.endSays == interrupted)
        #expect(try session(fields + #""awaiting_approval""#).may.endSays == interrupted)
        #expect(try session(fields + #""idle","background":[{"id":"b","kind":"shell"}]"#).may.endSays == interrupted)
        let scheduled = try session(fields + #""idle","background":[{"id":"b","kind":"schedule"}]"#)
        #expect(scheduled.may.endSays
            == idle.may.endSays + "\n" + String(localized: "What is scheduled in it won't run while it's ended."))
        let waiting = try session(fields + #""idle","queue":1"#)
        #expect(waiting.may.endSays.hasSuffix(String(localized: "Instructions still waiting are discarded.")))
        // It asks only when something is lost: an idle session can be resumed at any time.
        #expect(!idle.may.endAsks && !idle.may.staysAtMac)
        #expect(scheduled.may.endAsks && waiting.may.endAsks)
        for busy in [#""running""#, #""awaiting_approval""#, #""idle","background":[{"id":"b","kind":"shell"}]"#,
                     #""idle","subagents":[{"id":"s","agent_type":"Explore"}]"#] {
            #expect(try session(fields + busy).may.endAsks)
        }
        // An older Mac doesn't resume it here.
        idle.host.models = [.claude: []]
        #expect(idle.may.endSays.hasSuffix(String(localized: "The conversation stays, and you can continue it at the Mac.")))
        #expect(idle.may.endAsks)
    }

    /// What was started at the Mac goes on there: End says so, whatever runs.
    @Test func endingWhatTheMacRunsSaysThatItStays() throws {
        let on = #""surface":"launched","rc":true,"status":"active","turn":"#
        let stays = String(localized: "This session ends here, and its conversation stays open at the Mac.")
        let there = try session(on + #""running","turn_at_mac":true,"background":[{"id":"k","kind":"subagent","by":"mac"}]"#)
        #expect(there.may.endAsks && there.may.endSays == stays)
        // One that may be the session's, or a turn of its own, is.
        #expect(try session(on + #""idle","background":[{"id":"k","kind":"shell","by":"unsure"}]"#).may.endAsks)
        #expect(try session(on + #""running","background":[{"id":"k","kind":"shell","by":"mac"}]"#).may.endAsks)
        #expect(try session(on + #""running","turn_at_mac":true"#).may.staysAtMac)
        #expect(try !session(on + #""running","background":[{"id":"k","kind":"shell","by":"mac"}]"#).may.staysAtMac)
        #expect(try session(on + #""idle","background":[{"id":"k","kind":"shell","by":"mac"}]"#).may.staysAtMac)
        let atMac = #""held":"mac","mac":{"place":"terminal","state":"busy"}"#
        #expect(try session(on + #""idle","queue":1"#, launch: atMac).may.staysAtMac)
        // Its schedule goes on there too.
        let scheduled = try session(on + #""idle","background":[{"id":"b","kind":"schedule"}]"#, launch: atMac)
        #expect(scheduled.may.endAsks && scheduled.may.endSays == stays)
        #expect(try session(on + #""idle","queue":1"#, launch: atMac).may.endAsks)
    }

    /// A turn at the Mac puts the session where a turn of its own would.
    @Test func aTurnAtTheMacShowsAsOne() throws {
        func atMac(_ state: String) throws -> SessionModel {
            try session(#""surface":"launched","rc":true,"status":"active","turn":"idle""#,
                        launch: #""held":"mac","mac":{"place":"terminal","state":"\#(state)","since":1000}"#)
        }
        let busy = try atMac("busy"), waiting = try atMac("waiting")
        #expect(busy.section == .running && busy.activity == .thinking)
        #expect(busy.activitySince == Date(timeIntervalSince1970: 1))
        #expect(waiting.section == .needsYou && waiting.activity == .waitingAtMac)
        for state in ["idle", "background", "suspended", "unknown"] {
            let s = try atMac(state)
            #expect(s.section == .idle && s.activity == nil && !s.turnRuns)
        }
        // Its tool calls stay open, and it can't be stopped from here.
        #expect(busy.turnRuns && waiting.turnRuns && !busy.stoppable)
    }

    @Test func oneOpenAtTheMacStaysOpenThere() throws {
        let on = #""surface":"launched","rc":true,"status":"active","turn":"idle""#
        let atMac = try session(on, launch: #""held":"mac""#, on: .resumes)
        let stays = String(localized: "This session ends here, and its conversation stays open at the Mac.")
        #expect(atMac.may.endSays == stays && atMac.may.endAsks)
        // Ended: until the Mac says it was closed there.
        let ended = try session(#""surface":"launched","rc":false,"status":"active","turn":"idle""#, launch: #""held":"mac""#, on: .resumes)
        #expect(ended.may.maybeOpenAtMac && ended.actions == [.resume, .rename])
        #expect(ended.may.endedSays == String(localized: "This session has ended here. It may still be open at the Mac."))
        ended.welcomed(#"{"id":"claude:6f1e","agent":"claude","cwd":"/w/app","last_seq":1,"surface":"launched","rc":false,"status":"active","turn":"idle","launch":{"id":"k1","held":"released"}}"#)
        #expect(!ended.may.maybeOpenAtMac && ended.may.endedSays == String(localized: "This session has ended."))

        // Several of them.
        let hosts = FakeHosts()
        func ending(_ helds: [String]) -> String {
            let sessions = helds.enumerated().map { n, held in
                #"{"id":"claude:\#(n)","agent":"claude","cwd":"/w/a","surface":"launched","rc":true,"status":"active","turn":"idle","launch":{"id":"k\#(n)","held":"\#(held)"}}"#
            }
            hosts.connection.demo([Data(#"{"t":"welcome","clock":1,"host":{"name":"mac"},"sessions":[\#(sessions.joined(separator: ","))]}"#.utf8)])
            return EndItem.message(hosts.connection.ends)
        }
        let some = ending(["mac", "daemon"])
        #expect(some.hasPrefix(String(localized: "Their agents stop on the Mac, and work under way is interrupted.")))
        #expect(some.hasSuffix(String(localized: "The ones open at the Mac stay open there.")))
        #expect(ending(["mac"]) == String(localized: "These sessions end here, and their conversations stay open at the Mac."))
        #expect(!ending(["daemon"]).contains(String(localized: "The ones open at the Mac stay open there.")))
    }

    @Test func endNamesTheLaunchItWasAskedFor() throws {
        let host = FakeHosts().connection
        func welcome(_ launch: String) -> Data {
            Data(#"{"t":"welcome","clock":1,"host":{"name":"mac","version":"1"},"sessions":[{"id":"claude:6f1e","agent":"claude","cwd":"/w/app","surface":"launched","rc":true,"status":"active","turn":"idle","last_seq":1\#(launch)}]}"#.utf8)
        }
        host.demo([welcome(#","launch":{"id":"k1","held":"daemon"}"#)])
        let session = try #require(host.sessions["claude:6f1e"])
        let asked = EndRequest(session: session, command: session.endCommand)
        // Another device ended it and resumed the conversation while the confirmation was up.
        host.demo([welcome(#","launch":{"id":"k2","held":"daemon"}"#)])
        guard case .sessionEnd(.launch("k1")) = asked.command else { Issue.record("\(asked.command)"); return }
        guard case .sessionEnd(.launch("k2")) = session.endCommand else { Issue.record("not the new one"); return }
        #expect(host.ends.map(\.target) == [.launch("k2")])
        // No launch known: by the session.
        host.demo([welcome("")])
        guard case .sessionEnd(.session("claude:6f1e")) = session.endCommand else { Issue.record("not by session"); return }
    }

    @Test func sessionsToEndAreToldApartByTheirDirectories() throws {
        let host = FakeHosts().connection
        func s(_ id: String, _ dir: String, _ held: String) -> String {
            #"{"id":"claude:\#(id)","agent":"claude","cwd":"/Users/me/\#(dir)","title":"Fix the tests","surface":"launched","rc":true,"status":"active","turn":"idle","launch":{"id":"k\#(id)","held":"\#(held)"}}"#
        }
        host.demo([Data(#"{"t":"welcome","clock":1,"host":{"name":"mac","version":"1"},"sessions":[\#(s("1", "work/api", "mac")),\#(s("2", "oss/api", "daemon"))]}"#.utf8)])
        let items = host.ends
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
}
