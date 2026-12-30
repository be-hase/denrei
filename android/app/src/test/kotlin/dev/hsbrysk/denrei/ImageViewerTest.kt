package dev.hsbrysk.denrei

import android.app.Application
import android.graphics.Bitmap
import androidx.activity.compose.setContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.doubleClick
import androidx.compose.ui.test.hasAnyDescendant
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.isRoot
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipe
import androidx.compose.ui.test.swipeDown
import androidx.compose.ui.test.swipeLeft
import androidx.compose.ui.test.swipeRight
import androidx.compose.ui.test.swipeUp
import androidx.fragment.app.FragmentActivity
import dev.hsbrysk.denrei.ui.DenreiTheme
import dev.hsbrysk.denrei.ui.ImageViewer
import dev.hsbrysk.denrei.ui.ViewedImage
import java.io.ByteArrayOutputStream
import kotlinx.coroutines.awaitCancellation
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/** What a finger does to images on the whole screen. */
@RunWith(ScreensRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(application = Application::class, sdk = [35], qualifiers = "w411dp-h891dp-hdpi")
class ImageViewerTest {
    @get:Rule
    val compose = createEmptyComposeRule()

    private var closed = 0
    private lateinit var png: ByteArray
    private val screen = Robolectric.buildActivity(FragmentActivity::class.java)

    @Before
    fun open() {
        useStrings()
        png = ByteArrayOutputStream().also {
            Bitmap.createBitmap(300, 400, Bitmap.Config.ARGB_8888).compress(Bitmap.CompressFormat.PNG, 100, it)
        }.toByteArray()
        val images = listOf("a", "b", "c").map { ViewedImage(it, it) { png } }
        screen.setup().get().setContent { DenreiTheme { ImageViewer(images, 1) { closed += 1 } } }
        compose.waitUntil(10_000) { runCatching { image("b").assertIsDisplayed() }.isSuccess }
    }

    @After
    fun close() {
        screen.close()
    }

    /** On the screen, not on the image, which moves. */
    private val finger get() = compose.onNode(isRoot() and hasAnyDescendant(hasContentDescription("Close")))

    private fun image(name: String) = compose.onNodeWithContentDescription(name)

    private fun shows(name: String, count: String) {
        compose.waitForIdle()
        compose.waitUntil(10_000) { runCatching { image(name).assertIsDisplayed() }.isSuccess }
        compose.onNodeWithText(count).assertIsDisplayed()
    }

    @Test
    fun aSwipeToTheSideGoesToTheNextImage() {
        shows("b", "2 / 3")
        finger.performTouchInput { swipeLeft() }
        shows("c", "3 / 3")
        finger.performTouchInput { swipeRight() }
        shows("b", "2 / 3")
        assertEquals(0, closed)
    }

    @Test
    fun aSwipeDownCloses() {
        finger.performTouchInput { swipeUp() }
        compose.waitForIdle()
        // Too short, and slow: it goes back.
        finger.performTouchInput { swipe(center, center + Offset(0f, 100f), 1_000) }
        shows("b", "2 / 3")
        assertEquals(0, closed)
        finger.performTouchInput { swipeDown() }
        compose.waitForIdle()
        assertEquals(1, closed)
    }

    @Test
    fun zoomedInASwipeMovesTheImage() {
        finger.performTouchInput { doubleClick() }
        compose.waitForIdle()
        finger.performTouchInput { swipe(center, center + Offset(0f, 200f), 100) }
        finger.performTouchInput { swipe(center, center - Offset(20f, 0f), 100) }
        shows("b", "2 / 3")
        assertEquals(0, closed)
        // At its edge, on to the next.
        repeat(4) { finger.performTouchInput { swipe(center, center - Offset(width / 3f, 0f), 100) } }
        finger.performTouchInput { swipe(center, center - Offset(width / 3f, 0f), 60) }
        shows("c", "3 / 3")
    }

    @Test
    fun aVideoIsFetchedWhenItIsShownAndClosesLikeAnImage() {
        var fetched = 0
        val images = listOf(
            ViewedImage("a", "a") { png },
            ViewedImage("v", "v", video = { _ -> fetched += 1; awaitCancellation() }) { error("not as an image") },
        )
        screen.get().setContent { DenreiTheme { ImageViewer(images, 0) { closed += 1 } } }
        shows("a", "1 / 2")
        assertEquals(0, fetched)
        finger.performTouchInput { swipeLeft() }
        shows("v", "2 / 2")
        compose.waitUntil(10_000) { fetched == 1 }
        finger.performTouchInput { swipeDown() }
        compose.waitUntil(10_000) { closed == 1 }
    }
}
