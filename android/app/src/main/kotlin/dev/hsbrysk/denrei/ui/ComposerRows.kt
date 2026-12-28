package dev.hsbrysk.denrei.ui

import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsFocusedAsState
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.layout.Placeable
import androidx.compose.ui.layout.layoutId
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalWindowInfo

/** What a composer's box has at its end. MIDDLE has the room between the buttons. */
enum class Part { FIELD, LEAD, MIDDLE, MIC, ACTION }

fun Modifier.part(part: Part) = layoutId(part)

/**
 * The field, and the buttons in a row under it; or all of them in one line while there is nothing to
 * write. They are the same ones either way, so the field keeps the keyboard and a held mic is seen to
 * be let go of while the box changes.
 */
@Composable
fun ComposerRows(oneLine: Boolean, content: @Composable () -> Unit) = Layout(content) { measurables, constraints ->
    val width = constraints.maxWidth
    val free = constraints.copy(minWidth = 0, minHeight = 0)
    fun of(part: Part) = measurables.filter { it.layoutId == part }
    val lead = of(Part.LEAD).map { it.measure(free) }
    val trail = (of(Part.MIC) + of(Part.ACTION)).map { it.measure(free) }
    val left = (width - (lead + trail).sumOf { it.width }).coerceAtLeast(0)
    val between = of(if (oneLine) Part.FIELD else Part.MIDDLE).map { it.measure(free.copy(minWidth = left, maxWidth = left)) }
    val above = if (oneLine) emptyList() else of(Part.FIELD).map { it.measure(free.copy(minWidth = width)) }
    val top = above.sumOf { it.height }
    val high = (lead + between + trail).maxOfOrNull { it.height } ?: 0
    layout(width, top + high) {
        above.forEach { it.placeRelative(0, 0) }
        var x = 0
        fun place(it: Placeable) {
            it.placeRelative(x, top + Alignment.CenterVertically.align(it.height, high))
            x += it.width
        }
        lead.forEach(::place)
        between.forEach(::place)
        x = width - trail.sumOf { it.width }
        trail.forEach(::place)
    }
}

/** Whether the field is being written in: it has the focus, which it gives up when its keyboard is put away. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun MutableInteractionSource.writes(): Boolean {
    val focused by collectIsFocusedAsState()
    val focus = LocalFocusManager.current
    val keyboard = WindowInsets.isImeVisible
    val front = LocalWindowInfo.current.isWindowFocused
    var had by remember { mutableStateOf(false) }
    LaunchedEffect(keyboard, front) {
        // Under a sheet the keyboard goes too, and comes back with the page.
        if (front && had && !keyboard) focus.clearFocus()
        had = front && keyboard
    }
    return focused
}
