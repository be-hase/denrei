import CryptoKit
import Foundation
import Testing

@testable import DenreiKit

/// Checks this package against `protocol/vectors/denrei-1.json`.
@Suite struct VectorTests {
    let v = Vectors.shared

    @Test func keysAndIDs() throws {
        for key in v.keys {
            let sk = try P256.Signing.PrivateKey(rawRepresentation: key.secret)
            #expect(sk.publicKey.sec1 == key.public)
            let id = KeyID(publicKey: sk.publicKey)
            #expect(id.bytes == key.id_hex)
            #expect(id.text == key.id)
            #expect(try KeyID(text: key.id) == id)
            #expect(try KeyID(text: key.id.uppercased()) == id)
            #expect(try P256.Signing.PublicKey(sec1: key.public).sec1 == key.public)
        }
    }

    // MARK: Messages

    /// The vector `name`, as JSON.
    private func message(_ name: String) throws -> Data {
        try JSONEncoder().encode(try #require(v.messages[name], "no message vector \(name)"))
    }

    /// `op` as this package sends it, as the vectors' commands are (id "7", their command id
    /// and time), against vector `name`, whatever the order of its keys.
    private func expectCommand(_ op: Command.Op, _ name: String) throws {
        let command = Command(
            op, id: "7", commandID: "0193b2c4-0000-7000-8000-000000000001",
            sentAt: Date(timeIntervalSince1970: 1_765_700_000.123))
        let sent = try JSONSerialization.jsonObject(with: JSONEncoder().encode(command)) as? NSDictionary
        let vector = try JSONSerialization.jsonObject(with: message(name)) as? NSDictionary
        #expect(sent == vector, "\(name)")
    }

    @Test func fileCommand() throws {
        let get = Command.Op.fileGet(
            session: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c", seq: 16, path: "/Users/u/src/my-repo/reports/november.html",
            asset: "img/logo.svg", offset: 131_072)
        try expectCommand(get, "file_get")
        #expect(get.channelOnly && Command.channelOnlyOps.contains("file.get"))
    }

    @Test func launchCommandsWithSettings() throws {
        try expectCommand(
            .launchStart(
                agent: .claude, path: "/Users/u/src/my-repo", prompt: "write the release notes",
                settings: LaunchSettings(model: "opus", effort: "high", mode: "plan")),
            "launch_start")
        try expectCommand(.launchStart(agent: .codex, path: "/Users/u/src/my-repo", worktree: true), "launch_start_defaults")
        try expectCommand(
            .launchStart(
                agent: .claude, path: "/Users/u/src/my-repo", prompt: "now the changelog",
                resume: "b3372839-fda9-47d8-b7f2-3e6aa5b5761c",
                takeOver: TakeOver(hold: "q3ZkX0pXb1mY2tq0b1cJ5g", whenIdle: true)),
            "launch_start_resume")
        try expectCommand(
            .launchStart(
                agent: .codex, path: "/Users/u/src/my-repo", prompt: "now the changelog",
                settings: LaunchSettings(mode: "manual"), resume: "019b2c4d-0000-7000-8000-000000000002", copy: true),
            "launch_start_copy")
        try expectCommand(
            .launchStart(
                agent: .claude, path: "/Users/u/src/my-repo", resume: "b3372839-fda9-47d8-b7f2-3e6aa5b5761c", read: true),
            "launch_start_read")
        try expectCommand(
            .launchHistory(
                agent: .codex, path: "/Users/u/src/my-repo",
                cursor: "1797898867|019b2c4d-0000-7000-8000-000000000002"),
            "launch_history")
        #expect(Command.Op.launchHistory(agent: .claude, path: "/x").channelOnly)
        #expect(Command.channelOnlyOps.contains("launch.history"))
        try expectCommand(
            .launchSettings(
                session: "codex:019b2c4d-0000-7000-8000-000000000002",
                settings: LaunchSettings(model: "gpt-5.2-codex", effort: "xhigh")),
            "launch_settings")
        try expectCommand(
            .launchSettings(
                session: "codex:019b2c4d-0000-7000-8000-000000000002",
                settings: LaunchSettings(model: "gpt-5.2-codex", mode: "auto")),
            "launch_settings_codex_mode")
        try expectCommand(
            .launchSettings(
                session: "claude:019b2c4d-0000-7000-8000-000000000002",
                settings: LaunchSettings(model: "opus", effort: "high", mode: "plan"), keep: [.effort, .mode]),
            "launch_settings_keep")
    }

    @Test func launchDefaultsCommands() throws {
        try expectCommand(.launchDefaults(agent: .claude, path: "/Users/u/src/my-repo"), "launch_defaults")
        try expectCommand(.launchDefaults(agent: .codex, path: nil), "launch_defaults_anywhere")
        #expect(Command.Op.launchDefaults(agent: .codex, path: nil).channelOnly && Command.channelOnlyOps.contains("launch.defaults"))
    }

    @Test func launchModelsCommand() throws {
        try expectCommand(.launchModels(agent: .codex), "launch_models")
    }

    @Test func taskCommands() throws {
        let s = "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c"
        let codex = "codex:019b2c4d-0000-7000-8000-000000000002"
        try expectCommand(.tasksList(session: s), "tasks_list")
        try expectCommand(.taskOutput(session: s, task: "b6u4pbyg1"), "task_output")
        try expectCommand(.taskLog(session: s, task: "a5e462e0472933f12", page: .latest(after: "1024.0")), "task_log")
        try expectCommand(.taskLog(session: s, task: "a5e462e0472933f12", page: .before("1024.0")), "task_log_before")
        try expectCommand(.taskStop(session: codex, task: "exec-1", mac: true), "task_stop")
        try expectCommand(.taskStop(session: codex), "task_stop_all")
        try expectCommand(.scheduleCancel(session: s, task: "402d7b4d"), "schedule_cancel")
    }

    @Test func sessionCommands() throws {
        let s = "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c"
        try expectCommand(.commandsList(session: s), "commands_list")
        try expectCommand(
            .promptSend(session: s, text: "/hello Carol", command: PromptCommand(name: "hello", args: "Carol")),
            "prompt_send_command")
        try expectCommand(
            .promptSend(
                session: "codex:019b2c4d-0000-7000-8000-000000000002", text: "$cgreet Frank",
                command: PromptCommand(name: "cgreet", args: "Frank")),
            "prompt_send_command_codex")

        try expectCommand(.sessionCommand(session: s, name: "compact", args: "keep the API decisions"), "session_command")
        try expectCommand(.sessionClose(session: "codex:019b2c4d-0000-7000-8000-000000000002"), "session_close")
        try expectCommand(
            .sessionRelease(session: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c", interrupt: true), "session_release")
        let hold = "q3ZkX0pXb1mY2tq0b1cJ5g"
        try expectCommand(.sessionTakeOver(session: s, TakeOver(hold: hold, interrupt: true)), "session_take_over")
        try expectCommand(.sessionTakeOver(session: s, TakeOver(hold: hold, whenIdle: true)), "session_take_over_when_idle")
        #expect(Command.Op.sessionTakeOver(session: s, TakeOver(hold: hold)).channelOnly)
        guard case .result(let refused) = try ServerMessage(json: message("session_close_refused"))
        else { Issue.record("session_close_refused isn't a result"); return }
        #expect(!refused.ok && refused.code == "launch_active")
        #expect(refused.message?.userText == "it runs as launched from a device; end it instead")
        guard case .result(let ran) = try ServerMessage(json: message("session_command_result"))
        else { Issue.record("session_command_result isn't a result"); return }
        #expect(ran.ok && ran.message?.userText == "compacting")
        let codex = "codex:019b2c4d-0000-7000-8000-000000000002", side = "5f0c1a3e-0000-4000-8000-000000000001"
        let sideCommand = "0193b2c4-0000-7000-8000-000000000005"
        try expectCommand(.promptCancel(session: codex, prompt: sideCommand), "prompt_cancel")
        try expectCommand(.sideAsk(session: codex, side: side, text: "which test covers this?"), "side_ask")
        try expectCommand(.sideCancel(session: codex, side: side, asked: sideCommand), "side_cancel")
        try expectCommand(.sideClear(session: codex, side: side), "side_clear")
        guard case .welcome(let answers) = try ServerMessage(json: message("welcome_revisions")),
              case .welcome(let older) = try ServerMessage(json: message("welcome_local_only"))
        else { Issue.record("no welcome"); return }
        #expect(answers.host.sideChat && !older.host.sideChat)
        #expect(answers.host.promptCancel && !older.host.promptCancel)
        #expect(answers.host.notify && answers.host.hubNotify && !older.host.notify && !older.host.hubNotify)
        try expectCommand(.notifySet(NotifySet(
            on: [.answer, .done], address: Signed(body: "eyJ2IjoxfQ", sig: "c2ln"), key: "BEtleQ",
            hubs: [.init(host: "BEh1Yg", box: "BEJveA", addresses: ["192.168.1.20:63335"])])), "notify_set")
        try expectCommand(.notifySet(.off), "notify_set_off")
        #expect(Command.Op.notifySet(.off).channelOnly)
    }

    /// Every message the daemon writes is taken, but for those about the channel, which the device
    /// core reads. What is said of sessions and launches is read by the app core
    /// (daemon/crates/denrei-app/tests/vectors.rs).
    @Test func everyMessageIsTaken() throws {
        for name in v.messages.keys {
            let json = try message(name)
            let t = try JSONDecoder().decode([String: JSONValue].self, from: json)["t"]
            guard case .string(let t)? = t, !["cmd", "hello", "host", "refused"].contains(t) else { continue }
            if case .unknown(let type) = try ServerMessage(json: json) { Issue.record("\(name): \(type)") }
        }
    }

    /// A session and a launch, which the app has from the core as the Mac's messages have them.
    @Test func sessionsAndLaunchesAreRead() throws {
        func session(_ name: String) throws -> SessionSummary {
            try JSONDecoder().decode(SessionSummary.self, from: message(name))
        }
        let set = LaunchSettings(model: "opus", effort: "high", mode: "plan")
        for (name, restarting) in [("session_defaults", false), ("session_restarting", true)] {
            let summary = try session(name)
            #expect(summary.id == "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c" && summary.agent == .claude)
            #expect(summary.surface == .launched && summary.rc && summary.status == .active && summary.turn == .idle)
            #expect(summary.queue == 1 && summary.launchID == "k3v7q2xa" && summary.label == nil)
            #expect(summary.launchHeld == (restarting ? "daemon" : "released") && summary.launchMac == nil, "\(name)")
            #expect(summary.launchRestarting == restarting, "\(name)")
            #expect(summary.launchRestartReason == (restarting ? "settings" : nil), "\(name)")
            #expect(summary.launchSettings == (restarting ? set : LaunchSettings()), "\(name)")
            #expect(summary.background.isEmpty && summary.subagents.isEmpty && !summary.turnAtMac)
        }
        #expect(try session("session_compacting").launchRestartReason == "compact")
        let running = try session("session_running")
        #expect(running.surface == .terminal && running.turn == .awaitingApproval && running.launchID == nil && running.turnAtMac)
        #expect(running.background == [
            BackgroundTask(
                id: "a1e745a84c9b23f96", kind: "subagent", description: "Look for the config loader",
                agentType: "Explore", by: "mac"),
            BackgroundTask(id: "b5k2x9", kind: "shell", description: "npm run dev"),
        ])
        #expect(running.subagents == [Subagent(id: "a1e745a84c9b23f96", agentType: "Explore")])

        // What has a conversation at the Mac; an older Mac says nothing of it.
        let atMac = try session("session_at_mac")
        var terminal = AtMac(place: .terminal, state: .waiting, hold: "q3ZkX0pXb1mY2tq0b1cJ5g")
        terminal.remote = true
        terminal.since = Date(timeIntervalSince1970: 1_765_700_000)
        #expect(atMac.launchHeld == "mac" && atMac.launchMac == terminal && terminal.working)
        // One the Mac can't close has no name to close it by.
        #expect(AtMac(.object(["place": .string("terminal"), "hold": .string("h")]))?.hold == nil)
        #expect(AtMac(.object(["place": .string("tablet"), "state": .string("asleep")]))
            == AtMac(place: .unknown, state: .unknown))
        #expect(AtMac(nil) == nil)
        // An app that has a Codex thread, which goes on in a copy.
        var app = AtMac(place: .codexApp, state: .busy)
        app.app = "ChatGPT"
        app.copy = true
        #expect(AtMac(.object([
            "place": .string("codex_app"), "state": .string("busy"), "app": .string("ChatGPT"), "copy": .bool(true),
        ])) == app)

        let launch = try JSONDecoder().decode(Launch.self, from: message("launch_updated"))
        #expect(launch == Launch(
            id: "k3v7q2xa", agent: .claude, path: "/Users/u/src/my-repo", state: .bound, device: "iPhone",
            session: "claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c",
            attachHint: "claude --resume b3372839-fda9-47d8-b7f2-3e6aa5b5761c",
            commandID: "0193b2c4-0000-7000-8000-000000000001", settings: set))
        let failed = try JSONDecoder().decode(Launch.self, from: message("launch_failed"))
        #expect(failed.state == .failed && failed.reason?.code == "command_not_found")
    }

    /// A Mac that uses the local network only says so in `welcome`; one that doesn't say
    /// uses the internet too.
    @Test func aLocalOnlyMacIsRead() throws {
        guard case .welcome(let only) = try ServerMessage(json: message("welcome_local_only")),
              case .welcome(let both) = try ServerMessage(json: message("welcome_revisions"))
        else { Issue.record("not welcomes"); return }
        #expect(!only.host.internet && both.host.internet)
    }

    /// What the Mac writes for the user comes with its code, read into a `MacText`.
    @Test func textsCarryTheirCodes() throws {
        guard case .result(let queued) = try ServerMessage(json: message("result_queued"))
        else { Issue.record("result_queued isn't a result"); return }
        #expect(queued.ok && queued.message?.code == "queued_behind")
        #expect(queued.message?.userText == "queued; will be delivered when the current turn ends (2 in queue)")
        guard case .result(let refused) = try ServerMessage(json: message("result_refused"))
        else { Issue.record("result_refused isn't a result"); return }
        #expect(!refused.ok && refused.code == "queue_full" && refused.message?.code == "queue_full")
    }
}
