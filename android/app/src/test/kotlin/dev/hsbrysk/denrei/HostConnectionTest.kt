package dev.hsbrysk.denrei

import dev.hsbrysk.denrei.model.Agent
import dev.hsbrysk.denrei.model.Attention
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.LaunchCandidate
import dev.hsbrysk.denrei.model.LaunchRequest
import dev.hsbrysk.denrei.model.PromptAttempt
import dev.hsbrysk.denrei.model.Route
import dev.hsbrysk.denrei.model.Section
import dev.hsbrysk.denrei.model.TimelineItem
import dev.hsbrysk.denrei.model.number
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

class HostConnectionTest {
    private val host by lazy { host() }
    private var seq = 0

    @Before
    fun prepare() {
        onMain()
        useStrings()
    }

    private fun summary(id: String, more: String = "") =
        """"id":"$id","agent":"claude","cwd":"/src/shop","surface":"launched","rc":true,"status":"active","turn":"idle"$more"""

    private fun HostConnection.welcome(vararg sessions: String) {
        says("""{"t":"welcome","host":{"name":"Desk"},"sessions":[${sessions.joinToString { "{$it}" }}]}""")
        says("""{"t":"caught_up"}""")
    }

    private fun event(session: String, body: String) = host.says("""{"t":"event","s":"$session","seq":${++seq},"at":${seq * 1000L},$body}""")

    private fun update(id: String, turn: String) =
        event(id, """"kind":"session.updated",${summary(id).replace("\"turn\":\"idle\"", "\"turn\":\"$turn\"")}""")

    @Test
    fun `a welcome brings the sessions, and one it lacks has ended`() {
        host.welcome(summary("a"), summary("b"))
        assertEquals("Desk", host.name)
        assertEquals(setOf("a", "b"), host.sessions(Section.IDLE).map { it.id }.toSet())
        host.welcome(summary("b"))
        assertEquals(listOf("a"), host.sessions(Section.ENDED).map { it.id })
    }

    @Test
    fun `a session's timeline follows its events`() {
        host.welcome(summary("a"))
        event("a", """"kind":"message.user","origin":"device","command_id":"c1","text":"run it"""")
        event("a", """"kind":"tool.started","tool_use_id":"t1","name":"Bash","summary":"Bash: ls","input":{"command":"ls"}""")
        event("a", """"kind":"tool.finished","tool_use_id":"t1","ok":true,"excerpt":"x"""")
        event("a", """"kind":"message.assistant","final":true,"markdown":"done"""")
        event("a", """"kind":"something.new","of":"a later Mac"""")
        val session = host.sessions.getValue("a")
        val kinds = session.items.map { it.kind }
        assertEquals("run it", (kinds[0] as TimelineItem.User).text)
        assertEquals(true, (kinds[1] as TimelineItem.Tool).ok)
        assertEquals("done", (kinds[2] as TimelineItem.Assistant).markdown)
        assertEquals(3, kinds.size)
        // Without a title, it is called by its latest instruction.
        assertEquals("run it", session.title)
    }

    @Test
    fun `a reply keeps the files it names that can be opened here`() {
        host.welcome(summary("a"))
        event("a", """"kind":"message.assistant","final":false,"markdown":"see a.html"""")
        event(
            "a",
            """"kind":"message.assistant","final":true,"markdown":"see a.html","files":[""" +
                """{"path":"/x/a.html","mime":"text/html","bytes":5},{"path":"/x/a.pdf","mime":"application/pdf","bytes":5},{"later":1}]""",
        )
        val item = host.sessions.getValue("a").items.single()
        assertEquals(listOf("a.html"), item.files?.files?.map { it.name })
        // The event that names them, not the one its row began with.
        assertEquals(item.id.toLong() + 1, item.files?.seq)
    }

    @Test
    fun `an approval opens, and closes once it is answered anywhere`() {
        host.welcome(summary("a"))
        update("a", "awaiting_approval")
        event("a", """"kind":"approval.requested","n":3,"tool":"Bash","summary":"Bash: ls","input":{"command":"ls"},"displayable":true""")
        val session = host.sessions.getValue("a")
        assertEquals(3L, session.approval?.n)
        assertEquals(true, session.approval?.exact)
        assertEquals(1, host.needsAttention)
        event("a", """"kind":"approval.resolved","n":3,"decision":"allow"""")
        assertNull(session.approval)
    }

    @Test
    fun `an approval with a key twice is marked`() {
        host.welcome(summary("a"))
        update("a", "awaiting_approval")
        event("a", """"kind":"approval.requested","n":1,"tool":"Bash","summary":"","input":{"command":"ls","command":"rm"},"displayable":true""")
        assertEquals(false, host.sessions.getValue("a").approval?.exact)
    }

    @Test
    fun `the widget keeps what each Mac had`() {
        val kept = KeptInMemory()
        val attention = Attention(kept)
        assertNull(attention.shown().seen)
        host.welcome(summary("a"))
        assertTrue(attention.saw(host, 1))
        assertFalse(attention.saw(host, 2))
        assertEquals(Attention.Shown(0, null, 2), attention.shown())
        update("a", "awaiting_approval")
        assertTrue(attention.saw(host, 3))
        // After a restart, and with another Mac connected.
        val again = Attention(kept)
        assertTrue(again.saw("h2", 2, Attention.First("h2", "z", "Z"), 4))
        assertEquals(3, again.shown().count)
        assertEquals(4L, again.shown().seen)
        assertTrue(again.keepOnly(setOf("h1")))
        assertEquals(Attention.Shown(1, Attention.First("h1", "a", "shop"), 3), again.shown())
    }

    @Test
    fun `each instruction without an answer keeps its command`() {
        host.welcome(summary("a"))
        val session = host.sessions.getValue("a")
        val first = session.attempt("one", emptyList())
        val second = session.attempt("two", emptyList())
        assertEquals(first.commandId, session.attempt("one", emptyList()).commandId)
        assertEquals(second.commandId, session.attempt("two", emptyList()).commandId)
        session.settled(first)
        assertNotEquals(first.commandId, session.attempt("one", emptyList()).commandId)
        assertEquals(second.commandId, session.attempt("two", emptyList()).commandId)
    }

    @Test
    fun `an instruction the Mac is seen to have is another one when written again`() {
        host.welcome(summary("a"))
        val session = host.sessions.getValue("a")
        val lost = session.attempt("go on", emptyList())
        session.handedOver(lost)
        session.unanswered(lost)
        assertEquals(lost.commandId, session.attempt("go on", emptyList()).commandId)
        event("a", """"kind":"prompt.state","command_id":"${lost.commandId}","state":"delivered"""")
        assertNotEquals(lost.commandId, session.attempt("go on", emptyList()).commandId)
    }

    @Test
    fun `the words of a lost answer leave the composer once the Mac is seen to have them`() {
        host.welcome(summary("a"))
        val session = host.sessions.getValue("a")
        fun lose(text: String): PromptAttempt {
            session.draft = text
            return session.attempt(text, emptyList()).also {
                session.handedOver(it)
                assertTrue(session.unanswered(it, text))
            }
        }
        fun say(attempt: PromptAttempt, state: String) =
            event("a", """"kind":"prompt.state","command_id":"${attempt.commandId}",$state""")
        // Queued is enough: the Mac has it.
        var lost = lose("go on")
        assertEquals("go on", session.draft)
        say(lost, """"state":"queued","position":1""")
        assertEquals("", session.draft)
        assertFalse(lost in session.unanswered)
        // Something was written since: it stays.
        lost = lose("go on")
        session.draft = "go on, but slowly"
        say(lost, """"state":"delivered"""")
        assertEquals("go on, but slowly", session.draft)
        // Discarded: its row has the words.
        lost = lose("go on")
        say(lost, """"state":"discarded","reason":"stopped"""")
        assertEquals("", session.draft)
        assertEquals("failed-${lost.commandId}", session.items.last().id)
        // Put back into the composer: there once.
        lost = lose("look")
        say(lost, """"state":"rejected","reason":"gone","detail":{"code":"attachment_gone"}""")
        assertEquals("look", session.draft)
        assertNotEquals(lost.commandId, session.attempt("look", emptyList()).commandId)
        // Said while the answer was still waited for: nothing is left to find out.
        val early = session.attempt("and this", emptyList())
        session.handedOver(early)
        say(early, """"state":"delivered"""")
        assertFalse(session.unanswered(early, "and this"))
        assertTrue(session.pending.none { it.commandId == early.commandId })
    }

    @Test
    fun `an instruction discarded after its answer was lost can be sent again`() {
        host.welcome(summary("a"))
        val session = host.sessions.getValue("a")
        val lost = session.attempt("go on", emptyList())
        session.handedOver(lost)
        session.unanswered(lost)
        event("a", """"kind":"prompt.state","command_id":"${lost.commandId}","state":"discarded","reason":"stopped"""")
        session.requestResend(session.items.last())
        session.resending(session.resendRequest!!)
        val again = session.attempt("go on", emptyList())
        assertNotEquals(lost.commandId, again.commandId)
        session.handedOver(again)
        assertEquals(listOf(again.commandId), session.pending.map { it.commandId })
    }

    @Test
    fun `an instruction cancelled in the queue comes back to the composer`() {
        host.welcome(summary("a"))
        val session = host.sessions.getValue("a")
        fun say(id: String, state: String) = event("a", """"kind":"prompt.state","command_id":"$id",$state""")
        fun queued(text: String) = session.attempt(text, emptyList()).also {
            session.handedOver(it)
            session.settled(it)
            say(it.commandId, """"state":"queued","position":1""")
        }.commandId
        val cancelled = """"state":"discarded","reason":"cancelled","detail":{"code":"cancelled"}"""
        // From here: its words are there again, and no row or notice is left.
        var id = queued("go on")
        session.cancelBegan(id)
        assertEquals(setOf(id), session.cancelling)
        say(id, cancelled)
        session.cancelAnswered(id)
        assertTrue(session.cancelling.isEmpty() && session.pending.isEmpty() && session.items.isEmpty())
        assertEquals("go on", session.draft)
        // Something is written there: it comes back above that.
        session.draft = "something else"
        id = queued("and this")
        session.cancelBegan(id)
        say(id, cancelled)
        assertEquals("and this\nsomething else", session.draft)
        assertTrue(session.pending.isEmpty() && session.items.isEmpty())
        // From another device: it goes.
        session.draft = ""
        say(queued("that too"), cancelled)
        assertEquals("", session.draft)
        assertTrue(session.pending.isEmpty() && session.items.isEmpty())
        // Sent before the app was started again.
        say("c9", """"state":"queued","position":1,"text":"look"""")
        session.cancelBegan("c9")
        say("c9", cancelled)
        assertEquals("look", session.draft)
        // Before the answer to its sending: the composer still has it, and keeps it.
        session.draft = "right away"
        val early = session.attempt("right away", emptyList())
        session.handedOver(early)
        say(early.commandId, """"state":"queued","position":1""")
        session.cancelBegan(early.commandId)
        say(early.commandId, cancelled)
        assertEquals("right away", session.draft)
        assertTrue(session.wasDropped(early.commandId))
        // A slash command is sent with less space than was written.
        session.draft = "/review  42"
        val slash = session.attempt("/review 42", emptyList())
        session.handedOver(slash, "/review  42")
        say(slash.commandId, """"state":"queued","position":1""")
        session.cancelBegan(slash.commandId)
        say(slash.commandId, cancelled)
        assertEquals("/review  42", session.draft)
        assertTrue(session.wasDropped(slash.commandId))
        // The Mac has it masked, and this device as it was written.
        session.draft = ""
        say("c10", """"state":"queued","position":1,"text":"the key is …","partial":true""")
        host.launching.keep(LaunchRequest(Agent.CLAUDE, LaunchCandidate("src", "/src", 0, false), prompt = "the key is k1"), null, "c10")
        session.cancelBegan("c10")
        say("c10", cancelled)
        assertEquals("the key is k1", session.draft)
        // The first of a full queue, after more were refused.
        session.draft = ""
        val first = session.attempt("first of many", emptyList())
        repeat(120) { n ->
            val attempt = if (n == 0) first else session.attempt("one of many $n", emptyList())
            session.handedOver(attempt)
            session.settled(attempt)
            if (n < 50) {
                say(attempt.commandId, """"state":"queued","position":${n + 1},"text":"…","partial":true""")
            } else {
                session.refused(attempt)
            }
        }
        session.cancelBegan(first.commandId)
        say(first.commandId, cancelled)
        assertEquals("first of many", session.draft)
        // Discarded for another reason since: its row says why.
        session.draft = ""
        id = queued("last")
        session.cancelBegan(id)
        say(id, """"state":"discarded","reason":"stopped"""")
        assertEquals("", session.draft)
        assertEquals("failed-$id", session.items.last().id)
    }

    @Test
    fun `what an earlier pairing's link says is not heard`() {
        host.earlierLinks = 4
        assertFalse(host.hears(4))
        assertTrue(host.hears(5))
        // The core's own word, about no link.
        assertTrue(host.hears(0))
    }

    @Test
    fun `an instruction dropped after a restart stays as a failed row`() {
        host.welcome(summary("a"))
        event("a", """"kind":"prompt.state","command_id":"c9","state":"queued","position":1,"text":"look","images":2""")
        val session = host.sessions.getValue("a")
        assertEquals(1, session.pending.size)
        event("a", """"kind":"prompt.state","command_id":"c9","state":"rejected","reason":{"code":"attachment_gone","text":"gone"}""")
        assertEquals("", session.draft)
        assertTrue(session.items.any { (it.kind as? TimelineItem.User)?.text == "look" })
    }

    @Test
    fun `the way drawn is the one that failed`() {
        fun state(state: String, more: String = "") = host.event("state", """{"state":"$state"$more}""")
        state("failed", ""","error":{"code":"hub_unreachable"},"hub":"Studio","hub_id":"h2"""")
        val onward = Route("Studio", "internet", false, "onward")
        assertEquals(onward, host.route)
        state("connecting")
        assertEquals("as the reason, while it is tried again", onward, host.route)
        state("failed", ""","error":{"code":"outdated","side":"mac"}""")
        state("failed", ""","error":{"code":"not_found"}""")
        assertEquals("the Mac's own word stays, as in the reason", "mac", host.route?.broke)
        state("online", ""","path":"local"""")
        assertEquals(Route(null, "local", true, null), host.route)
    }

    @Test
    fun `the core's numbers are read`() {
        assertEquals(7L, JsonPrimitive(7).number)
        assertNull(JsonPrimitive("7").number)
        assertNull(JsonNull.number)
    }
}
