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
            #expect(on.disconnectMessage(in: host).contains(String(localized: "Its agent keeps running at the Mac. To continue on this device later, close the session at the Mac, update denrei for Mac, and resume it here.")))
            // Off: its agent may have it open there still.
            let off = try session(#""surface":"\#(surface)","rc":false,"status":"active","turn":"idle""#)
            #expect(off.actions(in: host) == [.rename] && off.maybeOpenAtMac)
            #expect(off.endedText(in: host) == String(localized: "This session has ended here. It may still be open at the Mac."))
            // Closed at the Mac: resumed once the Mac is updated.
            let closed = try session(#""surface":"\#(surface)","rc":false,"status":"closed","turn":"idle""#)
            #expect(closed.actions(in: host) == [.rename] && !closed.maybeOpenAtMac)
            #expect(closed.endedText(in: host) == String(localized: "This session has ended. Update denrei for Mac to resume it here."))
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
        #expect(try session(fields + #""idle","background":[{"id":"b","kind":"schedule"}]"#).endMessage(in: host)
            == idle.endMessage(in: host))
        // An older Mac doesn't resume it here.
        host.models = [.claude: []]
        #expect(idle.endMessage(in: host).hasSuffix(String(localized: "The conversation stays, and you can continue it at the Mac.")))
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
