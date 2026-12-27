import DenreiKit
import Foundation
import Testing

@testable import Denrei

/// How the session's timeline is laid out: tool calls grouped, notices merged, a finished
/// turn's tool calls folded.
struct TimelineLayoutTests {
    private func user(_ id: String) -> TimelineItem {
        TimelineItem(id: id, at: .now, kind: .user(text: id, origin: .device))
    }

    private func text(_ id: String, final: Bool = false) -> TimelineItem {
        TimelineItem(id: id, at: .now, kind: .assistant(markdown: id, final: final))
    }

    private func tool(_ id: String, ok: Bool? = true, diff: String? = nil, denied: Bool = false) -> TimelineItem {
        TimelineItem(id: id, at: .now, kind: .tool(TimelineItem.Tool(
            id: id, name: "Edit", summary: "Edit /src/\(id).ts", input: .null, diff: diff, ok: ok, denied: denied)))
    }

    private func notice(_ id: String, _ text: String, _ level: NoticeLevel = .info) -> TimelineItem {
        TimelineItem(id: id, at: .now, kind: .notice(text: text, level: level))
    }

    private func shape(_ entries: [TimelineEntry]) -> [String] {
        entries.map {
            switch $0 {
            case .item(let item): item.id
            case let .notice(item, times): "\(item.id)×\(times)"
            case .tools(let items): "[" + items.map(\.id).joined(separator: ",") + "]"
            case .folded(let fold): (fold.id.hasPrefix("run-") ? "run(" : "fold(") + fold.items.map(\.id).joined(separator: ",") + ")"
            }
        }
    }

    @Test func aFinishedTurnFoldsItsToolsButNotItsReply() {
        let items = [user("u1"), text("a1"), tool("t1"), text("a2"), tool("t2"), tool("t3"), text("r1", final: true),
                     user("u2"), tool("t4"), tool("t5"), tool("t6"), text("r2", final: true)]
        #expect(shape(TimelineEntry.layout(items, running: false))
            == ["u1", "a1", "fold(t1,a2,t2,t3)", "r1", "u2", "fold(t4,t5,t6)", "r2"])
    }

    @Test func aTurnThatWasStoppedStaysAsItWas() {
        let items = [user("u1"), text("a1"), tool("t1"), text("a2"), tool("t2"), tool("t3"), tool("t4"), text("a3")]
        let was = shape(TimelineEntry.layout(items, running: true))
        #expect(was == ["u1", "a1", "[t1]", "a2", "run(t2,t3,t4)", "a3"])
        // Stopped at the Mac, no notice says so.
        #expect(shape(TimelineEntry.layout(items, running: false)) == was)
        // An instruction that waited in the queue goes back with a row of its own, before the notice.
        let stopped = items + [user("failed"), notice("n1", "Stopped.")]
        #expect(shape(TimelineEntry.layout(stopped, running: false)) == was + ["failed", "n1×1"])
        // What is sent next doesn't fold it either.
        #expect(shape(TimelineEntry.layout(stopped + [user("u2")], running: true)) == was + ["failed", "n1×1", "u2"])
    }

    @Test func aRunningTurnFoldsFinishedToolsNextToEachOther() {
        let items = [user("u1"), tool("t1"), tool("t2"), tool("t3"), text("a1"), tool("t4"), tool("t5"), text("a2"),
                     tool("t6"), tool("t7", ok: false), tool("t8"), tool("t9", ok: nil), tool("t10")]
        // The text between them stays, and so do the call that runs and those after it.
        #expect(shape(TimelineEntry.layout(items, running: true))
            == ["u1", "run(t1,t2,t3)", "a1", "[t4,t5]", "a2", "run(t6,t7,t8)", "[t9,t10]"])
        // Too few have finished.
        let few = [user("u1"), tool("t1"), tool("t2"), tool("t3", ok: nil)]
        #expect(shape(TimelineEntry.layout(few, running: true)) == ["u1", "[t1,t2,t3]"])
        // One whose details show stays where it is.
        let read = [user("u1"), tool("t1"), tool("t2"), tool("t3"), tool("t4"), tool("t5")]
        #expect(shape(TimelineEntry.layout(read, running: true, open: ["t4"])) == ["u1", "run(t1,t2,t3)", "[t4,t5]"])
        #expect(shape(TimelineEntry.layout(read, running: true, open: ["t1"])) == ["u1", "[t1,t2,t3,t4,t5]"])
        // In an open fold, it shows in there.
        #expect(shape(TimelineEntry.layout(read, running: true, open: ["t2", "run-t1"])) == ["u1", "run(t1,t2,t3,t4,t5)"])
    }

    @Test func aTurnWithFewToolsOrAWarningAmongThemDoesntFold() {
        let few = [user("u1"), tool("t1"), tool("t2"), text("r1", final: true)]
        #expect(shape(TimelineEntry.layout(few, running: false)) == ["u1", "[t1,t2]", "r1"])
        let warned = [user("u1"), tool("t1"), notice("n1", "careful", .warn), tool("t2"), tool("t3")]
        let reply = text("r1", final: true)
        #expect(shape(TimelineEntry.layout(warned + [reply], running: false)) == ["u1", "[t1]", "n1×1", "[t2,t3]", "r1"])
        // Those next to each other still do.
        let more = warned + [tool("t4"), reply]
        #expect(shape(TimelineEntry.layout(more, running: false)) == ["u1", "[t1]", "n1×1", "run(t2,t3,t4)", "r1"])
    }

    @Test func theSameNoticeInARowShowsOnce() {
        let items = [notice("n1", "Connected"), notice("n2", "Connected"), notice("n3", "Connected", .warn),
                     notice("n4", "Other"), notice("n5", "Connected")]
        #expect(shape(TimelineEntry.group(items[...])) == ["n1×2", "n3×1", "n4×1", "n5×1"])
    }

    @Test func aFoldCountsFilesLinesFailuresAndDenials() {
        let diff = "@@ -1,2 +1,2 @@\n-a\n+b\n+c\n"
        let fold = TimelineEntry.Fold(items: [
            tool("t1", diff: diff), tool("t1", diff: diff), tool("t2", ok: false), tool("t3", ok: false, denied: true),
        ])
        #expect(fold.tools == 4)
        #expect(fold.files == 1)
        #expect(fold.added == 4)
        #expect(fold.removed == 2)
        #expect(fold.failed == 1)
        #expect(fold.denied == 1)
    }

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
