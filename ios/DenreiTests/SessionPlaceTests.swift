import DenreiKit
import Foundation
import Testing

@testable import Denrei

/// Where a session is, over its timeline.
@MainActor
struct SessionPlaceTests {
    @Test func theHeaderShowsTheHomeDirectoryAsATilde() {
        #expect(SessionHeader.short("/Users/me/src/shop") == "~/src/shop")
        #expect(SessionHeader.short("/Users/me") == "~")
        #expect(SessionHeader.short("/Users/me/") == "~")
        #expect(SessionHeader.short("/opt/work") == "/opt/work")
        #expect(SessionHeader.short("/Users") == "/Users")
    }

    @Test(arguments: [
        ("/w/app", "/w/app", false),
        ("/w/app/.claude/worktrees/calm-red-fox", "/w/app", true),
        ("/w/app/.claude/worktrees/calm-red-fox/ios/Kit", "/w/app/ios/Kit", true),
        ("/Users/me/.codex/worktrees/k3v9/app", "/Users/me/.codex/worktrees/k3v9/app", true),
        ("/w/app/.claude/worktrees", "/w/app/.claude/worktrees", false),
    ]) func aWorktreeGoesByItsRepository(cwd: String, path: String, worktree: Bool) {
        let home = SessionModel.home(of: cwd)
        #expect(home.path == path)
        #expect(home.worktree == worktree)
    }

    /// A directory under the session's is inside it, and one beside it isn't, however it is written.
    @Test func aRequestOutsideTheSessionsDirectoryIsTold() throws {
        let model = try SessionModel.told(#"{"id":"claude:a","agent":"claude","cwd":"/w/app","rc":true,"status":"active","turn":"running"}"#)
        func asks(in cwd: String, _ n: Int) throws -> ApprovalRequest {
            model.apply(#"{"t":"event","s":"claude:a","seq":\#(n),"at":1,"kind":"approval.requested","n":\#(n),"tool":"Bash","summary":"ls","input":{},"cwd":"\#(cwd)","options":["allow"],"displayable":true}"#, live: true)
            return try #require(model.approval)
        }
        let request = try asks(in: "/w/app", 1)
        #expect(!request.runsOutside("/w/app") && !request.runsOutside("/w/app/") && !request.runsOutside("/w"))
        #expect(!request.runsOutside(nil) && !request.runsOutside(""))
        #expect(request.runsOutside("/w/app/ios") && request.runsOutside("/w/ap") && request.runsOutside("/w/other"))
        #expect(try asks(in: "/w/app/../other", 2).runsOutside("/w/app"))
    }
}
