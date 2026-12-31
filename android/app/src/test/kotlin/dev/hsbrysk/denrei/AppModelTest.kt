package dev.hsbrysk.denrei

import dev.hsbrysk.denrei.core.HostStore
import dev.hsbrysk.denrei.model.Agent
import dev.hsbrysk.denrei.model.AppModel
import dev.hsbrysk.denrei.model.Attention
import dev.hsbrysk.denrei.model.Core
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.ImageCache
import dev.hsbrysk.denrei.model.LaunchCandidate
import dev.hsbrysk.denrei.model.Preferences
import dev.hsbrysk.denrei.model.Section
import dev.hsbrysk.denrei.model.Tab
import dev.hsbrysk.denrei.model.obj
import dev.hsbrysk.denrei.model.parseObject
import dev.hsbrysk.denrei.model.str
import java.io.File
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

/** Several Macs: how the app connects to them, and their sessions in one list. */
class AppModelTest {
    private val calls = mutableListOf<Pair<String, Any?>>()

    /** What a Mac answers to a command for an agent. */
    private var answers: (String?) -> String? = { null }
    private val core = object : Core {
        override fun call(what: String, vararg fields: Pair<String, Any?>): JsonElement {
            val sent = fields.toMap()
            calls += what to sent["host"]
            if (what == "send") {
                val command = parseObject(sent["json"].toString())!!
                val agent = command.str("agent") ?: command.obj("op")?.str("agent")
                answers(agent)?.let { said ->
                    model.host(sent["host"].toString())!!.says("""{"t":"result","id":"${command.str("id")}",$said}""")
                }
            }
            return JsonNull
        }
    }
    private lateinit var model: AppModel
    private val desk get() = model.hosts[0]
    private val studio get() = model.hosts[1]
    private val preferences = Preferences(KeptInMemory())

    @Before
    fun prepare() {
        onMain()
        useStrings()
        val safe = SafeInMemory().also { it.files["hosts"] = """{"hosts":[{"id":"h1","name":"Desk"},{"id":"h2","name":"Studio"}]}""".toByteArray() }
        val kept = KeptInMemory()
        val images = ImageCache(File(System.getProperty("java.io.tmpdir"), "denrei-model"))
        model = AppModel(core, HostStore(safe), kept, images, preferences, Attention(kept), "Test")
    }

    private fun connected() = calls.filter { it.first == "connect" }.map { it.second }

    private fun HostConnection.state(state: String, more: String = "") = event("state", """{"state":"$state"$more}""")

    /** Online, with sessions that were last active at the times given. */
    private fun HostConnection.has(vararg sessions: Pair<String, Long>) {
        state("online")
        says(
            """{"t":"welcome","host":{"name":"$name","version":"1.2.3"},"sessions":[${sessions.joinToString {
                """{"id":"${it.first}","agent":"claude","cwd":"/src/shop","surface":"launched","rc":true,"status":"active","turn":"idle"}"""
            }}]}""",
        )
        sessions.forEachIndexed { i, (id, at) ->
            says("""{"t":"event","s":"$id","seq":${i + 1},"at":$at,"kind":"message.assistant","final":true,"markdown":"done"}""")
        }
        says("""{"t":"caught_up"}""")
    }

    @Test
    fun `every Mac is connected to in the foreground, and again when it is asked for`() {
        assertEquals(emptyList<Any?>(), connected())
        model.foreground()
        assertEquals(listOf("h1", "h2"), connected())
        studio.state("failed", ""","error":{"code":"no_answer"},"gave_up":true""")
        assertTrue(studio.gaveUp)
        model.connect("h2")
        assertEquals(listOf("h1", "h2", "h2"), connected())
        model.background()
        assertEquals(listOf("h1", "h2"), calls.filter { it.first == "disconnect" }.map { it.second })
    }

    @Test
    fun `a Mac is away from a failed try until it is online or the user tries again`() {
        val failed = ""","error":{"code":"no_answer"}"""
        assertTrue(desk.away)
        desk.state("connecting")
        assertFalse(desk.away)
        desk.state("failed", failed)
        assertTrue(desk.away)
        // By itself: it doesn't show as another state.
        desk.state("connecting")
        assertTrue(desk.away)
        desk.state("online")
        assertFalse(desk.away)
        // Lost: it is looked for first.
        desk.state("connecting")
        assertFalse(desk.away)
        desk.state("failed", failed)
        model.connect("h1")
        desk.state("connecting")
        assertFalse(desk.away)
        desk.state("failed", failed)
        desk.state("offline")
        desk.state("connecting")
        assertFalse(desk.away)
    }

    @Test
    fun `the list has the sessions of all Macs, the latest first`() {
        desk.has("claude:a" to 1000, "claude:c" to 3000)
        studio.has("claude:a" to 1000, "claude:b" to 2000)
        assertEquals("1.2.3", desk.version)
        fun listed() = model.sessions(Section.IDLE).map { it.host.name + " " + it.id }
        // Those of the same time and id are as the Macs are.
        assertEquals(listOf("Desk claude:c", "Studio claude:b", "Desk claude:a", "Studio claude:a"), listed())
        model.onlyHost = "h2"
        assertEquals(listOf("Studio claude:b", "Studio claude:a"), listed())
        model.forget(studio)
        assertEquals(listOf("Desk claude:c", "Desk claude:a"), listed())
        assertNull(model.onlyHost)
    }

    @Test
    fun `sessions of a project are together, and the latest is first`() {
        fun HostConnection.has(id: String, cwd: String, at: Long, turn: String = "idle") {
            val summary = """{"id":"$id","agent":"claude","cwd":"$cwd","surface":"launched","rc":true,"status":"active","turn":"$turn"}"""
            says("""{"t":"event","s":"$id","seq":1,"at":$at,"kind":"session.updated",${summary.drop(1)}""")
        }
        for (mac in listOf(desk, studio)) {
            mac.has()
        }
        desk.has("a", "/Users/me/src/shop", 1000)
        desk.has("b", "/Users/me/src/notes", 3000)
        studio.has("c", "/Users/other/src/shop/.claude/worktrees/calm-river", 4000)
        // Both run: the later one doesn't pass the other.
        desk.has("d", "/Users/me/src/api", 5000, "running")
        desk.has("e", "/Users/me/work/api", 6000, "running")
        desk.has("f", "/Users/me/src/notes", 9000, "awaiting_approval")
        val said = model.projects().map { (project, sessions) -> project.name + ": " + sessions.joinToString(" ") { it.id } }
        assertEquals(listOf("src/api: d", "work/api: e", "notes: f b", "shop: c a"), said)
        assertEquals(listOf("d", "e"), model.sessions(Section.RUNNING).map { it.id })
        assertEquals(listOf("c", "b", "a"), model.sessions(Section.IDLE).map { it.id })
        model.onlyHost = "h2"
        assertEquals(listOf("shop"), model.projects().map { it.first.name })
    }

    @Test
    fun `New Session begins with the Mac used last, or the one picked`() {
        assertNull(model.hostForNewSession)
        desk.has("claude:a" to 1000)
        studio.has("claude:b" to 2000)
        assertEquals(studio, model.hostForNewSession)
        model.onlyHost = "h1"
        assertEquals(desk, model.hostForNewSession)
        desk.state("offline")
        assertNull(model.hostForNewSession)
    }

    @Test
    fun `a session named from elsewhere shows its Mac's until it is there`() {
        model.foreground()
        calls.clear()
        model.tab = Tab.SETTINGS
        model.openSession("h2", "claude:b")
        assertEquals(Tab.SESSIONS to "h2", model.tab to model.onlyHost)
        assertEquals(listOf("h2"), connected())
        assertNull(model.opens)
        studio.has("claude:b" to 1000)
        assertEquals(studio.sessions["claude:b"], model.opens)
        model.opened()
        assertNull(model.onlyHost)
        assertNull(model.openSession)
        model.openSession("gone", "claude:b")
        assertNull(model.openSession)
    }

    @Test
    fun `what is written in New Session goes to another Mac's`() {
        desk.has()
        studio.has()
        val form = desk.newSession(preferences)
        form.pick(Agent.CODEX)
        form.prompt = "Fix the test"
        form.images.keep(listOf("u1"), desk)
        val other = form.move(studio)
        assertEquals(studio.form, other)
        assertNull(desk.form)
        assertEquals(Agent.CODEX to "Fix the test", other.agent to other.prompt)
        // Its upload is on the first Mac only.
        assertEquals(listOf(null), other.images.chips.map { it.uploadedId })
        assertTrue(form.images.isEmpty)
        // The first Mac's begins empty again.
        assertEquals("", desk.newSession(preferences).prompt)
    }

    @Test
    fun `what the other Mac's New Session has stays, and so does what this one has`() {
        desk.has()
        studio.has()
        studio.newSession(preferences).prompt = "For the Studio"
        val form = desk.newSession(preferences)
        form.prompt = "For the Desk"
        assertEquals("For the Studio", form.move(studio).prompt)
        assertEquals("For the Desk", studio.form!!.move(desk).prompt)
    }

    @Test
    fun `the directories used last are of either agent, and New Session begins in one`() {
        desk.has()
        answers = { agent ->
            val own = if (agent == Agent.CODEX) """{"name":"notes","path":"/src/notes","git":false,"last_used":9}""" else """{"name":"shop","path":"/src/shop","git":true,"last_used":5}"""
            """"ok":true,"data":{"candidates":[$own]}"""
        }
        val recent = runBlocking { desk.recentDirectories() }.orEmpty()
        assertEquals(listOf(Agent.CODEX to "notes", Agent.CLAUDE to "shop"), recent.map { it.agent to it.directory.name })
        val form = desk.newSession(preferences)
        form.place(recent[0])
        assertEquals(Agent.CODEX to LaunchCandidate("notes", "/src/notes", 9, false), form.agent to form.selected)
    }
}
