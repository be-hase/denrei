import Foundation
import Testing
@testable import DenreiKit

struct SubagentLogTests {
    private typealias Item = SubagentLog.Item

    private func said(_ ids: ClosedRange<Int>) -> [Item] {
        ids.map { Item(id: "\($0)", content: .text("said \($0)")) }
    }

    private func call(_ id: Int, open: Bool) -> Item {
        Item(id: "\(id)", content: .tool(.init(name: "Bash", ok: open ? nil : true, open: open)))
    }

    @Test func itIsReadOnFromWhatMayStillChange() {
        var log = SubagentLog()
        #expect(log.next == .latest(after: nil))
        log.take(.init(items: said(1...2) + [call(3, open: true)] + said(4...4), earlier: true), asked: log.next)
        #expect(log.earlier)
        #expect(log.next == .latest(after: "2"))
        log.take(.init(items: [call(3, open: false)] + said(4...5)), asked: log.next)
        #expect(log.items == said(1...2) + [call(3, open: false)] + said(4...5))
        #expect(log.earlier, "only a page before the first says otherwise")
        #expect(log.next == .latest(after: "5"))
        log.take(.init(items: []), asked: log.next)
        #expect(log.items.count == 5)
    }

    @Test func earlierPagesGoBefore() {
        var log = SubagentLog()
        log.take(.init(items: said(5...6), earlier: true), asked: .latest(after: nil))
        log.take(.init(items: said(3...4), earlier: true), asked: .before("5"))
        log.take(.init(items: said(1...2)), asked: .before("3"))
        #expect(log.items == said(1...6) && !log.earlier)
        // An answer to what was asked before is past.
        log.take(.init(items: said(1...2), earlier: true), asked: .before("3"))
        #expect(log.items == said(1...6) && !log.earlier)
    }

    @Test func aGapReplacesWhatThereWas() {
        var log = SubagentLog()
        log.take(.init(items: said(1...3)), asked: .latest(after: nil))
        log.take(.init(items: said(50...60), earlier: true, gap: true), asked: .latest(after: "3"))
        #expect(log.items == said(50...60) && log.earlier)
        log.take(.init(items: said(4...4)), asked: .latest(after: "3"))
        #expect(log.items == said(50...60))
    }

    /// The latest, asked for anew, has what came in before the last item known.
    @Test func theLatestAskedForAnewKeepsEarlierPages() {
        var log = SubagentLog()
        log.take(.init(items: said(5...6) + said(8...8), earlier: true), asked: .latest(after: nil))
        log.take(.init(items: said(1...4)), asked: .before("5"))
        log.take(.init(items: said(6...9), earlier: true), asked: .latest(after: nil))
        #expect(log.items == said(1...9) && !log.earlier)
        // One listed in another place once it is over.
        log.take(.init(items: said(8...9) + said(3...3)), asked: .latest(after: nil))
        #expect(log.items == said(1...2) + said(4...9) + said(3...3))
    }

    @Test func onlySoMuchIsKeptAsItGrows() {
        var log = SubagentLog()
        log.take(.init(items: said(1...900)), asked: .latest(after: nil))
        log.take(.init(items: said(901...1100)), asked: .latest(after: "900"))
        #expect(log.items == said(101...1100) && !log.earlier)
    }

    @Test func anItemOfAnUnknownKindIsLeftOut() {
        let page = SubagentLog.Page(data: .object(["state": .string("paused"), "items": .array([
            .object(["id": .string("1"), "kind": .string("dream")]), .object(["kind": .string("text")]),
            .object(["id": .string("2"), "kind": .string("text"), "text": .string("a")]),
        ])]))
        #expect(page?.items.map(\.id) == ["2"])
        #expect(page?.state == .ended)
        #expect(SubagentLog.Page(data: .null) == nil)
    }
}
