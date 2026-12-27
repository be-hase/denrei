import DenreiKit
import Foundation
import Testing

@testable import Denrei

/// Where a session is, over its timeline.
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
}
