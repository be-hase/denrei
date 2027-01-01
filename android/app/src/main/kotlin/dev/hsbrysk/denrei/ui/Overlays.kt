package dev.hsbrysk.denrei.ui

import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import android.view.MotionEvent
import android.view.Window
import androidx.annotation.RequiresApi
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.window.DialogWindowProvider

/**
 * While it is shown, no other app gets a tap on what it is for by drawing over this one: Android hides
 * such windows (12 or later), or touches that come through one are dropped (docs/spec/10-android-app.md).
 */
class Uncovered {
    /** Where in the window touches are dropped. */
    var bounds = Rect.Zero

    /** The last touch there was dropped. */
    var covered by mutableStateOf(false)
}

@Composable
fun rememberUncovered(): Uncovered {
    val uncovered = remember { Uncovered() }
    val activity = LocalShell.current.activity.window
    val window = (LocalView.current.parent as? DialogWindowProvider)?.window ?: activity
    DisposableEffect(window) {
        val hides = Build.VERSION.SDK_INT >= Build.VERSION_CODES.S &&
            window.context.checkSelfPermission(Manifest.permission.HIDE_OVERLAY_WINDOWS) == PackageManager.PERMISSION_GRANTED
        val undo = if (hides) hidesOverlays(window) else dropsTouches(window, uncovered)
        onDispose(undo)
    }
    return uncovered
}

@RequiresApi(Build.VERSION_CODES.S)
private fun hidesOverlays(window: Window): () -> Unit {
    window.setHideOverlayWindows(true)
    return { window.setHideOverlayWindows(false) }
}

private fun dropsTouches(window: Window, uncovered: Uncovered): () -> Unit {
    val before = window.callback ?: return {}
    val drops = DropsCoveredTouches(before, uncovered)
    window.callback = drops
    return { if (window.callback === drops) window.callback = before else drops.on = false }
}

/** Keeps from [window] the touches within [uncovered] that another app's window is over, or over a part of this one. */
internal class DropsCoveredTouches(private val window: Window.Callback, private val uncovered: Uncovered) : Window.Callback by window {
    var on = true
    private var dropping = false

    override fun dispatchTouchEvent(event: MotionEvent): Boolean {
        if (!on) return window.dispatchTouchEvent(event)
        val starts = event.actionMasked == MotionEvent.ACTION_DOWN
        if (starts) dropping = false
        val within = (0 until event.pointerCount).any { uncovered.bounds.contains(Offset(event.getX(it), event.getY(it))) }
        val covered = event.flags and (MotionEvent.FLAG_WINDOW_IS_OBSCURED or MotionEvent.FLAG_WINDOW_IS_PARTIALLY_OBSCURED) != 0
        if (!dropping && within && covered) {
            dropping = true
            // What began before the window came over it ends without a tap.
            if (!starts) {
                val cancel = MotionEvent.obtain(event).apply { action = MotionEvent.ACTION_CANCEL }
                window.dispatchTouchEvent(cancel)
                cancel.recycle()
            }
        }
        if (within) uncovered.covered = dropping
        return dropping || window.dispatchTouchEvent(event)
    }
}
