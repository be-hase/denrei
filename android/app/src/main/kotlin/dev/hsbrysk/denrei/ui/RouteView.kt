package dev.hsbrysk.denrei.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.outlined.Computer
import androidx.compose.material.icons.outlined.Smartphone
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.layout
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.text.style.LineBreak
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import dev.hsbrysk.denrei.model.Route
import dev.hsbrysk.denrei.tr

private class Stop(val id: String, val name: String, val icon: ImageVector)

/**
 * The way from this device to the Mac named [mac], drawn (docs/spec/07-ios-app.md#macs): what it goes over, and
 * through which Mac. A failed one has a cross where it failed, if that is known.
 */
@Composable
fun RouteView(route: Route, mac: String, modifier: Modifier = Modifier) {
    val stops = listOfNotNull(
        Stop("device", tr("This iPhone"), Icons.Outlined.Smartphone), route.hub?.let { Stop("hub", it, Icons.Outlined.Computer) },
        Stop("mac", mac, Icons.Outlined.Computer),
    )
    // The part of the way before a stop.
    fun leg(stop: Stop) = if (stop.id == "mac" && route.hub != null) "onward" else "way"
    fun name(leg: String) = when (if (leg == "onward") "local" else route.over) {
        "local" -> tr("Local Network")
        "internet" -> tr("Internet")
        else -> null
    }
    fun breaks(leg: String) = route.broke == leg || leg == "way" && route.broke == "start"
    val spoken = stops.flatMap { stop ->
        val leg = leg(stop).takeIf { stop.id != "device" }
        listOfNotNull(
            tr("Failed here").takeIf { leg == "way" && route.broke == "start" }, leg?.let(::name),
            tr("Failed here").takeIf { leg != null && route.broke == leg },
            stop.name, tr("Failed here").takeIf { route.broke == stop.id },
        )
    }.joinToString(", ")
    val said = modifier.fillMaxWidth().clearAndSetSemantics { contentDescription = spoken }
    BoxWithConstraints(said) {
        // Names don't fit beside each other in large text, nor two lines between three of them on a narrow screen.
        val scale = LocalDensity.current.fontScale
        if (scale >= 1.5f || route.hub != null && (scale >= 1.2f || maxWidth < 280.dp)) {
            Column(Modifier, Arrangement.spacedBy(4.dp)) {
                for (stop in stops) {
                    if (stop.id != "device") {
                        Row(Modifier, Arrangement.spacedBy(12.dp), Alignment.CenterVertically) {
                            Leg(route, leg(stop), breaks(leg(stop)), true, Modifier.size(ICON, 40.dp))
                            Quiet(name(leg(stop)).orEmpty())
                        }
                    }
                    Row(Modifier, Arrangement.spacedBy(12.dp), Alignment.CenterVertically) {
                        StopIcon(route, stop)
                        Text(stop.name, style = MaterialTheme.typography.bodyMedium)
                    }
                }
            }
        } else {
            val (icon, line) = with(LocalDensity.current) { ICON.roundToPx() to LINE.roundToPx() }
            Row(Modifier.fillMaxWidth()) {
                for (stop in stops) {
                    if (stop.id != "device") {
                        val leg = leg(stop)
                        // The line meets the icons' middle.
                        Column(Modifier.weight(1f).alignBy { it.measuredHeight - line / 2 }, horizontalAlignment = Alignment.CenterHorizontally) {
                            name(leg)?.let { Small(it.replace(NETWORK, NETWORK.toList().joinToString("\u2060")), Modifier.wider(16.dp)) }
                            Leg(route, leg, breaks(leg), false, Modifier.fillMaxWidth().height(LINE))
                        }
                    }
                    Column(Modifier.width(76.dp).alignBy { icon / 2 }, Arrangement.spacedBy(4.dp), Alignment.CenterHorizontally) {
                        StopIcon(route, stop)
                        Small(stop.name)
                    }
                }
            }
        }
    }
}

private val ICON = 32.dp
private val LINE = 24.dp

/** Kept in one piece in "ローカルネットワーク", which takes two lines beside a hub. */
private const val NETWORK = "ネットワーク"

/** Up to [by] wider at each side than there is room for: over the part of the icons' columns that is empty. */
private fun Modifier.wider(by: Dp) = layout { text, room ->
    val placed = text.measure(room.copy(minWidth = 0, maxWidth = room.maxWidth + 2 * by.roundToPx()))
    val width = placed.width.coerceAtMost(room.maxWidth)
    layout(width, placed.height) { placed.place((width - placed.width) / 2, 0) }
}

@Composable
private fun Small(text: String, modifier: Modifier = Modifier) = Text(
    text, modifier, color = MaterialTheme.colorScheme.onSurfaceVariant, textAlign = TextAlign.Center, maxLines = 2, overflow = Ellipsis,
    style = MaterialTheme.typography.labelSmall.copy(lineBreak = LineBreak.Heading),
)

/** The Mac in the primary color when it is reached, and grey what wasn't. */
@Composable
private fun StopIcon(route: Route, stop: Stop) = Box {
    val reached = route.live || stop.id == "device" || stop.id == "hub" && route.broke == "onward"
    val color = when {
        !reached -> MaterialTheme.colorScheme.outline
        stop.id == "mac" -> MaterialTheme.colorScheme.primary
        else -> MaterialTheme.colorScheme.onSurface
    }
    Icon(stop.icon, null, Modifier.size(ICON), color)
    if (route.broke == stop.id) Cross(Modifier.align(Alignment.TopEnd).offset(8.dp, (-4).dp))
}

/** A part of the way: a green line where it is there, and a grey broken one where it isn't. */
@Composable
private fun Leg(route: Route, leg: String, breaks: Boolean, down: Boolean, modifier: Modifier) {
    // Up to the hub, the way was there when it failed only from there on.
    val works = route.live || leg == "way" && route.broke == "onward"
    val color = if (works) signals.green else MaterialTheme.colorScheme.outline
    Box(modifier, if (route.broke != "start") Alignment.Center else if (down) Alignment.TopCenter else Alignment.CenterStart) {
        Canvas(Modifier.matchParentSize()) {
            val (from, to) = if (down) Offset(center.x, 0f) to Offset(center.x, size.height) else Offset(0f, center.y) to Offset(size.width, center.y)
            drawLine(
                color, from, to, 2.5.dp.toPx(), if (works) StrokeCap.Round else StrokeCap.Butt,
                if (works) null else PathEffect.dashPathEffect(floatArrayOf(5.dp.toPx(), 4.dp.toPx())),
            )
        }
        if (breaks) Cross()
    }
}

@Composable
private fun Cross(modifier: Modifier = Modifier) =
    Icon(Icons.Default.Close, null, modifier.size(18.dp).background(signals.red, CircleShape), Color.White)
