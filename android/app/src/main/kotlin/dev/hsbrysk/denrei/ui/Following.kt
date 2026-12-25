package dev.hsbrysk.denrei.ui

import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.remember
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.dp

private class Follower(var follows: Boolean, var shown: Any?, var own: Any?)

/**
 * Keeps the end of [list], which is laid out from its end, in view as what it [shown]s changes,
 * while the reader is near it. Scrolled up to read what came before, it stays where it is until
 * they come back, or did something here themselves ([own] changed).
 */
@Composable
fun Following(list: LazyListState, shown: Any?, own: Any?) {
    val near = with(LocalDensity.current) { 80.dp.roundToPx() }
    val follower = remember(list) { Follower(true, shown, own) }
    LaunchedEffect(list) {
        snapshotFlow { list.isScrollInProgress to (list.firstVisibleItemIndex == 0 && list.firstVisibleItemScrollOffset <= near) }
            .collect { (moving, atEnd) -> if (moving) follower.follows = atEnd }
    }
    // As the change is applied, before it is laid out: a list keeps its rows in place otherwise.
    SideEffect {
        if (shown != follower.shown || own != follower.own) {
            if (own != follower.own) follower.follows = true
            if (follower.follows) list.requestScrollToItem(0)
            follower.shown = shown
            follower.own = own
        }
    }
}
