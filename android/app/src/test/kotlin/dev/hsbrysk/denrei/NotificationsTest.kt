package dev.hsbrysk.denrei

import dev.hsbrysk.denrei.model.Core
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.ImageCache
import dev.hsbrysk.denrei.model.Notice
import dev.hsbrysk.denrei.model.Notifications
import dev.hsbrysk.denrei.model.Notifications.Permission
import dev.hsbrysk.denrei.model.NotifySystem
import dev.hsbrysk.denrei.model.Preferences
import dev.hsbrysk.denrei.model.parseObject
import java.io.File
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

/** Android and FCM, as the test says they are. */
class FakeNotifySystem(override var shows: Boolean = true, override var asks: Boolean = false) : NotifySystem {
    val registers = mutableListOf<Pair<Boolean, (Boolean) -> Unit>>()
    val notices = linkedMapOf<String, Notice>()

    override fun register(on: Boolean, done: (Boolean) -> Unit) {
        registers += on to done
    }

    override fun show(notice: Notice) {
        notices[notice.tag] = notice
    }

    override fun shown(host: String, session: String?) =
        notices.values.filter { it.host == host && (session == null || it.session == session) }.map { it.tag }

    override fun remove(tag: String) {
        notices.remove(tag)
    }
}

class NotificationsTest {
    init {
        // Before the Macs below are made.
        onMain()
    }

    private val kept = KeptInMemory()
    private val preferences = Preferences(kept)
    private val system = FakeNotifySystem()
    private val calls = mutableListOf<Pair<String, Map<String, Any?>>>()

    /** What the core reads in the next one that arrives. */
    private var says: String? = null
    private val core = object : Core {
        override fun call(what: String, vararg fields: Pair<String, Any?>): JsonElement {
            calls += what to fields.toMap()
            return if (what == "read_notification") says?.let(::parseObject) ?: JsonNull else JsonNull
        }
    }
    private var hosts = listOf(mac())
    private val notifications by lazy { Notifications(core, kept, preferences, system).also { it.start { hosts } } }

    private fun mac(more: String = "", id: String = "h1") = HostConnection(
        parseObject("""{"id":"$id","name":"Desk","notify":true$more}""") as JsonObject, core, KeptInMemory(), ImageCache(File("none")),
    )

    @Before
    fun prepare() {
        onMain()
        useStrings()
    }

    private val told get() = calls.last { it.first == "notifies" }.second

    @Test
    fun `the user is asked once a Mac can notify this device`() {
        system.shows = false
        system.asks = true
        hosts = listOf(mac(""","notify_on":[]"""))
        assertEquals(Permission.NOT_ASKED, notifications.permission)
        assertFalse("all are off", notifications.toAsk)
        assertEquals(null, told["shows"])
        notifications.set("answer", true)
        assertTrue(notifications.toAsk)
        assertTrue("nothing goes to Google before", system.registers.isEmpty())
        notifications.asked()
        assertEquals(Permission.DENIED, notifications.permission)
        assertEquals(false, told["shows"])
        assertFalse(notifications.toAsk)
        // Turned on in Android's settings.
        system.shows = true
        notifications.changed()
        assertEquals(true, told["shows"])
        assertEquals(listOf(true), system.registers.map { it.first })
    }

    @Test
    fun `it is registered only while something is wanted`() {
        notifications
        val (on, done) = system.registers.single()
        assertTrue(on)
        notifications.changed()
        assertEquals("one step at a time", 1, system.registers.size)
        done(true)
        notifications.registered("fid")
        assertEquals("fid", told["token"])
        notifications.changed()
        assertEquals(1, system.registers.size)
        hosts = emptyList()
        notifications.changed()
        assertFalse(system.registers.last().first)
        assertEquals("until it is taken back", "fid", told["token"])
        system.registers.last().second(true)
        assertEquals(null, told["token"])
        // The token comes late, after the last Mac went.
        notifications.registered("late")
        assertEquals(3, system.registers.size)
        assertFalse(system.registers.last().first)
    }

    @Test
    fun `wanted again while it is taken back, it is registered again`() {
        notifications
        system.registers.last().second(true)
        notifications.registered("fid")
        val paired = hosts
        hosts = emptyList()
        notifications.changed()
        hosts = paired
        notifications.changed()
        assertEquals(listOf(true, false), system.registers.map { it.first })
        // It may have worked all the same.
        system.registers.last().second(false)
        assertEquals(listOf(true, false, true), system.registers.map { it.first })
    }

    @Test
    fun `without a connection to Google it says so, and tries again later`() {
        notifications
        system.registers.last().second(false)
        assertTrue(notifications.failed)
        assertEquals("not at once", 1, system.registers.size)
        notifications.changed()
        assertEquals(2, system.registers.size)
        system.registers.last().second(true)
        notifications.registered("fid")
        assertFalse(notifications.failed)
        // One from before is told at once at the next start.
        calls.clear()
        Notifications(core, kept, preferences, system).start { hosts }
        assertEquals("fid", told["token"])
    }

    @Test
    fun `a change is told to the core, and waits until the Mac took it`() {
        assertEquals(listOf("answer", "done"), notifications.on)
        assertTrue(notifications.waits(hosts[0]))
        notifications.set("answer", false)
        assertEquals(listOf("done"), calls.last { it.first == "notify" }.second["on"])
        val took = mac(""","notify_on":["done"],"notify_told":["done"]""")
        assertFalse(notifications.waits(took))
        notifications.unsure("h1", true)
        assertTrue(notifications.waits(took))
        assertFalse("an old Mac", notifications.waits(mac(""","notify":false""")))
    }

    @Test
    fun `one choice is for every Mac`() {
        hosts = listOf(mac(""","notify_on":["answer"]"""), mac(""","notify_on":[]""", "h2"))
        // As they were chosen for each: on for any is on.
        assertEquals(listOf("answer"), notifications.on)
        assertEquals(listOf("h2"), calls.filter { it.first == "notify" }.map { it.second["host"] })
        // One paired later has what was chosen.
        calls.clear()
        hosts = hosts + mac(id = "h3")
        notifications.changed()
        assertEquals(listOf("answer"), notifications.on)
        assertEquals(listOf("answer"), calls.last { it.first == "notify" }.second["on"])
        calls.clear()
        notifications.set("answer", false)
        assertEquals(emptyList<String>(), notifications.on)
        // The second one has none on already.
        assertEquals(listOf("h1", "h3"), calls.filter { it.first == "notify" }.map { it.second["host"] })
    }

    private fun arrives(event: String = "e1", t: Int = 100, reason: String = "\"approval\"", quiet: Boolean = false, replaces: String = "r1") {
        says = """{"s":"claude:1","event":"$event","t":$t,"reason":$reason,"title":"Fix the login","group":"answer","quiet":$quiet}"""
        notifications.arrived("h1", "sealed", replaces, now = 200)
    }

    @Test
    fun `what arrives shows as its session says, and takes the place of the one before`() {
        arrives()
        assertEquals(
            Notice("h1/r1", "h1", "claude:1", "answer", "Fix the login", "Waiting for your approval", false), system.notices.values.single(),
        )
        arrives()
        assertTrue("told twice, it sounds once", system.notices.values.single().silent)
        arrives("e2", 150, "\"failed\"")
        assertEquals("Stopped by an error", system.notices.values.single().text)
        assertFalse(system.notices.values.single().silent)
        arrives("e0", 120)
        assertEquals("an older one comes late", "Stopped by an error", system.notices.values.single().text)
        arrives()
        assertEquals("and so does one told again", "Stopped by an error", system.notices.values.single().text)
        preferences.appLock = true
        arrives("e3", 160, "\"done\"")
        assertEquals("the lock keeps the title", "Desk", system.notices.values.single().title)
    }

    @Test
    fun `what can't be read shows the fixed text`() {
        notifications.arrived("h1", "sealed", "r1")
        val fixed = Notice("h1/r1", "h1", null, "answer", "Something needs you in Denrei", null, false)
        assertEquals(fixed, system.notices.values.single())
        arrives(reason = "null", quiet = true, replaces = "r2")
        assertEquals(Notice("h1/r2", "h1", "claude:1", "answer", "Something needs you in Denrei", null, true), system.notices["h1/r2"])
        notifications.arrived("gone", "sealed", "r3")
        assertEquals("of a forgotten Mac", 2, system.notices.size)
    }

    @Test
    fun `a session on the screen has no notifications`() {
        arrives()
        notifications.sees("h1", "claude:1", true)
        assertTrue(system.notices.isEmpty())
        arrives("e2", 150)
        assertTrue(system.notices.isEmpty())
        notifications.sees("h1", "claude:1", false)
        arrives("e0", 120)
        assertTrue("older than what the user saw", system.notices.isEmpty())
        arrives("e3", 160)
        assertEquals(1, system.notices.size)
        notifications.forgot("h1")
        assertTrue(system.notices.isEmpty())
    }

    @Test
    fun `a build without a gateway's key has none`() {
        val none = Notifications(core, kept, preferences, null).also { it.start { hosts } }
        assertFalse(none.available || none.toAsk || none.waits(hosts[0]))
        assertTrue(calls.isEmpty())
    }
}
