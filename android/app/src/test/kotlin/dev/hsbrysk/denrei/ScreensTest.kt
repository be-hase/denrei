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
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.performClick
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
import dev.hsbrysk.denrei.model.Notifications
import dev.hsbrysk.denrei.model.Preferences
import dev.hsbrysk.denrei.model.ServerMessage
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
private const val ONE_MAC = """{"id":"h1","name":"Desk"}"""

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
        visit("hosts", null) { takeBack() }
        visit("settings", null) {
            takeBack()
            tap("Settings")
        }
        macs = """{"id":"h1","name":"Desk","notify":true,"notify_told":["answer","done"]},{"id":"h2","name":"Studio","notify":false},""" +
            """{"id":"h3","name":"Mini","notify":true,"local_only":true}"""
        for ((name, allowed) in listOf("notifications" to true, "notifications-failed" to true, "notifications-denied" to false)) {
            visit(name, null) {
                system.shows = allowed
                model.notifications.changed()
                if (name == "notifications-failed") system.registers.last().second(false)
                takeBack()
                tap("Settings")
                tap("Notifications")
            }
        }
        macs = ONE_MAC
        visit("pair", null) {
            takeBack()
            tap("Pair a Mac")
        }
        visit("list", null)
        visit("list-ended", null) { tap("Ended (1)") }
        visit("list-menu", null) { tap("More") }
        visit("end-sessions", null) {
            tap("More")
            tap("End Sessions…")
        }
        visit("end-sessions-chosen", null) {
            tap("More")
            tap("End Sessions…")
            tap("Add a coupon field")
        }
        visit("new-session", null) { tap("New Session") }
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
        host.connects(mac)
        show(session)
        then()
        compose.waitForIdle()
        take("screen-$name")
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
        // A row has a More of its own: the one of the bar at the top. Else the last, in the sheet that is in front.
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
        host.event("state", """{"state":"online"}""")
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
        if (shown != model to session) {
            shown = model to session
            model.openSession = session?.let { "h1" to it }
            model.openHost = "h1"
        }
        compose.waitForIdle()
    }

    @OptIn(ExperimentalRoborazziApi::class)
    private fun take(name: String): File = File(out, "${look.joinToString("-")}-$name.png").also {
        captureScreenRoboImage(it.path, RoborazziOptions(taskType = RoborazziTaskType.Record))
    }

    private val answers = object : Core {
        override fun call(what: String, vararg fields: Pair<String, Any?>): JsonElement {
            val answer = fields.toMap()["json"]?.takeIf { what == "send" && asks }?.let { mac.answer(it.toString()) }
            // Once the command waits for it.
            if (answer != null) Handler(Looper.getMainLooper()).post { host.says(answer) }
            return JsonNull
        }
    }
}
