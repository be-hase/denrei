package dev.hsbrysk.denrei.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import dev.hsbrysk.denrei.model.MacUsage
import dev.hsbrysk.denrei.model.UsageHistory
import dev.hsbrysk.denrei.tr

/**
 * How much of a Mac is in use, on its page (docs/spec/07-ios-app.md#macs): the CPU and the memory
 * over the last two minutes, and how full the disk and the battery are.
 */
@Composable
fun UsageGroup(usage: UsageHistory) {
    val now = usage.latest ?: return
    SectionTitle(tr("Usage"))
    Group {
        UsageRow(tr("CPU"), now.cpu) { UsageGraph(usage.cpu) }
        Line()
        UsageRow(tr("Memory"), now.memory, now.memoryOf) { UsageGraph(usage.memory) }
        now.disk?.let { disk ->
            Line()
            UsageRow(tr("Disk"), disk.percent, tr("%@ free", disk.free)) { UsageBar(disk.percent, disk.room) }
        }
        now.battery?.let { battery ->
            Line()
            val power = when (battery.power) {
                MacUsage.Power.CHARGING -> tr("Charging")
                MacUsage.Power.PLUGGED_IN -> tr("Plugged in")
                MacUsage.Power.BATTERY -> null
            }
            UsageRow(tr("Battery"), battery.percent, power) { UsageBar(battery.percent, battery.room) }
        }
    }
}

@Composable
private fun UsageRow(title: String, percent: Int?, detail: String? = null, drawing: @Composable () -> Unit) {
    Column(Modifier.fillMaxWidth().padding(16.dp).semantics(mergeDescendants = true) {}, Arrangement.spacedBy(12.dp)) {
        @Composable
        fun Values() = Row(Modifier, Arrangement.spacedBy(8.dp)) {
            detail?.let { Quiet(it, Modifier.alignByBaseline()) }
            Text(percent?.let { "$it%" } ?: "–", Modifier.alignByBaseline(), style = MaterialTheme.typography.titleMedium)
        }
        // Large texts don't fit side by side.
        if (LocalDensity.current.fontScale > 1.3f) {
            Column {
                Text(title)
                Values()
            }
        } else {
            Row {
                Text(title, Modifier.weight(1f).alignByBaseline())
                Row(Modifier.alignByBaseline()) { Values() }
            }
        }
        drawing()
    }
}

/** How full a disk or a battery is. */
@Composable
private fun UsageBar(percent: Int, room: MacUsage.Room) {
    Box(Modifier.fillMaxWidth().height(8.dp).clip(CircleShape).background(MaterialTheme.colorScheme.surfaceContainerHighest)) {
        val color = when (room) {
            MacUsage.Room.ENOUGH -> MaterialTheme.colorScheme.primary
            MacUsage.Room.LOW -> signals.attention
            MacUsage.Room.VERY_LOW -> signals.red
        }
        Box(Modifier.fillMaxWidth(percent / 100f).fillMaxHeight().background(color, CircleShape))
    }
}

/** Percentages over the last two minutes, the latest at the right edge. */
@Composable
private fun UsageGraph(points: List<UsageHistory.Point>) {
    val (color, grid) = MaterialTheme.colorScheme.primary to MaterialTheme.colorScheme.outlineVariant
    Canvas(Modifier.fillMaxWidth().height(48.dp).clipToBounds()) {
        // The lines of 0, 50 and 100 %.
        val thin = 1.dp.toPx()
        val (top, bottom) = thin / 2 to size.height - thin / 2
        for (y in listOf(top, (top + bottom) / 2, bottom)) drawLine(grid, Offset(0f, y), Offset(size.width, y), thin)
        val last = points.lastOrNull() ?: return@Canvas
        val places = points.map {
            Offset(size.width * (1 - (last.at - it.at).toFloat() / UsageHistory.SPAN), bottom - (bottom - top) * it.percent / 100)
        }
        fun through(path: Path) = path.apply {
            moveTo(places[0].x, places[0].y)
            for (place in places.drop(1)) lineTo(place.x, place.y)
        }
        val area = through(Path()).apply {
            lineTo(places.last().x, bottom)
            lineTo(places[0].x, bottom)
            close()
        }
        drawPath(area, Brush.verticalGradient(listOf(color.copy(alpha = 0.35f), color.copy(alpha = 0.04f))))
        drawPath(through(Path()), color, style = Stroke(2.dp.toPx(), cap = StrokeCap.Round, join = StrokeJoin.Round))
    }
}
