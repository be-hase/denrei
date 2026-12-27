package dev.hsbrysk.denrei

import dev.hsbrysk.denrei.model.SessionModel
import dev.hsbrysk.denrei.model.TimelineItem
import org.junit.Assert.assertEquals
import org.junit.Test

class TimelineTest {
    @Test
    fun `a worktree goes by its repository`() {
        assertEquals("/w/app" to false, SessionModel.home("/w/app"))
        assertEquals("/w/app" to true, SessionModel.home("/w/app/.claude/worktrees/calm-red-fox"))
        assertEquals("/w/app/ios/Kit" to true, SessionModel.home("/w/app/.claude/worktrees/calm-red-fox/ios/Kit"))
        val codex = "/Users/me/.codex/worktrees/k3v9/app"
        assertEquals(codex to true, SessionModel.home(codex))
    }

    @Test
    fun `a path is shown from the directory it is under`() {
        val relative = TimelineItem.Tool.Companion::relative
        assertEquals("a/b.md", relative("/Users/me/ガイド/a/b.md", "/Users/me/カ\u3099イト\u3099"))
        assertEquals("a.md", relative("/src/shop/a.md", "/src/shop/"))
        for (path in listOf("/src/shop", "/src/shop/", "/src/shopping/a", "/src/shop/../a", "/src/shop//a", "a")) {
            assertEquals(null, relative(path, "/src/shop"))
        }
        assertEquals(null, relative("/a", "/"))
    }
}
