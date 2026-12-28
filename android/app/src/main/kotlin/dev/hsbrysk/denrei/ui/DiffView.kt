package dev.hsbrysk.denrei.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.WrapText
import androidx.compose.material3.Icon
import androidx.compose.material3.IconToggleButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import dev.hsbrysk.denrei.model.DiffLine
import dev.hsbrysk.denrei.model.MacText
import dev.hsbrysk.denrei.model.UnifiedDiff
import dev.hsbrysk.denrei.tr
import kotlinx.serialization.json.JsonObject

private const val FOLDED = 30

/** A unified diff with line numbers and colours. [whole]: all of it, not folded when long. */
@Composable
fun DiffView(diff: String, detail: JsonObject? = null, wrap: Boolean = false, whole: Boolean = false) {
    val lines = remember(diff, detail) { UnifiedDiff.parse(MacText.diff(diff, detail)) }
    var open by rememberSaveable { mutableStateOf(false) }
    val long = !whole && lines.size > FOLDED
    Column(Modifier.fillMaxWidth().clip(RoundedCornerShape(10.dp)).background(MaterialTheme.colorScheme.surfaceContainerLow)) {
        Column(if (wrap) Modifier else Modifier.horizontalScroll(rememberScrollState()).width(IntrinsicSize.Max)) {
            (if (long && !open) lines.take(FOLDED) else lines).forEach { DiffRow(it, wrap) }
        }
        if (long) SmallButton(if (open) tr("Show less") else tr("Show all %lld lines", lines.size)) { open = !open }
    }
}

@Composable
private fun DiffRow(line: DiffLine, wrap: Boolean) {
    val quiet = MaterialTheme.colorScheme.onSurfaceVariant
    val style = MaterialTheme.typography.bodySmall.mono
    val spoken = when (line.kind) {
        DiffLine.Kind.ADDED -> tr("Added: %@", line.text)
        DiffLine.Kind.REMOVED -> tr("Removed: %@", line.text)
        else -> line.text
    }
    val old = line.old
    val new = line.new
    val numbers = if (old != null && new != null && old != new) {
        tr("Line %lld, before the change %lld", new, old)
    } else {
        (new ?: old)?.let { tr("Line %lld", it) }.orEmpty()
    }
    Row(
        Modifier.fillMaxWidth().background(
            when (line.kind) {
                DiffLine.Kind.ADDED -> signals.addedLine
                DiffLine.Kind.REMOVED -> signals.removedLine
                DiffLine.Kind.HUNK -> signals.hunkLine
                else -> Color.Transparent
            },
        ).padding(vertical = 1.dp).clearAndSetSemantics {
            contentDescription = spoken
            stateDescription = numbers
        },
    ) {
        @Composable
        fun Number(n: Int?) = Text(n?.toString().orEmpty(), Modifier.width(38.dp), quiet, textAlign = TextAlign.End, maxLines = 1, style = style)
        Number(old)
        Number(new)
        Text(
            when (line.kind) {
                DiffLine.Kind.ADDED -> "+"
                DiffLine.Kind.REMOVED -> "−"
                else -> ""
            },
            Modifier.width(22.dp), textAlign = TextAlign.Center, style = style,
        )
        Text(
            line.text, Modifier.padding(end = 10.dp),
            if (line.kind == DiffLine.Kind.HUNK || line.kind == DiffLine.Kind.FILE) quiet else Color.Unspecified, softWrap = wrap, style = style,
        )
    }
}

/** A diff on the whole screen: long lines scroll, or wrap. */
@Composable
fun DiffSheet(title: String, diff: String, detail: JsonObject?, onDismiss: () -> Unit) {
    var wrap by rememberSaveable { mutableStateOf(false) }
    FullSheet(
        title, onDismiss,
        actions = { IconToggleButton(wrap, { wrap = it }) { Icon(Icons.AutoMirrored.Default.WrapText, tr("Wrap Lines")) } },
    ) { padding ->
        Column(Modifier.fillMaxSize().padding(padding).verticalScroll(rememberScrollState()).padding(12.dp)) {
            DiffView(diff, detail, wrap, true)
        }
    }
}

/** "+12 −3", in the diff's colours. */
@Composable
fun DiffCounts(added: Int, removed: Int) {
    val spoken = tr("%lld lines added", added) + ", " + tr("%lld lines removed", removed)
    Row(Modifier.clearAndSetSemantics { contentDescription = spoken }) {
        Text("+$added", Modifier.padding(end = 4.dp), signals.good, maxLines = 1, style = MaterialTheme.typography.bodySmall)
        Text("−$removed", color = signals.bad, maxLines = 1, style = MaterialTheme.typography.bodySmall)
    }
}
