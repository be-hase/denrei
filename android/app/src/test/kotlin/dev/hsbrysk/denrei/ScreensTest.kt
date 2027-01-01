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
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasScrollToIndexAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeUp
import androidx.fragment.app.FragmentActivity
import com.github.takahirom.roborazzi.ExperimentalRoborazziApi
import com.github.takahirom.roborazzi.RoborazziOptions
import com.github.takahirom.roborazzi.RoborazziTaskType
import com.github.takahirom.roborazzi.captureScreenRoboImage
import dev.hsbrysk.denrei.core.HostStore
import dev.hsbrysk.denrei.model.AppModel
import dev.hsbrysk.denrei.model.Attention
import dev.hsbrysk.denrei.model.Core
import dev.hsbrysk.denrei.model.ImageCache
import dev.hsbrysk.denrei.model.MacUsage
import dev.hsbrysk.denrei.model.Notifications
import dev.hsbrysk.denrei.model.Preferences
import dev.hsbrysk.denrei.model.ServerMessage
import dev.hsbrysk.denrei.model.UsageHistory
import dev.hsbrysk.denrei.model.obj
import dev.hsbrysk.denrei.model.parseObject
import dev.hsbrysk.denrei.model.str
import dev.hsbrysk.denrei.model.text
import dev.hsbrysk.denrei.ui.CodeColors
import dev.hsbrysk.denrei.ui.DenreiTheme
import dev.hsbrysk.denrei.ui.LocalShell
import dev.hsbrysk.denrei.ui.Navigation
import dev.hsbrysk.denrei.ui.Shell
import java.io.File
import java.util.Locale
import java.util.TimeZone
import kotlinx.coroutines.Dispatchers
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import org.junit.After
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.junit.runners.model.FrameworkMethod
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.android.controller.ActivityController
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import org.robolectric.internal.bytecode.InstrumentationConfiguration

/** The core is loaded once in a process: here too, it is the one the other tests have. */
class ScreensRunner(of: Class<*>) : RobolectricTestRunner(of) {
    override fun createClassLoaderConfig(method: FrameworkMethod): InstrumentationConfiguration =
        InstrumentationConfiguration.Builder(super.createClassLoaderConfig(method))
            .doNotAcquireClass("dev.hsbrysk.denrei.core.Native").doNotAcquireClass("dev.hsbrysk.denrei.core.Platform").build()
}

/** When it is on every picture: a few minutes after what the scenarios say happened. */
private const val NOW = 1765700300000
private const val SHOP = "claude:shop"
private const val ONE_MAC = """{"id":"h1","name":"Desk","notify":true,"notify_told":["answer","done"]}"""
private const val THREE_MACS =
    """$ONE_MAC,{"id":"h2","name":"Studio","notify":false},{"id":"h3","name":"Mini","notify":true}"""
private const val GAVE_UP = """{"state":"failed","error":{"code":"no_answer"},"gave_up":true}"""

private class Work(val id: String, val dir: String, val turn: String, val minutes: Int, val title: String, val line: String, val mac: Int)

private val WORK = listOf(
    Work("claude:login", "my-app", "awaiting_approval", 1, "Fix the login tests", "I'll run the login tests first.", 0),
    Work("codex:site", "website", "awaiting_approval", 3, "Shorter page title", "Two titles would fit.", 0),
    Work("claude:api", "api-server", "running", 1, "Discount endpoint", "Adding the endpoint and its tests.", 0),
    Work("claude:feeds", "feed-reader", "running", 1, "Import OPML files", "Reading the folders of the file.", 1),
    Work("codex:lazy", "website", "running", 4, "Load images late", "Going through the list pages.", 0),
    Work("claude:update", "my-app", "idle", 12, "Use the new endpoint in the app", "The app uses the new endpoint.", 0),
    Work("claude:total", "api-server", "idle", 15, "Cart total with a discount", "Fractions are rounded down.", 0),
    Work("claude:dark", "my-app/.claude/worktrees/calm-river", "idle", 40, "Colors in dark mode", "Two places in the settings are fixed.", 0),
    Work("codex:deps", "api-server", "idle", 65, "Update the dependencies", "All tests pass.", 0),
    Work("claude:badge", "feed-reader", "idle", 125, "Badge with unread items", "It shows 99+ at most.", 1),
    Work("claude:form", "website", "idle", 185, "Contact form", "Added the page after sending.", 0),
    Work("claude:start", "my-app", "idle", 310, "Faster start", "It starts about 40% faster.", 0),
    Work("codex:sort", "feed-reader", "idle", 1500, "Order of search results", "The newest come first.", 1),
    Work("claude:readme", "api-server", "idle", 1600, "Tidy up the README", "The steps are three now.", 0),
)

/**
 * Draws the app's screens into the directory `DENREI_PICTURES`, to be compared with those of
 * another version (`scripts/screens.py`); without it, nothing is drawn. `DENREI_LOOK` is the
 * language and the look: `ja` or `en`, then `light`, `dark` or `large` (twice the text size).
 */
@RunWith(ScreensRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
// The app's own classes read the test's clock.
@Config(application = Application::class, sdk = [35], instrumentedPackages = ["dev.hsbrysk.denrei"])
class ScreensTest {
    @get:Rule
    val compose = createEmptyComposeRule()

    private val look = (System.getenv("DENREI_LOOK") ?: "en-light").split("-")
    private lateinit var out: File
    private lateinit var model: AppModel
    private val host get() = model.hosts.first()
    private var macs = ONE_MAC
    private val system = FakeNotifySystem()
    private var controller: ActivityController<FragmentActivity>? = null

    @Before
    fun prepare() {
        val directory = System.getenv("DENREI_PICTURES")
        assumeTrue("no DENREI_PICTURES", directory != null)
        CodeColors.on = Dispatchers.Unconfined
        out = File(directory!!)
        TimeZone.setDefault(TimeZone.getTimeZone("UTC"))
        useStrings(if (look[0] == "ja") Locale.JAPANESE else Locale.ENGLISH)
        RuntimeEnvironment.setQualifiers("${look[0]}-w411dp-h891dp-${if ("dark" in look) "night" else "notnight"}-hdpi")
        if ("large" in look) RuntimeEnvironment.setFontScale(2f)
        SystemClock.setCurrentTimeMillis(NOW)
    }

    @After
    fun close() {
        controller?.close()
    }

    /** Every step of every scenario: the session it is about, or the list. */
    @Test
    fun scenarios() {
        for (file in File(System.getProperty("denrei.scenarios")!!).listFiles().orEmpty().sorted()) {
            if (!file.name.endsWith(".json") || file.name.endsWith(".expected.json")) continue
            start()
            asks = false
            var last = mapOf<String, ByteArray>()
            scenario(file.name.removeSuffix(".json")) { n, step ->
                val session = (step.str("s") ?: message(step)?.str("s"))?.takeIf { it in host.sessions }
                show(session)
                val of = session ?: "list"
                val picture = take("${file.name.removeSuffix(".json")}-%03d-${of.replace(":", "-")}".format(n + 1))
                val bytes = picture.readBytes()
                // Nothing new to see.
                if (last[of]?.contentEquals(bytes) == true) picture.delete()
                last = last + (of to bytes)
            }
        }
    }

    /** What is opened by tapping, on a Mac with something of everything. */
    @Test
    fun screens() {
        visit("settings", null) { tab("Settings") }
        macs = ""
        visit("no-macs", null)
        visit("macs-none", null) { tab("Macs") }
        macs = THREE_MACS
        visit("list-several", null) { others() }
        visit("list-many", null) { many() }
        visit("list-many-menu", null) {
            many()
            tap("Group By")
        }
        visit("list-many-projects", null) {
            many()
            tap("Group By")
            tap("Project")
        }
        visit("list-several-end", null) {
            others()
            toTheEnd()
            tap("Ended (1)")
            toTheEnd()
        }
        visit("list-one-of-several", null) {
            others()
            tap("Studio")
        }
        visit("list-one-away", null) {
            others()
            model.onlyHost = "h3"
        }
        visit("list-none-online", null) {
            others()
            host.event("state", GAVE_UP)
            model.hosts[1].event("state", """{"state":"offline"}""")
            model.hosts[1].event("state", """{"state":"connecting"}""")
        }
        visit("list-reconnecting", null) {
            others()
            for (each in model.hosts) {
                each.event("state", """{"state":"offline"}""")
                each.event("state", """{"state":"connecting"}""")
            }
        }
        visit("new-session-several", null) {
            others()
            tap("New Session")
        }
        visit("macs", null) {
            others()
            tab("Macs")
        }
        for ((name, of) in listOf("mac-old" to "Studio", "mac-away" to "Mini")) {
            visit(name, null) {
                others()
                tab("Macs")
                if (of == "Mini") toTheEnd()
                tap(of)
            }
        }
        for ((n, failed) in listOf("relay" to null, "relay_offline" to null, "no_direct_path" to null, "not_found" to null, "relay_offline" to "Desk", "hub_unreachable" to "Desk").withIndex()) {
            visit("mac-failure-${n + 1}", null) {
                val (code, hub) = failed
                model.hosts[2].event("state", """{"state":"failed","error":{"code":"$code"}${hub?.let { ""","hub":"$it","hub_id":"h1"""" }.orEmpty()}}""")
                tab("Macs")
                toTheEnd()
                tap("Mini")
            }
        }
        visit("mac-through-hub", null) {
            others()
            model.hosts[1].event("state", """{"state":"online","path":"internet","pair":"relay","hub":"Desk","hub_id":"h1"}""")
            tab("Macs")
            tap("Studio")
        }
        macs = ONE_MAC
        val batteries = listOf(Triple(0.58, true, true), Triple(0.18, false, false), Triple(0.07, false, false))
        for ((n, name) in listOf("mac", "mac-disk-low", "mac-disk-very-low").withIndex()) {
            visit(name, null) {
                mac.free = listOf(95, 41, 9)[n]
                mac.battery = batteries[n]
                tab("Macs")
                tap("Desk")
                // As after two minutes on its page.
                val now = System.currentTimeMillis()
                model.hosts[0].usage = (0..62).fold(UsageHistory()) { usage, n ->
                    val at = now - (62 - n) * 2_000
                    usage.and(MacUsage.of(parseObject(mac.usage(at)))!!, at)
                }
            }
        }
        mac.free = 95
        mac.battery = batteries[0]
        for ((name, allowed) in listOf("settings-push-failed" to true, "settings-denied" to false)) {
            visit(name, null) {
                system.shows = allowed
                model.notifications.changed()
                if (allowed) system.registers.last().second(false)
                tab("Settings")
            }
        }
        system.shows = true
        macs = """{"id":"h1","name":"Desk","notify":true,"local_only":true}"""
        visit("mac-local-only", null) {
            tab("Macs")
            tap("Desk")
        }
        macs = ONE_MAC
        visit("pair", null) {
            tab("Macs")
            tap("Pair a Mac")
        }
        visit("list", null)
        visit("list-ended", null) { tap("Ended (1)") }
        visit("list-menu", null) { tap("More") }
        visit("end-sessions", null) {
            tab("Macs")
            tap("Desk")
            tap("End Sessions…")
        }
        visit("end-sessions-chosen", null) {
            tab("Macs")
            tap("Desk")
            tap("End Sessions…")
            tap("Add a coupon field")
        }
        visit("new-session", null) { tap("New Session") }
        visit("new-session-directories", null) {
            tap("New Session")
            tap("All Directories")
        }
        visit("new-session-picked", null) {
            tap("New Session")
            tap("shop")
        }
        visit("new-session-sent", null) {
            tap("New Session")
            tap("shop")
            tap("Launch")
        }
        visit("new-session-settings", null) {
            tap("New Session")
            tap("Model and Permissions")
        }
        visit("new-session-conversations", null) {
            tap("New Session")
            tap("shop")
            tap("Conversation")
        }
        visit("session", SHOP)
        visit("session-tool", SHOP) { tap("npm test") }
        visit("session-menu", SHOP) { tap("More") }
        visit("session-composer", SHOP) { tap("Type an instruction") }
        visit("session-settings", SHOP) {
            tap("Type an instruction")
            tap("Large")
        }
        visit("session-modes", SHOP) {
            tap("Type an instruction")
            tap("Permission Mode")
        }
        // Not Rename: a field in a dialog never settles in Robolectric.
        for ((name, item) in listOf("side-chat" to "Side Chat", "tasks" to "Background Tasks (2)", "open-on-mac" to "Open on Mac", "end" to "End Session")) {
            visit(name, SHOP) {
                tap("More")
                tap(item)
            }
        }
        visit("task-command", SHOP) {
            tap("More")
            tap("Background Tasks (2)")
            tap("Start the server")
        }
        visit("palette", SHOP) { host.sessions.getValue(SHOP).draft = "/" }
        visit("draft", SHOP) { host.sessions.getValue(SHOP).draft = "Now the same for gift cards,\nplease." }
        visit("running", "codex:notes")
        visit("approval", "claude:api")
        visit("ended", "claude:old")
        for ((name, row) in listOf("resume" to null, "resume-model" to "AI Model", "resume-modes" to "Permission Mode")) {
            visit(name, "claude:old") {
                tap("More")
                tap("Resume")
                row?.let(::tap)
            }
        }
        for ((name, state) in listOf("offline" to """{"state":"offline"}""", "connecting" to """{"state":"connecting"}""", "failed" to """{"state":"failed","error":{"code":"no_answer"}}""")) {
            visit("list-$name", null) { host.event("state", state) }
            visit("session-$name", SHOP) { host.event("state", state) }
        }
    }

    /** Takes a picture of a [session]'s screen, or of the list, after [then]. */
    private fun visit(name: String, session: String?, then: () -> Unit = {}) {
        start()
        asks = true
        model.hosts.firstOrNull()?.connects(mac)
        show(session)
        then()
        compose.waitForIdle()
        take("screen-$name")
    }

    /** The second Mac is connected over the internet, and the third was, until it could be reached no more. */
    private fun others() {
        val (_, second, third) = model.hosts
        second.event("state", """{"state":"online","path":"internet"}""")
        mac.another("Studio").forEach(second::says)
        third.event("state", """{"state":"online"}""")
        listOf(
            """{"t":"welcome","host":{"name":"Mini","version":"0.2.12"},"clock":$NOW,"sessions":[{"id":"claude:sums","agent":"claude","cwd":"/Users/me/src/reports","surface":"launched","rc":true,"status":"active","turn":"idle","title":"Add up the expenses","launch":{"id":"l1","held":"daemon"}}]}""",
            """{"t":"event","s":"claude:sums","seq":1,"at":${NOW - 90_000_000},"kind":"message.assistant","final":true,"markdown":"November is added up."}""",
            """{"t":"caught_up"}""",
        ).forEach(third::says)
        third.event("state", GAVE_UP)
        compose.waitForIdle()
    }

    /** Many sessions, several in each project. */
    private fun many() {
        others()
        for ((n, mac) in listOf("Desk", "Studio").withIndex()) {
            val its = WORK.filter { it.mac == n }
            val sessions = its.joinToString(",") {
                """{"id":"${it.id}","agent":"${it.id.substringBefore(':')}","cwd":"/Users/me/src/${it.dir}","surface":"launched","rc":true,"status":"active","turn":"${it.turn}","title":"${it.title}","last_seq":1000,"launch":{"id":"l-${it.id}","held":"daemon"}}"""
            }
            model.hosts[n].says("""{"t":"welcome","host":{"name":"$mac","version":"0.2.12"},"clock":$NOW,"sessions":[$sessions]}""")
            for (it in its) {
                model.hosts[n].says("""{"t":"event","s":"${it.id}","seq":1001,"at":${NOW - it.minutes * 60_000L},"kind":"message.assistant","final":true,"markdown":"${it.line}"}""")
            }
            model.hosts[n].says("""{"t":"caught_up"}""")
        }
        compose.waitForIdle()
    }

    /** Scrolls the list on the screen, not the row of Macs above it. */
    private fun toTheEnd() {
        val list = compose.onNode(hasScrollToIndexAction() and SemanticsMatcher.keyIsDefined(SemanticsProperties.VerticalScrollAxisRange))
        repeat(4) { list.performTouchInput { swipeUp(centerY, centerY / 4) } }
        compose.waitForIdle()
    }

    private fun tab(english: String) {
        compose.onNode(hasText(tr(english)) and SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.Tab)).performClick()
        compose.waitForIdle()
    }

    /** Taps what says [english], in the language of the pictures. */
    private fun tap(english: String) {
        val counted = Regex("""(.*) \((\d+)\)""").matchEntire(english)
        val text = when {
            english.startsWith("Background Tasks (") -> tr("Background Tasks (%lld)", counted!!.groupValues[2].toInt())
            counted != null -> "${tr(counted.groupValues[1])} (${counted.groupValues[2]})"
            else -> tr(english)
        }
        val nodes = compose.onAllNodes(hasText(text, substring = true) or hasContentDescription(text))
        val found = nodes.fetchSemanticsNodes()
        // The More of the bar at the top, or of the first row. Else the last, in the sheet that is in front.
        nodes[if (english == "More") found.indices.minBy { found[it].boundsInRoot.top } else found.lastIndex].performClick()
        compose.waitForIdle()
    }

    private fun takeBack() {
        controller!!.get().onBackPressedDispatcher.onBackPressed()
        compose.waitForIdle()
    }

    // What the screens are opened with

    private fun start() {
        controller?.close()
        val kept = KeptInMemory()
        val safe = SafeInMemory().also { it.files["hosts"] = """{"hosts":[$macs]}""".toByteArray() }
        val preferences = Preferences(kept)
        model = AppModel(
            answers, HostStore(safe), kept, ImageCache(File(out, ".images")), preferences, Attention(kept), "Test",
            Notifications(answers, kept, preferences, system),
        )
        model.hosts.firstOrNull()?.event("state", """{"state":"online"}""")
        controller = Robolectric.buildActivity(FragmentActivity::class.java).setup()
        val activity = controller!!.get()
        activity.setContent {
            DenreiTheme {
                Surface(Modifier.fillMaxSize()) {
                    CompositionLocalProvider(LocalShell provides Shell(activity, model, AppLock(preferences))) { Navigation(false) {} }
                }
            }
        }
        compose.waitForIdle()
    }

    private fun scenario(name: String, then: (Int, JsonObject) -> Unit = { _, _ -> }) =
        ScenarioRun(File(System.getProperty("denrei.scenarios")!!, "$name.json").readText(), host).play(then)

    /** The message of a step of the Mac's. */
    private fun message(step: JsonObject) = step["mac"]?.let { it as? JsonObject ?: it.text?.let(::parseObject) }

    private val mac = MadeUpMac(NOW)
    private var asks = false
    private var shown: Pair<AppModel, String?>? = null

    private fun show(session: String?) {
        val was = shown?.takeIf { it.first == model }?.second
        if (was != session) {
            shown = model to session
            if (session != null) model.openSession("h1", session) else takeBack()
        }
        compose.waitForIdle()
    }

    @OptIn(ExperimentalRoborazziApi::class)
    private fun take(name: String): File = File(out, "${look.joinToString("-")}-$name.png").also {
        captureScreenRoboImage(it.path, RoborazziOptions(taskType = RoborazziTaskType.Record))
    }

    private val answers = object : Core {
        override fun call(what: String, vararg fields: Pair<String, Any?>): JsonElement {
            val sent = fields.toMap()
            val answer = sent["json"]?.takeIf { what == "send" && asks }?.let { mac.answer(it.toString()) }
            // Once the command waits for it.
            if (answer != null) Handler(Looper.getMainLooper()).post { model.host(sent["host"].toString())?.says(answer) }
            return JsonNull
        }
    }
}
