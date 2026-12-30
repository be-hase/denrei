package dev.hsbrysk.denrei

import android.app.Application
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.Surface
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextInput
import androidx.fragment.app.FragmentActivity
import com.github.takahirom.roborazzi.ExperimentalRoborazziApi
import com.github.takahirom.roborazzi.RoborazziOptions
import com.github.takahirom.roborazzi.RoborazziTaskType
import com.github.takahirom.roborazzi.captureScreenRoboImage
import dev.hsbrysk.denrei.core.HostStore
import dev.hsbrysk.denrei.model.AppModel
import dev.hsbrysk.denrei.model.Attention
import dev.hsbrysk.denrei.model.Core
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.ImageCache
import dev.hsbrysk.denrei.model.Notifications
import dev.hsbrysk.denrei.model.Preferences
import dev.hsbrysk.denrei.model.Shared
import dev.hsbrysk.denrei.model.jsonOf
import dev.hsbrysk.denrei.model.obj
import dev.hsbrysk.denrei.model.parseObject
import dev.hsbrysk.denrei.model.str
import dev.hsbrysk.denrei.ui.DenreiTheme
import dev.hsbrysk.denrei.ui.LocalShell
import dev.hsbrysk.denrei.ui.Navigation
import dev.hsbrysk.denrei.ui.Shell
import java.io.File
import java.util.Locale
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.android.controller.ActivityController
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/** What is written goes along when a session or New Session gives way to another. */
@OptIn(ExperimentalRoborazziApi::class)
@RunWith(ScreensRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(application = Application::class, sdk = [35], qualifiers = "ja-w411dp-h891dp-hdpi", instrumentedPackages = ["dev.hsbrysk.denrei"])
class WrittenTest {
    @get:Rule
    val compose = createEmptyComposeRule()

    private lateinit var model: AppModel
    private lateinit var preferences: Preferences
    private lateinit var lock: AppLock
    private lateinit var controller: ActivityController<FragmentActivity>
    private val host get() = model.hosts.first()
    private val session get() = host.sessions.getValue("claude:a")

    @Before
    fun open() {
        useStrings(Locale.JAPANESE)
        SystemClock.setCurrentTimeMillis(1765700300000)
        val kept = KeptInMemory()
        val safe = SafeInMemory().also { it.files["hosts"] = """{"hosts":[{"id":"h1","name":"Desk"}]}""".toByteArray() }
        preferences = Preferences(kept)
        lock = AppLock(preferences)
        val images = ImageCache(File(System.getProperty("java.io.tmpdir"), "denrei-written"))
        model = AppModel(
            answers, HostStore(safe), kept, images, preferences, Attention(kept), "Test",
            Notifications(silentCore, kept, preferences, FakeNotifySystem()),
        )
        controller = Robolectric.buildActivity(FragmentActivity::class.java).setup()
        val activity = controller.get()
        activity.setContent {
            DenreiTheme {
                Surface(Modifier.fillMaxSize()) {
                    CompositionLocalProvider(LocalShell provides Shell(activity, model, lock)) { Navigation(lock.locked) {} }
                }
            }
        }
        compose.waitForIdle()
    }

    @After
    fun close() = controller.close()

    private val sent = mutableListOf<String>()
    private var full = false

    /** A Mac that answers what is asked of it here. */
    private val answers = object : Core {
        override fun call(what: String, vararg fields: Pair<String, Any?>): JsonElement {
            val command = fields.toMap()["json"]?.takeIf { what == "send" }?.let { parseObject(it.toString()) } ?: return JsonNull
            val op = command.str("op") ?: command.obj("op")?.str("op") ?: return JsonNull
            sent += op
            val said = when (op) {
                "launch.start" -> if (full) """"ok":false,"code":"limit"""" else """"ok":true,"data":{"launch":"k1"}"""
                "launch.models" -> """"ok":true,"data":{"models":[],"resume":true}"""
                "session.end" -> """"ok":true""".also { full = false }
                "launch.settings" -> """"ok":true"""
                else -> return JsonNull
            }
            Handler(Looper.getMainLooper()).post { host.says("""{"t":"result","id":"${command.str("id")}",$said}""") }
            return JsonNull
        }
    }

    private fun summary(id: String, status: String = "active", launch: String = "l1") =
        """"id":"$id","agent":"claude","cwd":"/src/shop","surface":"launched","rc":${status == "active"},"status":"$status","turn":"idle","title":"クーポン欄の追加","launch":{"id":"$launch","held":"daemon"}"""

    private fun connects(status: String = "active") {
        host.event("state", """{"state":"online"}""")
        host.says("""{"t":"welcome","host":{"name":"Desk"},"sessions":[{${summary("claude:a", status)}}]}""")
        host.says("""{"t":"caught_up"}""")
        session.commandsListed(
            parseObject("""{"commands":[{"name":"plan","kind":"builtin","run":"settings"},{"name":"clear","kind":"builtin","run":"new_session"}]}"""),
        )
        model.openSession = "h1" to "claude:a"
        model.openHost = "h1"
        compose.waitForIdle()
    }

    private fun tap(text: String) {
        compose.onNode(hasText(text) and hasClickAction()).performClick()
        compose.waitForIdle()
    }

    private fun eventually(what: () -> Boolean) = compose.waitUntil(10_000) {
        compose.waitForIdle()
        what()
    }

    private fun sends(text: String) {
        session.draft = text
        compose.waitForIdle()
        compose.onNode(hasContentDescription("送信")).performClick()
        compose.waitForIdle()
    }

    /** Locks, then unlocks as the owner would. */
    private fun locks() {
        preferences.appLock = true
        preferences.lockAfter = 0
        lock.left()
        lock.returned()
        assertTrue(lock.locked)
        compose.waitForIdle()
        AppLock::class.java.getDeclaredMethod("setLocked", Boolean::class.java).apply { isAccessible = true }.invoke(lock, false)
        compose.waitForIdle()
    }

    private fun field(text: String) = compose.onNode(hasSetTextAction() and hasText(text))

    @Test
    fun thePairingLinkOutlivesTheLockAndNotTheSheet() {
        // The one Mac's sessions are open.
        compose.onNodeWithContentDescription("戻る").performClick()
        compose.waitForIdle()
        compose.onNodeWithContentDescription("Macとペアリング").performClick()
        compose.waitForIdle()
        field("denrei://pair?…").performTextInput("denrei://pair?half")
        locks()
        field("denrei://pair?half").assertExists()
        compose.onNodeWithContentDescription("閉じる").performClick()
        compose.waitForIdle()
        compose.onNodeWithContentDescription("Macとペアリング").performClick()
        compose.waitForIdle()
        field("denrei://pair?half").assertDoesNotExist()
    }

    @Test
    fun whatFollowsPlanStays() {
        connects()
        sends("/plan テストを直して")
        tap(tr("Cancel"))
        assertEquals("/plan テストを直して", session.draft)
        sends("/plan テストを直して")
        tap(tr("Switch to Plan Mode"))
        eventually { session.draft == "テストを直して" }
        assertTrue("launch.settings" in sent && "prompt.send" !in sent)
    }

    @Test
    fun whatFollowsClearGoesToTheNewSession() = clears(false)

    @Test
    fun whatFollowsClearGoesToTheNewSessionWithTheListFull() = clears(true)

    /** What is written meanwhile in its place stays, its images too. */
    @Test
    fun whatIsWrittenWhileItStartsStays() = clears(false, replaced = true)

    /** Shared to the session while it asks about a `/clear` with nothing after it. */
    @Test
    fun whatIsSharedWhileItAsksGoesToTheNewSession() {
        connects()
        val old = session
        // At work, so ending it asks.
        host.says("""{"t":"event","s":"claude:a","seq":1,"at":1,"kind":"session.updated",${summary("claude:a").replace("idle", "running")}}""")
        compose.waitForIdle()
        assertTrue(old.may.endAsks)
        sends("/clear")
        assertTrue("launch.start" !in sent)
        old.draft = Shared.appended(old.draft, "共有した文")
        tap(tr("End and Start New"))
        eventually { "k1" in host.launches }
        host.says("""{"t":"event","s":"claude:b","seq":1,"at":2,"kind":"session.updated",${summary("claude:b", launch = "k1")}}""")
        host.says("""{"t":"event","s":"","seq":9,"at":9,"kind":"launch.updated","launch":"k1","agent":"claude","path":"/src/shop","device":"d","state":"bound","session":"claude:b"}""")
        eventually { host.sessions.getValue("claude:b").draft == "共有した文" && old.draft.isEmpty() }
    }

    @Test
    fun whatFollowsACommandIsReadAsItIs() {
        connects()
        for ((now, follows) in listOf(
            "/clear a b\n" to "a b", "/clear" to "", "/clear\na" to "a", "/clearer a" to null, "a /clear" to null, "" to null,
        )) {
            session.draft = now
            assertEquals(now, follows, session.follows("/clear a"))
            assertEquals(null, session.follows(""))
        }
    }

    private fun clears(full: Boolean, replaced: Boolean = false) {
        connects()
        this.full = full
        session.images.keep(listOf("u1"), host)
        val old = session
        sends("/clear テストを直して")
        if ("launch.start" !in sent) tap(tr("End and Start New"))
        eventually { "k1" in host.launches }
        assertEquals("/clear テストを直して", old.draft)
        if (replaced) {
            old.draft = "別の指示"
            old.images.putBack(listOf("u2"), host)
        }
        host.says("""{"t":"event","s":"claude:b","seq":1,"at":2,"kind":"session.updated",${summary("claude:b", launch = "k1")}}""")
        host.says("""{"t":"event","s":"","seq":9,"at":9,"kind":"launch.updated","launch":"k1","agent":"claude","path":"/src/shop","device":"d","state":"bound","session":"claude:b"}""")
        val new = host.sessions.getValue("claude:b")
        if (replaced) {
            eventually { new.draft == "テストを直して" && new.images.chips.singleOrNull()?.uploadedId == "u1" }
            assertTrue(old.draft == "別の指示" && old.images.chips.size == 1)
            return
        }
        eventually { new.draft == "テストを直して" && old.draft.isEmpty() && sent.count { it == "session.end" } == 1 }
        assertTrue(new.images.chips.size == 1 && old.images.isEmpty)
    }

    @Test
    fun newSessionsGoesToTheSessionOpenedInItsPlace() {
        connects()
        session.draft = "まず"
        val form = host.newSession(Preferences(KeptInMemory()))
        form.prompt = "テストを直して"
        form.images.keep(listOf("u1"), host)
        form.give(session)
        form.cancel()
        assertEquals("まず テストを直して", session.draft)
        assertTrue(session.images.chips.single().uploadedId == "u1" && form.images.isEmpty)
    }

    /** Its composer has it again once resumed. */
    @Test
    fun anEndedSessionShowsWhatIsWritten() {
        connects("closed")
        runBlocking(kotlinx.coroutines.Dispatchers.Unconfined) { kotlinx.coroutines.withTimeoutOrNull(1) { host.loadModels("claude") } }
        eventually { session.may.resume }
        session.draft = "期限切れのクーポンのテストも追加して。\nそれと、READMEの使い方も直しておいて。"
        compose.waitForIdle()
        compose.onNode(hasText("未送信の指示")).assertExists()
        System.getenv("DENREI_PICTURES")?.let { captureScreenRoboImage("$it/ended-light.png", RoborazziOptions(taskType = RoborazziTaskType.Record)) }
        host.says("""{"t":"event","s":"claude:a","seq":2,"at":2,"kind":"session.updated",${summary("claude:a", launch = "l2")}}""")
        compose.waitForIdle()
        compose.onNode(hasText("未送信の指示")).assertDoesNotExist()
        assertTrue(session.draft.startsWith("期限切れ"))
    }

    /** ...and New Session's. */
    @Test
    fun whatIsWrittenIsThereWhenTheAppStartsAgain() {
        val kept = KeptInMemory()
        fun start() = HostConnection(jsonOf("id" to "h1", "name" to "Desk"), silentCore, kept, host.cache).also {
            it.event("state", """{"state":"online"}""")
            it.says("""{"t":"welcome","host":{"name":"Desk"},"sessions":[{${summary("claude:a")}}]}""")
            it.says("""{"t":"caught_up"}""")
        }
        val before = start()
        before.sessions.getValue("claude:a").draft = "テストを直して"
        before.newSession(Preferences(kept)).prompt = "READMEも"
        val after = start()
        assertEquals("テストを直して", after.sessions.getValue("claude:a").draft)
        assertEquals("READMEも", after.newSession(Preferences(kept)).prompt)
        after.launching.forget()
        assertEquals(null, kept["drafts.h1"])
        assertEquals("", start().sessions.getValue("claude:a").draft)
    }

    /** All of them, and what was shared before one was chosen too. */
    @Test
    fun allThatIsSharedComes() {
        connects()
        val images = List(4) { Uri.parse("content://other/$it") }
        model.share(Shared("一つ目", images))
        model.share(Shared("二つ目", images))
        compose.waitForIdle()
        tap("クーポン欄の追加")
        assertEquals("一つ目\n二つ目", session.draft)
        assertTrue(session.images.chips.size == 8 && session.images.tooMany)
    }
}
