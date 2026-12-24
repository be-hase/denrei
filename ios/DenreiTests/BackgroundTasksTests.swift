@testable import DenreiKit
import CryptoKit
import Foundation
import Testing
@testable import Denrei

/// The Background Tasks screen's list: what the Mac says, or on an older one, what the session's
/// summary names.
@MainActor
struct BackgroundTasksTests {
    private func host(_ session: String, answer: @escaping (Command.Op) -> String) throws -> (HostConnection, SessionModel) {
        let host = HostConnection(
            host: PairedHost(key: P256.Signing.PrivateKey().publicKey, name: "Mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
                             discoveryKey: nil),
            keys: DeviceKeys(signer: P256.Signing.PrivateKey(), box: P256.KeyAgreement.PrivateKey()))
        host.demo([Data(#"{"t":"welcome","host":{"name":"Mac"},"clock":1,"sessions":[\#(session)]}"#.utf8)], path: .local)
        host.demoAnswer = { op in try? JSONDecoder().decode(CommandResult.self, from: Data(answer(op).utf8)) }
        return (host, try #require(host.sessions["claude:a"]))
    }

    private let session = #"{"id":"claude:a","agent":"claude","cwd":"/w/app","surface":"launched","rc":true,"status":"active","turn":"running","launch":{"id":"k","held":"daemon"},"background":[{"id":"b1","kind":"shell","description":"Serve"},{"id":"w1","kind":"schedule","description":"Go on"}],"subagents":[{"id":"a1","agent_type":"Explore"}]}"#

    @Test func theMacsListReplacesWhatTheSummaryNames() async throws {
        var asked: [String] = []
        let (host, model) = try host(session) { op in
            switch op {
            case .tasksList:
                return #"{"t":"result","ok":true,"data":{"tasks":[{"id":"b1","kind":"shell","state":"running","title":"Serve","can_stop":true},{"id":"m1","kind":"shell","state":"running","title":"make","can_stop":true,"by":"mac"},{"id":"a1","kind":"subagent","state":"running"},{"id":"w1","kind":"schedule","state":"scheduled","title":"Go on","cancel":"together"},{"id":"w2","kind":"schedule","state":"scheduled","title":"Then","cancel":"together"},{"id":"c1","kind":"schedule","state":"scheduled","title":"Daily","cancel":"ask"},{"id":"b0","kind":"shell","state":"failed","title":"Test","exit":2,"started_at":1000,"ended_at":63000}]}}"#
            case let .taskStop(_, task, mac):
                asked.append("\(task ?? "all") \(mac)")
                return task == "b1"
                    ? #"{"t":"result","ok":false,"code":"still_runs","message":"it hasn't stopped yet; try again in a moment","detail":{"code":"task_runs_on"}}"#
                    : #"{"t":"result","ok":true}"#
            case .taskOutput(_, "b0"): return #"{"t":"result","ok":false,"code":"no_output","message":"x"}"#
            case .taskOutput: return #"{"t":"result","ok":true,"data":{"text":"ready","state":"done"}}"#
            default: return "{}"
            }
        }
        let tasks = BackgroundTasks(host: host, session: model)
        // Until it has answered.
        #expect(tasks.running.map(\.id) == ["b1", "a1"] && tasks.scheduled.map(\.id) == ["w1"] && tasks.stoppable.isEmpty)
        await tasks.load()
        #expect(tasks.running.map(\.id) == ["b1", "m1", "a1"])
        // Stop All leaves the Mac's, and the subagent the turn waits for.
        #expect(tasks.stoppable.map(\.id) == ["b1"])
        #expect(tasks.scheduled.map { tasks.together(with: $0) } == [1, 1, 0])
        let failed = try #require(tasks.finished.first)
        #expect(failed.elapsed(at: .now) == TurnActivity.elapsed(62))
        #expect(await tasks.read(failed) == .notKept)
        #expect(await tasks.read(tasks.running[0]) == .output(SessionTaskOutput(text: "ready", state: .done)))
        // What goes wrong is said, and nothing stays marked as ending.
        #expect(await tasks.stop(tasks.running[0]) != nil)
        #expect(await tasks.stop(tasks.running[1]) == nil)
        #expect(asked == ["b1 false", "m1 true"] && tasks.ending.isEmpty)
    }

    /// Stop All stops what it asked about: not a task the agent began while the question was open.
    @Test func stopAllStopsOnlyWhatItAskedAbout() async throws {
        var running = ["b1", "b2"]
        var asked: [String?] = []
        let (host, model) = try host(session) { op in
            switch op {
            case .tasksList:
                let tasks = running.map { #"{"id":"\#($0)","kind":"shell","state":"running","title":"Serve","can_stop":true}"# }
                return #"{"t":"result","ok":true,"data":{"tasks":[\#(tasks.joined(separator: ","))]}}"#
            case let .taskStop(_, task, _):
                asked.append(task)
                running.removeAll { task == nil || $0 == task }
                return #"{"t":"result","ok":true}"#
            default: return "{}"
            }
        }
        let tasks = BackgroundTasks(host: host, session: model)
        await tasks.load()
        let shown = tasks.stoppable
        running.append("b3")
        #expect(await tasks.stop(shown) == nil)
        #expect(asked.compactMap(\.self).sorted() == ["b1", "b2"] && asked.count == 2)
        #expect(tasks.running.map(\.id) == ["b3"] && tasks.ending.isEmpty)
    }

    /// A subagent's page is read on from what may still change, and shows its calls together.
    @Test func aSubagentsLogIsReadOn() async throws {
        var asked: [SubagentLog.Asked] = []
        let call = #"{"id":"2","kind":"tool","name":"Grep","summary":"Grep x","input":{"pattern":"x"}"#
        let (host, model) = try host(session) { op in
            guard case let .taskLog(_, "a1", page) = op else { return #"{"t":"result","ok":false,"code":"unavailable","message":"x"}"# }
            asked.append(page)
            return switch page {
            case .latest(nil):
                #"{"t":"result","ok":true,"data":{"state":"running","earlier":true,"items":[{"id":"1","kind":"text","text":"Looking."},\#(call),"open":true}]}}"#
            case .latest:
                #"{"t":"result","ok":true,"data":{"state":"done","items":[\#(call)},{"id":"3","kind":"tool","name":"Read","summary":"Read a","input":{},"ok":true},{"id":"4","kind":"text","text":"Found."}]}}"#
            case .before:
                #"{"t":"result","ok":true,"data":{"state":"done","items":[{"id":"0","kind":"prompt","text":"Find x"}]}}"#
            }
        }
        let tasks = BackgroundTasks(host: host, session: model)
        let subagent = SessionTask(id: "a1", kind: .subagent, state: .running)
        #expect(await tasks.readLog(subagent) == .read(.running))
        #expect(await tasks.readLog(subagent) == .read(.done))
        #expect(await tasks.readLog(subagent, earlier: true) == .read(.done))
        #expect(asked == [.latest(after: nil), .latest(after: "1"), .before("1")])
        let parts = try #require(tasks.logs["a1"]).parts
        #expect(parts.map(\.id) == ["0", "1", "tools-2", "4"])
        guard case .prompt(_, "Find x") = parts[0], case .entry(.tools(let calls)) = parts[2],
              case .tool(let grep) = calls[0].kind, case .tool(let read) = calls[1].kind,
              case .entry(.item(let first)) = parts[1], case .assistant(_, false) = first.kind,
              case .entry(.item(let last)) = parts[3], case .assistant("Found.", true) = last.kind
        else { Issue.record("not as shown"); return }
        // Over without a word on how it went: it isn't shown as running.
        #expect(grep.untold && !read.untold && read.ok == true)
        // One the Mac can't read: its page shows its output.
        #expect(await tasks.readLog(SessionTask(id: "a2", kind: .subagent, state: .done)) == .none)
        #expect(!tasks.logsUnsupported)
    }

    @Test func anOlderMacOnlyNamesWhatRuns() async throws {
        let (host, model) = try host(session) { _ in #"{"t":"result","ok":false,"code":"unsupported","message":"x"}"# }
        let tasks = BackgroundTasks(host: host, session: model)
        await tasks.load()
        #expect(tasks.unsupported && tasks.tasks.map(\.name) == ["Serve", "Go on", SessionTask(id: "", kind: .subagent, state: .running, agentType: "Explore").kindText])
        #expect(tasks.tasks.allSatisfy { !$0.canStop && $0.cancel == nil })
    }

    @Test func aStopIsRememberedUntilTheNextTurn() throws {
        let (host, model) = try host(session) { _ in "{}" }
        func event(_ seq: Int, _ fields: String) -> Data {
            Data(#"{"t":"event","s":"claude:a","seq":\#(seq),"at":1,\#(fields)}"#.utf8)
        }
        host.demo([Data(#"{"t":"caught_up"}"#.utf8),
                   event(1, #""kind":"notice","level":"info","code":"turn.stopped","text":"Stopped.""#),
                   event(2, #""kind":"turn.updated","state":"idle","gen":1,"origin":"device""#)])
        #expect(model.turnStopped)
        host.demo([event(3, #""kind":"turn.updated","state":"running","gen":2,"origin":"device""#)])
        #expect(!model.turnStopped)
    }

    /// Stop names the turn on screen as it is tapped, and there is none while only a background
    /// subagent asks for something.
    @Test func stopIsForTheTurnShown() throws {
        func updated(_ seq: Int, _ fields: String) -> Data {
            Data(#"{"t":"event","s":"claude:a","seq":\#(seq),"at":1,"kind":"session.updated","id":"claude:a","agent":"claude","cwd":"/w","surface":"launched","rc":true,"status":"active","synced":true,\#(fields)}"#.utf8)
        }
        let (host, model) = try host(session) { _ in "{}" }
        func gen() -> Int64? { if case .turnStop("claude:a", let gen) = model.stop { gen } else { nil } }
        // An older Mac's summary has none, and its `turn.updated` does.
        #expect(model.stoppable && gen() == nil)
        host.demo([Data(#"{"t":"caught_up"}"#.utf8), updated(1, #""turn":"running","turn_gen":4"#)])
        #expect(model.stoppable && gen() == 4)
        host.demo([Data(#"{"t":"event","s":"claude:a","seq":2,"at":1,"kind":"turn.updated","state":"running","gen":5,"origin":"pc"}"#.utf8)])
        #expect(model.stoppable && gen() == 5)
        host.demo([updated(3, #""turn":"awaiting_approval","turn_gen":6,"aside":true"#)])
        #expect(!model.stoppable && model.summary.turn == .awaitingApproval)
    }
}
