import DenreiAppCore
import DenreiKit
import Foundation
import Testing

struct AppCoreTests {
    private func object(_ data: Data) throws -> [String: JSONValue] {
        try JSONDecoder().decode([String: JSONValue].self, from: data)
    }

    private static let welcome = """
        {"now":1000,"message":{"t":"welcome","host":{"name":"Desk"},"sessions":[{"id":"claude:a","agent":"claude","cwd":"/src/shop",\
        "status":"active","turn":"idle","rc":true}]}}
        """

    @Test func aCallIsAnsweredWithWhatChanged() throws {
        let core = AppCore()
        let answer = try object(core.tell(Data(Self.welcome.utf8)))
        guard case .array(let changes)? = answer["changes"], case .object(let change)? = changes.first else {
            Issue.record("no change in \(answer)")
            return
        }
        #expect(changes.count == 1)
        #expect(change["s"] == .string("claude:a"))
    }

    @Test func eachHasItsOwnSessions() throws {
        let (one, other) = (AppCore(), AppCore())
        _ = try one.tell(Data(Self.welcome.utf8))
        let write = Data(#"{"now":1001,"s":"claude:a","do":{"write":{"text":"go on"}}}"#.utf8)
        #expect(try object(one.tell(write))["changes"] != .array([]))
        #expect(try object(other.tell(write))["changes"] == .array([]))
    }

    @Test func whatTheCoreCantReadIsRefused() throws {
        let core = AppCore()
        for call in ["", "{", "{}", #"{"now":1,"s":"claude:a","do":{"other":{}}}"#] {
            #expect(throws: AppCore.Failure.unreadable) { try core.tell(Data(call.utf8)) }
        }
        #expect(throws: AppCore.Failure.unreadable) { try AppCore.ask(Data(#"{"other":{}}"#.utf8)) }
        // It goes on.
        _ = try core.tell(Data(Self.welcome.utf8))
    }

    @Test func anAnswerOutlivesItsCore() throws {
        let answer = try AppCore().tell(Data(Self.welcome.utf8))
        #expect(try object(answer)["changes"] != nil)
        let text = try AppCore.ask(Data(#"{"text":{"code":"later"}}"#.utf8))
        #expect(String(decoding: text, as: UTF8.self) == "null")
    }

    @Test func callsComeFromAnyThread() async throws {
        let core = AppCore()
        _ = try core.tell(Data(Self.welcome.utf8))
        try await withThrowingTaskGroup(of: Void.self) { group in
            for n in 0..<50 {
                group.addTask {
                    _ = try core.tell(Data(#"{"now":1001,"s":"claude:a","do":{"write":{"text":"\#(n)"}}}"#.utf8))
                }
            }
            try await group.waitForAll()
        }
    }
}
