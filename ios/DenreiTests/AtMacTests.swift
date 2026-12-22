@testable import DenreiKit
import Foundation
import Testing
@testable import Denrei

/// Where a launched Claude Code conversation is, and Continue at Mac: when it is offered,
/// what is sent, what the answer says, and how refusals read.
@MainActor
struct AtMacTests {
    private func session(_ fields: String, launch: String? = nil) throws -> SessionModel {
        let reference = launch.map { #","launch":{"id":"k1","#  + $0 + "}" } ?? ""
        let json = #"{"t":"welcome","host":{"name":"mac"},"clock":1,"sessions":[{"cwd":"/w/app","last_seq":1,"synced":true,"#
            + fields + reference + "}]}"
        guard case .welcome(let w) = try ServerMessage(json: Data(json.utf8)), let s = w.sessions.first else {
            throw DenreiError.malformed("welcome")
        }
        return SessionModel(summary: s)
    }

    private let claude = #""id":"claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c","agent":"claude","surface":"launched","status":"active""#

    @Test func continueAtMacIsForAClaudeConversationTheMacsDenreiHas() throws {
        let running = try session(claude + #","rc":true,"turn":"idle""#, launch: #""held":"daemon""#)
        #expect(running.held == .daemon && running.continuableAtMac && !running.openAtMac)
        // Let go of already: still offered, and the Mac answers at once.
        let released = try session(claude + #","rc":true,"turn":"idle""#, launch: #""held":"released""#)
        #expect(released.held == .released && released.continuableAtMac)
        // Being let go of: offered, and the Mac answers that it is.
        let releasing = try session(claude + #","rc":true,"turn":"idle""#, launch: #""held":"releasing""#)
        #expect(releasing.held == .releasing && releasing.continuableAtMac && !releasing.freeAtMac)
        // Open at the Mac: nothing to let go of.
        let atMac = try session(claude + #","rc":true,"turn":"idle""#, launch: #""held":"mac""#)
        #expect(atMac.openAtMac && !atMac.continuableAtMac)
        // Held by a process the Mac couldn't end: nothing to offer.
        let leftover = try session(claude + #","rc":true,"turn":"idle""#, launch: #""held":"leftover""#)
        #expect(leftover.held == .leftover && !leftover.continuableAtMac && !leftover.openAtMac)
        // A Mac that doesn't say where the conversation is doesn't take `session.release`.
        let older = try session(claude + #","rc":true,"turn":"idle""#, launch: #""attach_hint":"claude attach b3372839""#)
        #expect(older.held == nil && !older.continuableAtMac)
        // A value this app doesn't know reads as none.
        #expect(try session(claude + #","rc":true,"turn":"idle""#, launch: #""held":"elsewhere""#).held == nil)
        // Not with remote control off, nor once closed.
        #expect(try !session(claude + #","rc":false,"turn":"idle""#, launch: #""held":"released""#).continuableAtMac)
        let closed = try session(#""id":"claude:b3","agent":"claude","surface":"launched","status":"closed","rc":false,"turn":"idle""#,
                                 launch: #""held":"mac""#)
        #expect(!closed.continuableAtMac && !closed.openAtMac)
        // Codex, and a session started at the Mac: not.
        #expect(try !session(#""id":"codex:019b","agent":"codex","surface":"launched","status":"active","rc":true,"turn":"idle""#,
                             launch: #""attach_hint":"codex resume 019b""#).continuableAtMac)
        #expect(try !session(#""id":"claude:6f1e","agent":"claude","surface":"terminal","status":"active","rc":true,"turn":"idle""#)
            .continuableAtMac)
    }

    @Test func letGoingWaitsOnlyForATurnTheMacsDenreiRuns() throws {
        #expect(try session(claude + #","rc":true,"turn":"running""#, launch: #""held":"daemon""#).releaseWaitsForTurn)
        #expect(try session(claude + #","rc":true,"turn":"awaiting_approval""#, launch: #""held":"daemon""#).releaseWaitsForTurn)
        #expect(try !session(claude + #","rc":true,"turn":"idle""#, launch: #""held":"daemon""#).releaseWaitsForTurn)
        #expect(try !session(claude + #","rc":true,"turn":"running""#, launch: #""held":"released""#).releaseWaitsForTurn)
    }

    @Test func theCommandAtTheMacIsShownOnlyOnceTheConversationIsFree() throws {
        let id = "b3372839-fda9-47d8-b7f2-3e6aa5b5761c"
        // Still run by the Mac's denrei, open at the Mac already, or held by a process the Mac
        // couldn't end: no command, whatever the Mac sends.
        for held in ["daemon", "releasing", "mac", "leftover"] {
            let s = try session(claude + #","rc":true,"turn":"idle""#,
                                launch: #""held":""# + held + #"","attach_hint":"claude --resume b3""#)
            #expect(s.commandAtMac == nil && !s.freeAtMac)
        }
        let hinted = try session(claude + #","rc":true,"turn":"idle""#,
                                 launch: #""held":"released","attach_hint":"claude --resume b3""#)
        #expect(hinted.freeAtMac && hinted.commandAtMac == "claude --resume b3")
        let bare = try session(claude + #","rc":true,"turn":"idle""#, launch: #""held":"released""#)
        #expect(bare.commandAtMac == "claude --resume \(id)")
        // A Mac that doesn't say where it is: its own hint only.
        let older = try session(claude + #","rc":true,"turn":"idle""#, launch: #""attach_hint":"claude attach b3""#)
        #expect(older.commandAtMac == "claude attach b3")
        // A Mac that doesn't say where the conversation is: its hint stands offline too.
        #expect(older.commandAtMac(online: false) == "claude attach b3")
        #expect(try session(claude + #","rc":true,"turn":"idle""#, launch: #""id2":"x""#).commandAtMac == nil)
    }

    @Test func theAnswerSaysWhetherTheMacHasLetGo() throws {
        func result(_ json: String) throws -> CommandResult {
            try JSONDecoder().decode(CommandResult.self, from: Data(json.utf8))
        }
        let now = try result(#"{"t":"result","command_id":"c","ok":true,"message":"denrei let go of the conversation; continue it at the Mac with claude --resume b3","detail":{"code":"released","hint":"claude --resume b3"},"data":{"held":"released","attach_hint":"claude --resume b3"}}"#)
        #expect(Release(now) == Release(when: .now))
        // Its Claude Code is ending.
        let soon = try result(#"{"t":"result","command_id":"c","ok":true,"message":"…","detail":{"code":"releasing"},"data":{"held":"releasing"}}"#)
        #expect(Release(soon) == Release(when: .soon))
        let later = try result(#"{"t":"result","command_id":"c","ok":true,"message":"…","detail":{"code":"release_after_turn"},"data":{"held":"daemon"}}"#)
        #expect(Release(later) == Release(when: .afterTurn))
    }

    @Test func theCommandToContinueAtMacFollowsTheSessionAsItIs() throws {
        let claude = self.claude + #","rc":true,"turn":"idle""#
        // Let go of: the session's own command.
        let free = try session(claude, launch: #""held":"released","attach_hint":"claude --resume b3""#)
        #expect(free.commandToContinueAtMac(online: true) == "claude --resume b3")
        // The connection lost: what the app last heard may be out of date.
        #expect(free.commandToContinueAtMac(online: false) == nil && free.commandAtMac(online: false) == nil)
        #expect(free.commandAtMac(online: true) == "claude --resume b3")
        // Taken up again (an instruction since), being let go of, open at the Mac already,
        // or held by a process the Mac couldn't end: none, whatever was answered before.
        for held in ["daemon", "releasing", "mac", "leftover"] {
            let s = try session(claude, launch: #""held":"\#(held)","attach_hint":"claude --resume b3""#)
            #expect(s.commandToContinueAtMac(online: true) == nil)
        }
    }

    @Test func continueAtMacSendsTheReleaseWithItsInterrupt() throws {
        func sent(_ interrupt: Bool) throws -> [String: Any]? {
            try JSONSerialization.jsonObject(with: JSONEncoder().encode(Command(.sessionRelease(session: "claude:b3", interrupt: interrupt))))
                as? [String: Any]
        }
        #expect(try sent(false)?["op"] as? String == "session.release" && sent(false)?["s"] as? String == "claude:b3")
        #expect(try sent(false)?["interrupt"] == nil && sent(true)?["interrupt"] as? Bool == true)
        #expect(Command.Op.sessionRelease(session: "claude:b3").channelOnly)
        #expect(LaunchRefusal.Kind(.sessionRelease(session: "claude:b3")) == .release)
    }

    @Test func refusalsReadClearly() {
        // An older Mac doesn't know the command.
        #expect(LaunchRefusal.text(HostConnection.CommandFailed(code: "unsupported", message: nil), for: .release)
            == String(localized: "Update denrei for Mac to continue sessions at the Mac from this device."))
        // An instruction while the conversation is open at the Mac: the app's words, the Mac's
        // adding nothing.
        let atMac = HostConnection.CommandFailed(
            code: "at_mac", message: MacText("the conversation is open at the Mac; close it there, then send again",
                                             detail: .object(["code": .string("open_at_mac")])))
        #expect(atMac.userText == String(localized: "This conversation is open at the Mac. Close it there to continue here."))
        // While the Mac lets go after the turn: its words, as they are.
        let releasing = MacText("denrei lets go of this conversation when its turn ends; send it again once the conversation is free",
                                detail: .object(["code": .string("busy_releasing")]))
        #expect(HostConnection.CommandFailed(code: "busy", message: releasing).userText == releasing.userText)
        // Any other refusal reads as any command's.
        let other = HostConnection.CommandFailed(code: "rc_off", message: nil)
        #expect(LaunchRefusal.text(other, for: .release) == other.userText)
    }

    @Test func pastConversationsOpenAtTheMacCantBePicked() {
        let page = PastConversations(data: .object([
            "conversations": .array([
                .object(["id": .string("a"), "running": .bool(true), "at_mac": .bool(true)]),
                .object(["id": .string("b"), "running": .bool(true)]),
                .object(["id": .string("c")]),
            ]),
        ]))
        #expect(page.conversations.map(\.atMac) == [true, false, false])
        #expect(page.conversations.map(\.available) == [false, false, true])
    }

    @Test func claudeCodeInTheMacsDenreiTakesSettingsDuringATurn() throws {
        let host = FakeHosts().connection
        host.demo([Data(#"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac"}}"#.utf8)], path: .local)
        let turn = try session(claude + #","rc":true,"turn":"running""#, launch: #""held":"daemon""#)
        #expect(turn.takesSettingsAnytime && turn.settingsBlocked(in: host) == nil)
        // A Mac that doesn't say where the conversation is restarts Claude Code for them.
        let older = try session(claude + #","rc":true,"turn":"running""#, launch: #""attach_hint":"claude attach b3""#)
        #expect(!older.takesSettingsAnytime
            && older.settingsBlocked(in: host) == String(localized: "A turn is running. Settings can be changed once it has ended."))
        // Codex waits for the turn.
        let codex = try session(#""id":"codex:019b","agent":"codex","surface":"launched","status":"active","rc":true,"turn":"running""#,
                                launch: #""attach_hint":"codex resume 019b""#)
        #expect(codex.settingsBlocked(in: host) != nil)
    }
}
