package dev.hsbrysk.denrei

import android.app.Activity
import android.app.Application
import android.view.MotionEvent
import android.view.MotionEvent.ACTION_CANCEL
import android.view.MotionEvent.ACTION_DOWN
import android.view.MotionEvent.ACTION_MOVE
import android.view.MotionEvent.ACTION_UP
import android.view.MotionEvent.FLAG_WINDOW_IS_OBSCURED
import android.view.MotionEvent.FLAG_WINDOW_IS_PARTIALLY_OBSCURED
import android.view.Window
import androidx.compose.ui.geometry.Rect
import dev.hsbrysk.denrei.ui.DropsCoveredTouches
import dev.hsbrysk.denrei.ui.Uncovered
import org.junit.Assert.assertEquals
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

/** What keeps another app's window over an approval from getting it answered, before Android 12. */
@RunWith(RobolectricTestRunner::class)
@Config(application = Application::class)
class OverlaysTest {
    private val came = mutableListOf<Int>()
    private val uncovered = Uncovered().apply { bounds = Rect(0f, 100f, 200f, 200f) }
    private val window = Robolectric.buildActivity(Activity::class.java).get().let { activity ->
        object : Window.Callback by activity {
            override fun dispatchTouchEvent(event: MotionEvent): Boolean = came.add(event.actionMasked)
        }
    }
    private val drops = DropsCoveredTouches(window, uncovered)

    private fun touch(action: Int, y: Float, flags: Int = 0) {
        val at = arrayOf(MotionEvent.PointerCoords().apply { x = 50f; this.y = y })
        val finger = arrayOf(MotionEvent.PointerProperties().apply { id = 0 })
        val event = MotionEvent.obtain(0, 0, action, 1, finger, at, 0, 0, 1f, 1f, 0, 0, 0, flags)
        drops.dispatchTouchEvent(event)
        event.recycle()
    }

    private fun tap(y: Float, flags: Int = 0): List<Int> {
        came.clear()
        touch(ACTION_DOWN, y, flags)
        touch(ACTION_UP, y, flags)
        return came.toList()
    }

    @Test
    fun `a tap through another app's window doesn't reach the approval`() {
        val whole = listOf(ACTION_DOWN, ACTION_UP)
        assertEquals(whole, tap(150f))
        for (flag in listOf(FLAG_WINDOW_IS_OBSCURED, FLAG_WINDOW_IS_PARTIALLY_OBSCURED)) {
            assertEquals(emptyList<Int>(), tap(150f, flag))
            assertEquals(true, uncovered.covered)
            // The rest of the screen stays in use.
            assertEquals(whole, tap(50f, flag))
            assertEquals(whole, tap(150f))
            assertEquals(false, uncovered.covered)
        }
    }

    @Test
    fun `a window that comes over it while the finger is down ends the tap`() {
        touch(ACTION_DOWN, 150f)
        touch(ACTION_MOVE, 150f, FLAG_WINDOW_IS_PARTIALLY_OBSCURED)
        touch(ACTION_UP, 150f)
        assertEquals(listOf(ACTION_DOWN, ACTION_CANCEL), came)
        drops.on = false
        assertEquals(listOf(ACTION_DOWN, ACTION_UP), tap(150f, FLAG_WINDOW_IS_OBSCURED))
    }
}
