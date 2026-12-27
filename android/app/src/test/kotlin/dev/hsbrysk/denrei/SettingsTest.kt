package dev.hsbrysk.denrei

import dev.hsbrysk.denrei.model.Agent
import dev.hsbrysk.denrei.model.AgentModel
import dev.hsbrysk.denrei.model.LaunchSettings
import dev.hsbrysk.denrei.model.Pick
import dev.hsbrysk.denrei.model.SettingsDraft
import dev.hsbrysk.denrei.model.SettingsDraft.Model.Named
import dev.hsbrysk.denrei.model.SettingsDraft.Model.Standard
import kotlinx.serialization.json.JsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

/** The pickers of a launch's and a session's settings, as the iPhone's app has them (`LaunchTests.swift`). */
class SettingsTest {
    @Before
    fun strings() = useStrings()

    private val levels = listOf("low", "medium", "high", "xhigh", "max")
    private val claude = listOf(
        AgentModel("claude-opus-5-5", "Opus 5.5", efforts = levels), AgentModel("claude-haiku-5-5", "Haiku 5.5", efforts = levels),
        AgentModel("small", "Small", "low", listOf("low")),
    )
    private val codex = listOf(AgentModel("gpt-a", "GPT-A", "medium", listOf("low", "medium", "high")), AgentModel("gpt-b", "GPT-B", "low", listOf("low")))
    private val mac = LaunchSettings("claude-opus-5-5", "medium", "auto")

    private fun listed(draft: SettingsDraft) = draft.shown.run { listOf(models, efforts, modes).map { picks -> picks.any { it.id == null } } }

    @Test
    fun `the pickers start from what runs on the Mac, and send only what differs`() {
        var draft = SettingsDraft.of(Agent.CLAUDE, catalog = claude)
        assertEquals(listOf(true, true, true), listed(draft))
        assertEquals("Default", draft.shown.summary)
        assertEquals("…", draft.copy(awaitsDefaults = true).shown.summary)
        draft = draft.copy(defaults = mac)
        assertEquals(listOf(false, false, false), listed(draft))
        assertEquals("Opus 5.5 · Medium · Auto", draft.shown.summary)
        // Only the mode is named.
        assertEquals(LaunchSettings(mode = "auto"), draft.shown.settings)
        assertEquals(LaunchSettings(), draft.shown.own)
        assertEquals(LaunchSettings(effort = "high"), draft.copy(effort = "high").shown.own)
        assertEquals(LaunchSettings(mode = "plan"), draft.copy(mode = "plan").shown.own)
        // Another model runs with the effort shown, if it takes that.
        assertEquals(LaunchSettings("claude-haiku-5-5", "medium"), draft.pick(Named("claude-haiku-5-5")).shown.own)
        assertEquals(LaunchSettings("small", "low"), draft.pick(Named("small")).shown.own)
        assertEquals(LaunchSettings(), draft.pick(Named("small")).pick(Named("claude-opus-5-5")).shown.own)
        // The mode picked stays, though the directory's own, said later, is another.
        assertEquals("auto", draft.copy(mode = "auto", defaults = mac.copy(mode = "manual")).shown.settings?.mode)
    }

    @Test
    fun `a default the catalog names otherwise, or doesn't have`() {
        var draft = SettingsDraft.of(Agent.CLAUDE, catalog = claude).copy(defaults = mac.copy(model = "claude-opus-5-5[1m]"))
        assertEquals(Named("claude-opus-5-5"), draft.shown.model)
        assertEquals(3, draft.shown.models.size)
        draft = draft.copy(defaults = mac.copy(model = "claude-opus-6"))
        assertEquals(Pick("claude-opus-6", JsonPrimitive("Opus 6"), null), draft.shown.models.last())
        // What it can't say stays Default.
        draft = draft.copy(defaults = LaunchSettings("claude-opus-5-5"))
        assertNull(draft.shown.effort)
        assertEquals(listOf(false, true, true), listed(draft))
    }

    @Test
    fun `a past conversation's model isn't the Mac's default`() {
        for (agent in Agent.all) {
            val draft = SettingsDraft.of(agent, catalog = claude, modes = listOf("manual", "auto"))
                .copy(defaults = mac.copy(mode = "manual"), continues = true)
            assertEquals(Standard, draft.shown.model)
            assertEquals("medium".takeIf { agent == Agent.CLAUDE }, draft.shown.effort)
            // Picked, the Mac's default is named: the conversation's may be another.
            assertEquals(mac.copy(mode = "manual"), draft.pick(Named("claude-opus-5-5")).shown.settings)
            val known = draft.copy(runs = LaunchSettings("claude-haiku-5-5", "high"))
            assertEquals(Named("claude-haiku-5-5"), known.shown.model)
            assertEquals(if (agent == Agent.CLAUDE) "medium" else "high", known.shown.effort)
            assertEquals(LaunchSettings(mode = "manual"), known.shown.settings)
        }
    }

    @Test
    fun `a mode the form doesn't show isn't sent`() {
        val draft = SettingsDraft.of(Agent.CODEX).copy(defaults = LaunchSettings(mode = "manual"))
        assertEquals(LaunchSettings(), draft.shown.settings)
        assertEquals(LaunchSettings(mode = "manual"), draft.copy(listedModes = listOf("manual", "auto")).shown.settings)
    }

    @Test
    fun `a session's pickers show what it runs with`() {
        val none = LaunchSettings()
        val other = LaunchSettings("gpt-b", "low", "manual")
        var draft = SettingsDraft.of(Agent.CODEX, none, none, codex).copy(runs = LaunchSettings("gpt-a", "high", "manual"), defaults = other)
        assertEquals("high", draft.shown.effort)
        assertFalse(draft.shown.changed)
        assertEquals(LaunchSettings("gpt-b", "low"), draft.pick(Named("gpt-b")).shown.settings)
        assertFalse(draft.pick(Named("gpt-b")).pick(Named("gpt-a")).shown.changed)
        // Codex keeps what was set: the Mac's default is sent by its name, and nothing says Default.
        val set = LaunchSettings("gpt-a", "high")
        draft = SettingsDraft.of(Agent.CODEX, set, set, codex).copy(defaults = other).pick(Named("gpt-b"))
        assertEquals(LaunchSettings("gpt-b", "low"), draft.shown.settings)
        assertFalse(draft.shown.models.any { it.id == null })
        // An effort that isn't known isn't made up.
        val model = LaunchSettings("gpt-a")
        draft = SettingsDraft.of(Agent.CODEX, model, model, codex).copy(defaults = other)
        assertNull(draft.shown.effort)
        assertTrue(draft.shown.efforts.any { it.id == null } && !draft.shown.changed)
        // Claude Code goes back to the Mac's own.
        draft = SettingsDraft.of(Agent.CLAUDE, set, set, codex).copy(defaults = other.copy(mode = null))
        assertEquals(none, draft.pick(Named("gpt-b")).shown.settings)
        // Changed meanwhile, on another device.
        draft = draft.copy(runs = set).follow(none, set)
        assertEquals(Named("gpt-a"), draft.shown.model)
        assertTrue(draft.shown.settings == none && !draft.shown.changed)
    }
}
