package dev.hsbrysk.denrei

import android.app.Application
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.Surface
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.v2.createEmptyComposeRule
import androidx.compose.ui.test.performClick
import androidx.fragment.app.FragmentActivity
import dev.hsbrysk.denrei.core.HostStore
import dev.hsbrysk.denrei.model.AppModel
import dev.hsbrysk.denrei.model.Attention
import dev.hsbrysk.denrei.model.Core
import dev.hsbrysk.denrei.model.ImageCache
import dev.hsbrysk.denrei.model.Notifications
import dev.hsbrysk.denrei.model.Preferences
import dev.hsbrysk.denrei.model.Tab
import dev.hsbrysk.denrei.model.jsonOf
import dev.hsbrysk.denrei.ui.DenreiTheme
import dev.hsbrysk.denrei.ui.LocalShell
import dev.hsbrysk.denrei.ui.Navigation
import dev.hsbrysk.denrei.ui.Shell
import java.io.File
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonPrimitive
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.android.controller.ActivityController
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

private const val NOW = 1765700300000

/** Where the tabs, the one list of sessions and a Mac's page lead. */
@RunWith(ScreensRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(application = Application::class, sdk = [35], qualifiers = "en-w411dp-h891dp-hdpi", instrumentedPackages = ["dev.hsbrysk.denrei"])
class TabsTest {
    @get:Rule
    val compose = createEmptyComposeRule()

    private lateinit var model: AppModel
    private lateinit var controller: ActivityController<FragmentActivity>
    private val mac = MadeUpMac(NOW)

    /** Commands are answered. */
    private var asks = false

    @Before
    fun open() {
        useStrings()
        SystemClock.setCurrentTimeMillis(NOW)
        val kept = KeptInMemory()
        val safe = SafeInMemory().also { it.files["hosts"] = """{"hosts":[{"id":"h1","name":"Desk"},{"id":"h2","name":"Studio"}]}""".toByteArray() }
        val preferences = Preferences(kept)
        val images = ImageCache(File(System.getProperty("java.io.tmpdir"), "denrei-tabs"))
        // Stores what a Mac is called, as the core does.
        val core = object : Core {
            override fun call(what: String, vararg fields: Pair<String, Any?>): JsonElement {
                if (what == "send" && asks) {
                    val sent = fields.toMap()
                    // Once the command waits for it.
                    mac.answer(sent["json"].toString())?.let { said ->
                        Handler(Looper.getMainLooper()).post { model.host(sent["host"].toString())?.says(said) }
                    }
                }
                if (what != "rename") return JsonNull
                val (host, name) = fields.toMap().let { it["host"] as String to it["name"] as String }
                val own = model.hosts.first { it.id == host }.ownName
                model.stored(if (name.isEmpty()) jsonOf("id" to host, "name" to own) else jsonOf("id" to host, "name" to own, "alias" to name))
                return JsonPrimitive(true)
            }
        }
        model = AppModel(
            core, HostStore(safe), kept, images, preferences, Attention(kept), "Test",
            Notifications(core, kept, preferences, FakeNotifySystem()),
        )
        controller = Robolectric.buildActivity(FragmentActivity::class.java).setup()
        val activity = controller.get()
        activity.setContent {
            DenreiTheme {
                Surface(Modifier.fillMaxSize()) {
                    CompositionLocalProvider(LocalShell provides Shell(activity, model, AppLock(preferences))) { Navigation(false) {} }
                }
            }
        }
        compose.waitForIdle()
    }

    @After
    fun close() = controller.close()

    private fun connect(first: Boolean = true, second: Boolean = true) {
        if (first) {
            model.hosts[0].event("state", """{"state":"online"}""")
            model.hosts[0].connects(mac)
        }
        if (second) {
            model.hosts[1].event("state", """{"state":"online"}""")
            mac.another("Studio").forEach(model.hosts[1]::says)
        }
        compose.waitForIdle()
    }

    private fun tap(text: String) {
        compose.onNode((hasText(text) or hasContentDescription(text)) and hasClickAction()).performClick()
        compose.waitForIdle()
    }

    private fun tab(text: String) {
        compose.onNode(hasText(text) and SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.Tab)).performClick()
        compose.waitForIdle()
    }

    private fun back() {
        controller.get().onBackPressedDispatcher.onBackPressed()
        compose.waitForIdle()
    }

    private fun shows(text: String) = compose.onAllNodes(hasText(text) or hasContentDescription(text, true)).fetchSemanticsNodes().isNotEmpty()

    @Test
    fun aSessionNamedFromElsewhereOpensOnceItIsThere() {
        connect(second = false)
        tab("Macs")
        model.openSession("h2", "claude:site")
        compose.waitForIdle()
        assertEquals(Tab.SESSIONS to "h2", model.tab to model.onlyHost)
        assertTrue(!shows("Add a coupon field"))
        connect(first = false)
        assertNull(model.openSession)
        assertTrue(shows("Shorten the page titles") && !shows("Sessions"))
        // Back is the list, with every Mac's.
        back()
        assertTrue(shows("Add a coupon field") && shows("Shorten the page titles"))
    }

    @Test
    fun backFromATabGoesToTheSessions() {
        connect()
        tab("Macs")
        tap("Studio")
        assertTrue(shows("Denrei Version"))
        back()
        assertEquals(Tab.MACS, model.tab)
        back()
        assertEquals(Tab.SESSIONS, model.tab)
        assertTrue(!controller.get().onBackPressedDispatcher.hasEnabledCallbacks())
    }

    @Test
    fun theListSaysWhyThereIsNoMacOnlyOnceNoneIsBeingConnectedTo() {
        connect()
        for (host in model.hosts) host.event("state", """{"state":"connecting"}""")
        compose.waitForIdle()
        assertTrue(shows("Shorten the page titles") && !shows("Try Again"))
        model.hosts[0].event("state", """{"state":"failed","error":{"code":"no_answer"}}""")
        compose.waitForIdle()
        assertTrue(!shows("Try Again"))
        model.hosts[1].event("state", """{"state":"failed","error":{"code":"no_answer"}}""")
        compose.waitForIdle()
        assertTrue(shows("Try Again"))
    }

    @Test
    fun aMacsPageAsksHowMuchOfItIsInUse() {
        asks = true
        connect()
        tab("Macs")
        tap("Studio")
        assertTrue(shows("Memory") && shows("95 GB free"))
    }

    @Test
    fun newSessionMovesToTheMacPicked() {
        connect()
        tap("New Session")
        // The Mac used last.
        val form = model.hosts[0].form!!
        form.prompt = "Fix the test"
        compose.waitForIdle()
        compose.onNode(hasText("Studio") and hasClickAction() and SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.Button)).performClick()
        compose.waitForIdle()
        assertNull(model.hosts[0].form)
        assertEquals("Fix the test", model.hosts[1].form?.prompt)
        tap("Close")
        assertNull(model.hosts[1].form)
    }

    @Test
    fun aDirectoryPickedInTheListOfAllShowsInTheForm() {
        asks = true
        connect(second = false)
        tap("New Session")
        assertTrue(shows("shop") && !shows("dotfiles"))
        tap("All Directories")
        compose.onNode(hasSetTextAction() and hasText("Search directories")).assertExists()
        tap("dotfiles")
        assertEquals("dotfiles", model.hosts[0].form?.selected?.name)
        assertTrue(shows("dotfiles") && !shows("Search directories"))
    }

    @Test
    fun aMacShowsTheNameTheUserGaveIt() {
        connect()
        tab("Macs")
        tap("Studio")
        assertTrue(shows("Rename"))
        // Not through Rename: a field in a dialog never settles in Robolectric.
        fun name(text: String) {
            model.rename(model.hosts[1], text)
            compose.waitForIdle()
        }
        // The other is reached through it.
        model.hosts[0].event("state", """{"state":"online","hub":"Studio","hub_id":"h2"}""")
        name("Work Mac")
        assertEquals("Work Mac", model.hosts[0].hub)
        assertTrue(shows("Work Mac") && !shows("Studio"))
        // A stranger's Mac may take either name.
        assertEquals(listOf("h2", "h2"), listOf("work mac", "Studio").map { model.namesake("h3", it)?.id })
        // The Mac says its own name again as it connects.
        mac.another("Studio").forEach(model.hosts[1]::says)
        assertEquals(listOf("Desk", "Work Mac"), model.hosts.map { it.name })
        name("")
        assertTrue(shows("Studio") && !shows("Work Mac"))
    }

    @Test
    fun aMacForgottenLeavesItsPage() {
        connect()
        tab("Macs")
        tap("Studio")
        tap("Forget")
        compose.onAllNodes(hasText("Forget") and hasClickAction()).fetchSemanticsNodes().size.let {
            compose.onAllNodes(hasText("Forget") and hasClickAction())[it - 1].performClick()
        }
        compose.waitForIdle()
        assertEquals(listOf("Desk"), model.hosts.map { it.name })
        assertTrue(!shows("Denrei Version") && shows("Desk"))
    }
}
