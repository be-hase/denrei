package dev.hsbrysk.denrei.ui

import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.snapshots.Snapshot
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.dp

/** Whether the end of [list] is followed. */
class Follower(private val list: LazyListState, private val near: Int, internal var shown: Any?, internal var own: Any?) {
    internal val atEnd get() = list.firstVisibleItemIndex == 0 && list.firstVisibleItemScrollOffset <= near

    /** A list made again, as the screen turned, may be further up. */
    var follows by mutableStateOf(Snapshot.withoutReadObservation { atEnd })
        internal set
    internal var returning = false

    /** Goes to the end, followed from now on unless the reader stops it on the way. */
    suspend fun toEnd() {
        returning = true
        follows = true
        try {
            list.animateScrollToItem(0)
        } finally {
            returning = false
            follows = atEnd
        }
    }
}

/**
 * Keeps the end of [list], which is laid out from its end, in view as what it [shown]s changes,
 * while the reader is near it. Scrolled up to read what came before, it stays where it is until
 * they come back, or did something here themselves ([own] changed).
 */
@Composable
fun rememberFollower(list: LazyListState, shown: Any?, own: Any?): Follower {
    val near = with(LocalDensity.current) { 80.dp.roundToPx() }
    val follower = remember(list) { Follower(list, near, shown, own) }
    LaunchedEffect(list) {
        snapshotFlow { list.isScrollInProgress to follower.atEnd }
            .collect { (moving, atEnd) ->
                if (atEnd) follower.follows = true else if (moving && !follower.returning) follower.follows = false
            }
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
    return follower
}
