package dev.hsbrysk.denrei

import dev.hsbrysk.denrei.model.SessionModel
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
}
