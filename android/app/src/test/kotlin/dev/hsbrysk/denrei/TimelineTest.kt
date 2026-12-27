package dev.hsbrysk.denrei

import dev.hsbrysk.denrei.model.SessionModel
import dev.hsbrysk.denrei.model.TimelineEntry
import dev.hsbrysk.denrei.model.TimelineItem
import org.junit.Assert.assertEquals
import org.junit.Test

class TimelineTest {
    private fun user(id: String) = TimelineItem(id, 0, TimelineItem.User("go", true))

    private fun text(id: String, final: Boolean = false) = TimelineItem(id, 0, TimelineItem.Assistant("so", final))

    private fun tool(id: String, ok: Boolean? = true) = TimelineItem(id, 0, TimelineItem.Tool(id, "Bash", "Bash: ls", ok = ok))

    private fun shape(entries: List<TimelineEntry>) = entries.map { entry ->
        when (entry) {
            is TimelineEntry.Folded -> (if (entry.fold.run) "run" else "fold") + entry.fold.items.joinToString(",", "(", ")") { it.id }
            is TimelineEntry.Tools -> entry.items.joinToString(",", "[", "]") { it.id }
            else -> entry.id
        }
    }

    private fun laidOut(items: List<TimelineItem>, running: Boolean, vararg open: String) = shape(TimelineEntry.layout(items, running, open.toSet()))

    @Test
    fun `a finished turn folds from its first tool call to its last`() {
        val items = listOf(user("u1"), text("a0"), tool("t1"), text("a1"), tool("t2"), tool("t3"), text("r1", true))
        assertEquals(listOf("u1", "a0", "fold(t1,a1,t2,t3)", "r1"), laidOut(items, false))
    }

    @Test
    fun `a turn that was stopped stays as it was`() {
        val items = listOf(user("u1"), text("a1"), tool("t1"), text("a2"), tool("t2"), tool("t3"), tool("t4"), text("a3"))
        val was = listOf("u1", "a1", "[t1]", "a2", "run(t2,t3,t4)", "a3")
        assertEquals(was, laidOut(items, true))
        assertEquals(was, laidOut(items, false))
        // An instruction that waited in the queue goes back with a row of its own.
        assertEquals(was + "failed" + "u2", laidOut(items + user("failed") + user("u2"), true))
    }

    @Test
    fun `a running turn folds finished tools next to each other`() {
        val items = listOf(
            user("u1"), tool("t1"), tool("t2"), tool("t3"), text("a1"), tool("t4"), tool("t5"), text("a2"),
            tool("t6"), tool("t7", false), tool("t8"), tool("t9", null), tool("t10"),
        )
        // The text between them stays, and so do the call that runs and those after it.
        assertEquals(listOf("u1", "run(t1,t2,t3)", "a1", "[t4,t5]", "a2", "run(t6,t7,t8)", "[t9,t10]"), laidOut(items, true))
        // Too few have finished.
        assertEquals(listOf("u1", "[t1,t2,t3]"), laidOut(listOf(user("u1"), tool("t1"), tool("t2"), tool("t3", null)), true))
        // One whose details show stays where it is.
        val read = listOf(user("u1"), tool("t1"), tool("t2"), tool("t3"), tool("t4"), tool("t5"))
        assertEquals(listOf("u1", "run(t1,t2,t3)", "[t4,t5]"), laidOut(read, true, "t4"))
        assertEquals(listOf("u1", "[t1,t2,t3,t4,t5]"), laidOut(read, true, "t1"))
        // In an open fold, it shows in there.
        assertEquals(listOf("u1", "run(t1,t2,t3,t4,t5)"), laidOut(read, true, "t2", "run-t1"))
    }

    @Test
    fun `a worktree goes by its repository`() {
        assertEquals("/w/app" to false, SessionModel.home("/w/app"))
        assertEquals("/w/app" to true, SessionModel.home("/w/app/.claude/worktrees/calm-red-fox"))
        assertEquals("/w/app/ios/Kit" to true, SessionModel.home("/w/app/.claude/worktrees/calm-red-fox/ios/Kit"))
        val codex = "/Users/me/.codex/worktrees/k3v9/app"
        assertEquals(codex to true, SessionModel.home(codex))
    }
}
