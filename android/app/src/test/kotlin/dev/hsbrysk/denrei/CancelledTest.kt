package dev.hsbrysk.denrei

import android.app.Application
import android.graphics.Bitmap
import android.graphics.Color
import android.os.SystemClock
import android.view.View
import android.view.ViewGroup
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.Surface
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.performClick
import androidx.fragment.app.FragmentActivity
import com.github.takahirom.roborazzi.ExperimentalRoborazziApi
import com.github.takahirom.roborazzi.RoborazziOptions
import com.github.takahirom.roborazzi.RoborazziTaskType
import com.github.takahirom.roborazzi.captureScreenRoboImage
import dev.hsbrysk.denrei.core.HostStore
import dev.hsbrysk.denrei.model.AppModel
import dev.hsbrysk.denrei.model.Attention
import dev.hsbrysk.denrei.model.Composing
import dev.hsbrysk.denrei.model.ImageCache
import dev.hsbrysk.denrei.model.ImageSettings
import dev.hsbrysk.denrei.model.Notifications
import dev.hsbrysk.denrei.model.Preferences
import dev.hsbrysk.denrei.ui.DenreiTheme
import dev.hsbrysk.denrei.ui.LocalShell
import dev.hsbrysk.denrei.ui.Navigation
import dev.hsbrysk.denrei.ui.Shell
import java.io.ByteArrayOutputStream
import java.io.File
import java.nio.ByteBuffer
import java.util.Locale
import kotlinx.coroutines.runBlocking
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.android.controller.ActivityController
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/** An instruction cancelled in the queue, back in the composer on screen. */
@RunWith(ScreensRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(application = Application::class, sdk = [35], qualifiers = "ja-w411dp-h891dp-hdpi", instrumentedPackages = ["dev.hsbrysk.denrei"])
class CancelledTest {
    @get:Rule
    val compose = createEmptyComposeRule()

    private lateinit var model: AppModel
    private lateinit var controller: ActivityController<FragmentActivity>
    private val host get() = model.hosts.first()
    private val session get() = host.sessions.getValue("claude:a")

    @Before
    fun open() {
        useStrings(Locale.JAPANESE)
        SystemClock.setCurrentTimeMillis(1765700300000)
        val kept = KeptInMemory()
        val safe = SafeInMemory().also { it.files["hosts"] = """{"hosts":[{"id":"h1","name":"Desk"}]}""".toByteArray() }
        val preferences = Preferences(kept)
        val images = ImageCache(File(System.getProperty("java.io.tmpdir"), "denrei-cancelled"))
        model = AppModel(
            silentCore, HostStore(safe), kept, images, preferences, Attention(kept), "Test",
            Notifications(silentCore, kept, preferences, FakeNotifySystem()),
        )
        host.event("state", """{"state":"online"}""")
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

    /** Plays it with [written] in the composer; [then] runs on the session's screen after each step. */
    private fun play(written: String, attached: List<String> = emptyList(), then: (Int) -> Unit) {
        val steps = """
            {"steps": [
              {"mac": {"t": "welcome", "host": {"name": "Desk", "prompt_cancel": true}, "sessions": [{"id": "claude:a", "agent": "claude",
                "cwd": "/src/shop", "surface": "launched", "rc": true, "status": "active", "turn": "running", "title": "クーポン欄の追加",
                "launch": {"id": "l1", "held": "daemon"}}]}},
              {"mac": {"t": "caught_up"}},
              {"mac": {"t": "event", "s": "claude:a", "seq": 1, "at": 1765700001000, "kind": "message.user", "origin": "device",
                "text": "カートにクーポン欄を追加して"}},
              {"do": "send", "s": "claude:a", "text": "テストも追加して", "attachments": [${attached.joinToString { "\"$it\"" }}], "as": "c1"},
              {"do": "answered", "as": "c1"},
              {"mac": {"t": "event", "s": "claude:a", "seq": 2, "at": 1765700002000, "kind": "prompt.state", "command_id": "{{c1}}",
                "state": "queued", "position": 1}},
              {"do": "write", "s": "claude:a", "text": "$written"},
              {"do": "cancel", "s": "claude:a", "id": "{{c1}}"},
              {"mac": {"t": "event", "s": "claude:a", "seq": 3, "at": 1765700003000, "kind": "prompt.state", "command_id": "{{c1}}",
                "state": "discarded", "reason": "cancelled", "detail": {"code": "cancelled"}}}]}
        """.trimIndent()
        ScenarioRun(steps, host).play { n, _ ->
            if (n == 0) {
                model.openSession = "h1" to "claude:a"
                model.openHost = "h1"
            }
            compose.waitForIdle()
            then(n + 1)
        }
    }

    private fun eventually(what: () -> Boolean) = compose.waitUntil(10_000) {
        compose.waitForIdle()
        what()
    }

    private fun input(): InputConnection? {
        fun look(view: View): InputConnection? = view.takeIf { it.onCheckIsTextEditor() }?.onCreateInputConnection(EditorInfo())
            ?: (view as? ViewGroup)?.let { group -> (0 until group.childCount).firstNotNullOfOrNull { look(group.getChildAt(it)) } }
        return look(controller.get().window.decorView)
    }

    /** What an input method is still composing isn't lost, or written twice. */
    @Test
    fun comesBackWhileJapaneseIsBeingComposed() = play("") { n ->
        if (n == 7) {
            compose.onNode(hasSetTextAction()).performClick()
            compose.waitForIdle()
            input()!!.apply {
                commitText("README", 1)
                setComposingText("もなおして", 1)
            }
            compose.waitForIdle()
            assertEquals("READMEもなおして", session.draft)
        }
        if (n == 9) {
            assertEquals("テストも追加して\nREADMEもなおして", session.draft)
            // The field's text was changed for it: Android gives the input method another connection.
            input()!!.apply {
                setComposingText("ね", 1)
                commitText("。", 1)
            }
            compose.waitForIdle()
            assertEquals("テストも追加して\nREADMEもなおして。", session.draft)
        }
    }

    /** What is typed next goes where the cursor was in what is written. */
    @Test
    fun leavesTheCursorWhereItWas() = play("") { n ->
        if (n == 7) {
            compose.onNode(hasSetTextAction()).performClick()
            compose.waitForIdle()
            input()!!.apply {
                commitText("READMEも", 1)
                setSelection(6, 6)
            }
            compose.waitForIdle()
        }
        if (n == 9) {
            input()!!.commitText(".md", 1)
            compose.waitForIdle()
            assertEquals("テストも追加して\nREADME.mdも", session.draft)
        }
    }

    /** More images than an instruction takes: all are there, and it can't be sent until some are removed. */
    @Test
    fun imagesPastTheMostAreKept() = images(true)

    @Test
    fun wordsComeBackAboveWhatIsWritten() = images(false)

    private fun images(many: Boolean) {
        val out = System.getenv("DENREI_PICTURES")?.let(::File)
        val sent = listOf(picture(Color.rgb(255, 149, 0)), picture(Color.rgb(255, 45, 85)))
        play("READMEも直して", if (many) listOf("u1", "u2") else emptyList()) { n ->
            if (n == 1) runBlocking { sent.forEachIndexed { i, data -> host.cache.store(ByteBuffer.wrap(data), "u${i + 1}", host.id, host.cache.epoch(host.id)) } }
            if (many && n == 7) {
                repeat(5) { session.images.add(ImageSettings()) { picture(Color.rgb(48, 176, 199)) } }
                eventually { session.images.sendable }
            }
            if (out != null && (n == 7 || n == 9)) {
                if (many) eventually { session.images.chips.all { it.preview != null } }
                compose.waitForIdle()
                take(File(out, "${if (many) "images" else "text"}-$n.png"))
            }
            if (n != 9 || out != null) return@play
            assertEquals("テストも追加して\nREADMEも直して", session.draft)
            if (!many) return@play
            assertTrue(session.images.chips.size == 7 && session.images.tooMany)
            // Those that came back are last, to be uploaded anew.
            val back = session.images.chips.takeLast(2)
            eventually { back.all { it.prepared != null } }
            assertTrue(back.zip(sent).all { (chip, data) -> chip.prepared!!.bytes().contentEquals(data) && chip.uploadedId == null })
            val composing = Composing(host, session)
            assertFalse(composing.canSend)
            composing.submit()
            assertTrue(!composing.sending && session.pending.isEmpty())
            session.images.remove(session.images.chips.first())
            eventually { composing.canSend }
        }
    }

    @Test
    fun anAttachedImageOpensOnATapAndTheCrossRemovesIt() = play("") { n ->
        if (n != 3) return@play
        session.images.add(ImageSettings()) { picture(Color.RED) }
        eventually { session.images.chips.singleOrNull()?.usable == true }
        compose.waitForIdle()
        compose.onNodeWithContentDescription("送信する画像").performClick()
        compose.waitForIdle()
        compose.onNodeWithContentDescription("閉じる").performClick()
        compose.waitForIdle()
        assertEquals(1, session.images.chips.size)
        compose.onNodeWithContentDescription("画像を削除").performClick()
        compose.waitForIdle()
        assertTrue(session.images.isEmpty)
    }

    @OptIn(ExperimentalRoborazziApi::class)
    private fun take(file: File) = captureScreenRoboImage(file.path, RoborazziOptions(taskType = RoborazziTaskType.Record))

    private fun picture(color: Int) = ByteArrayOutputStream().also {
        Bitmap.createBitmap(120, 120, Bitmap.Config.ARGB_8888).apply { eraseColor(color) }.compress(Bitmap.CompressFormat.PNG, 100, it)
    }.toByteArray()
}
