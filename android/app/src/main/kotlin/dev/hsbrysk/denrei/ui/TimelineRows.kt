package dev.hsbrysk.denrei.ui

import androidx.compose.animation.animateContentSize
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.HelpOutline
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Error
import androidx.compose.material.icons.filled.ErrorOutline
import androidx.compose.material.icons.filled.OpenInFull
import androidx.compose.material.icons.filled.PanTool
import androidx.compose.material.icons.filled.Terminal
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material.icons.outlined.CheckCircle
import androidx.compose.material.icons.outlined.Image
import androidx.compose.material.icons.outlined.RadioButtonUnchecked
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.layout
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import dev.hsbrysk.denrei.model.Agent
import dev.hsbrysk.denrei.model.Attachment
import dev.hsbrysk.denrei.model.Delivery
import dev.hsbrysk.denrei.model.FailedPrompt
import dev.hsbrysk.denrei.model.Fold
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.Level
import dev.hsbrysk.denrei.model.NextStep
import dev.hsbrysk.denrei.model.PromptCommand
import dev.hsbrysk.denrei.model.TimelineEntry
import dev.hsbrysk.denrei.model.TimelineItem
import dev.hsbrysk.denrei.model.UnifiedDiff
import dev.hsbrysk.denrei.model.pretty
import dev.hsbrysk.denrei.model.str
import dev.hsbrysk.denrei.tr
import kotlinx.serialization.json.JsonObject

// The rows of a session's timeline (docs/spec/07-ios-app.md#session).

/** What a row says of itself but for an instruction, which the session knows more of. */
@Composable
fun TimelineRow(item: TimelineItem, host: HostConnection) {
    when (val kind = item.kind) {
        is TimelineItem.User -> UserBubble(kind.text, kind.fromDevice, null, host, kind.attachments)
        is TimelineItem.Assistant -> Column(Modifier.fillMaxWidth(), Arrangement.spacedBy(12.dp)) {
            Markdown(kind.markdown)
            item.files?.let { FileCards(it, host) }
        }
        is TimelineItem.Notice -> NoticeRow(kind, 1)
        is TimelineItem.Output -> if (kind.format == "diff") DiffOutput(kind) else OutputCard(kind)
        // Laid out in a group.
        is TimelineItem.Tool -> {}
    }
}

/** A small grey line. Colour only on the mark of a warning or an error. */
@Composable
fun NoticeRow(notice: TimelineItem.Notice, times: Int) =
    Row(Modifier.fillMaxWidth(), Arrangement.spacedBy(4.dp, Alignment.CenterHorizontally)) {
        when (notice.level) {
            Level.ERROR -> Icon(Icons.Default.Error, tr("Error"), Modifier.size(16.dp), signals.bad)
            Level.WARN -> Icon(Icons.Default.Warning, tr("Warning"), Modifier.size(16.dp), signals.warning)
        }
        Text(
            if (times > 1) tr("%@ (%lld times)", notice.text, times) else notice.text,
            Modifier.weight(1f, false), MaterialTheme.colorScheme.onSurfaceVariant, textAlign = TextAlign.Center,
            style = MaterialTheme.typography.bodySmall,
        )
    }

/** A notice that can be acted on: what happened, what to do, and the command to copy. */
@Composable
fun NoticeCard(step: NextStep, full: String) {
    val context = LocalContext.current
    var details by rememberSaveable { mutableStateOf(false) }
    var copied by remember { mutableStateOf(false) }
    Surface(Modifier.fillMaxWidth(), RoundedCornerShape(12.dp), MaterialTheme.colorScheme.surfaceContainerLow) {
        Column(Modifier.padding(12.dp), Arrangement.spacedBy(6.dp)) {
            Row(Modifier, Arrangement.spacedBy(8.dp)) {
                Icon(Icons.Default.Warning, null, Modifier.size(20.dp), signals.warning)
                Text(step.title, style = MaterialTheme.typography.titleSmall)
            }
            Quiet(step.next)
            Row(Modifier, Arrangement.spacedBy(8.dp), Alignment.CenterVertically) {
                step.hint?.let { hint ->
                    LinedButton({
                        context.copyText(hint)
                        copied = true
                    }, Modifier.semantics { stateDescription = hint }) { Text(if (copied) tr("Copied") else tr("Copy Command")) }
                }
                SmallButton(if (details) tr("Hide Details") else tr("Details")) { details = !details }
            }
            if (details) SelectionContainer { Quiet(full) }
        }
    }
}

// Instructions

@Composable
fun UserBubble(
    text: String,
    fromDevice: Boolean,
    delivery: Delivery?,
    host: HostConnection,
    attachments: List<Attachment> = emptyList(),
    /** Images of an instruction on its way, not shown yet. */
    images: Int = 0,
    command: PromptCommand? = null,
    agent: String = Agent.CLAUDE,
    /** Only the latest instruction says that it was delivered. */
    latest: Boolean = true,
    failure: FailedPrompt? = null,
    canCancel: Boolean = false,
    /** It waits in the queue, from which the Mac can take it. */
    cancel: (() -> Unit)? = null,
    canResend: Boolean = false,
    resend: () -> Unit = {},
) = Column(Modifier.fillMaxWidth().padding(start = 40.dp), Arrangement.spacedBy(4.dp), Alignment.End) {
    var why by remember { mutableStateOf(false) }
    if (attachments.isNotEmpty()) Thumbnails(attachments, host)
    val shown = if (command == null) {
        buildAnnotatedString { append(text) }
    } else {
        buildAnnotatedString {
            withStyle(SpanStyle(fontFamily = FontFamily.Monospace, fontWeight = FontWeight.SemiBold)) {
                append((if (agent == Agent.CODEX) "$" else "/") + command.name)
            }
            if (command.args.isNotEmpty()) append(" " + command.args)
        }
    }
    if (shown.isNotEmpty()) {
        Surface(shape = RoundedCornerShape(16.dp), color = signals.bubble) {
            SelectionContainer { Text(shown, Modifier.padding(horizontal = 12.dp, vertical = 9.dp), style = MaterialTheme.typography.bodyLarge) }
        }
    }
    val mark = delivery?.takeIf { latest || it != Delivery.Delivered && it != Delivery.Sent }
    val withImages = images > 0 || (failure?.images ?: 0) > 0
    if (withImages || !fromDevice || mark != null) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Row(Modifier.weight(1f, false).semantics(true) {}, Arrangement.spacedBy(6.dp), Alignment.CenterVertically) {
                if (withImages) {
                    Icon(Icons.Outlined.Image, null, Modifier.size(14.dp), MaterialTheme.colorScheme.onSurfaceVariant)
                    Caption(tr("With images"))
                }
                // Nearly all come from a device: only the others say where from.
                if (!fromDevice) Caption("Mac")
                if (mark != null) {
                    val times = failure?.count ?: 1
                    if (mark == Delivery.Unconfirmed) Icon(Icons.Default.ErrorOutline, null, Modifier.size(14.dp), signals.warning)
                    Caption(
                        if (times > 1) tr("Not delivered · %lld times", times) else mark.text,
                        when (mark) {
                            Delivery.Unconfirmed -> MaterialTheme.colorScheme.onSurface
                            Delivery.NotDelivered -> signals.bad
                            else -> MaterialTheme.colorScheme.onSurfaceVariant
                        },
                    )
                }
            }
            if (cancel != null) SmallButton(tr("Cancel"), canCancel, onClick = cancel)
        }
    }
    if (failure != null) {
        Row {
            if (failure.reason != null) SmallButton(tr("Why")) { why = true }
            // Its images aren't kept here: those are added again in the composer.
            if (failure.resendable) SmallButton(tr("Send Again"), canResend, onClick = resend)
        }
        failure.reason?.takeIf { why }?.let { Told(tr("Not delivered"), it) { why = false } }
    }
}

@Composable
private fun Caption(text: String, color: Color = MaterialTheme.colorScheme.onSurfaceVariant) =
    Text(text, color = color, style = MaterialTheme.typography.labelSmall)

// Tools

/**
 * Which tool calls show their details, and the one whose diff is on the whole screen, by id: kept for the screen,
 * not by each row, because a row is made anew as the calls before it fold.
 */
class OpenTools(rows: List<String> = emptyList(), full: String? = null) {
    var rows by mutableStateOf(rows.toSet())
    var full by mutableStateOf(full)
}

private val LocalOpenTools = compositionLocalOf<OpenTools> { error("no tools") }

@Composable
fun rememberOpenTools(vararg of: Any?): OpenTools =
    rememberSaveable(*of, saver = listSaver({ listOf(it.full) + it.rows }, { OpenTools(it.drop(1).filterNotNull(), it.first()) })) { OpenTools() }

/** The tool calls in [content], a whole screen's, open as [tools] says. [items] has them all. */
@Composable
fun OpensTools(tools: OpenTools, cwd: String, items: () -> List<TimelineItem>, content: @Composable () -> Unit) {
    CompositionLocalProvider(LocalOpenTools provides tools, content)
    val tool = tools.full?.let { id -> items().find { it.id == id }?.kind } as? TimelineItem.Tool
    if (tool?.diff != null) DiffSheet(tool.about(cwd), tool.diff, tool.diffDetail) { tools.full = null }
}

/** Tool calls next to each other: one box, a line between them. */
@Composable
fun ToolGroup(items: List<TimelineItem>, cwd: String, host: HostConnection) = Outlined {
    items.forEachIndexed { n, item ->
        if (n > 0) HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
        (item.kind as? TimelineItem.Tool)?.let { androidx.compose.runtime.key(item.id) { ToolRow(item.id, it, cwd, host) } }
    }
}

@Composable
private fun Turning(open: Boolean) = Icon(
    Icons.AutoMirrored.Default.KeyboardArrowRight, null, Modifier.size(18.dp).rotate(if (open) 90f else 0f),
    MaterialTheme.colorScheme.outline,
)

/** What it is about, and the whole command when it runs one, for a screen reader. */
private fun spoken(tool: TimelineItem.Tool): String {
    val command = (tool.input as? JsonObject)?.str("command")?.takeIf { it.isNotEmpty() }
    val about = tool.about.takeIf { it.isNotEmpty() && command?.startsWith(it.removeSuffix("…")) != true }
    return listOfNotNull(about, command).joinToString(", ").let { if (it.isEmpty()) tool.name else "${tool.name}: $it" }
}

@Composable
private fun ToolRow(id: String, tool: TimelineItem.Tool, cwd: String, host: HostConnection) {
    val tools = LocalOpenTools.current
    val open = id in tools.rows
    val about = tool.about(cwd)
    val changed = tool.changed
    val state = when {
        tool.running -> tr("Running")
        tool.untold -> tr("Ended")
        tool.ok == true -> tr("Done")
        else -> tr("Failed")
    }
    val name = spoken(tool)
    Column(Modifier.fillMaxWidth().animateContentSize()) {
        Row(
            Modifier.fillMaxWidth().clickable { tools.rows = if (open) tools.rows - id else tools.rows + id }.semantics(true) {
                contentDescription = name
                stateDescription = state
            }.heightIn(min = 44.dp).padding(horizontal = 10.dp, vertical = 8.dp),
            Arrangement.spacedBy(8.dp), Alignment.CenterVertically,
        ) {
            Box(Modifier.size(18.dp), Alignment.Center) { ToolState(tool) }
            Row(Modifier.weight(1f), Arrangement.spacedBy(6.dp)) {
                val style = MaterialTheme.typography.bodyMedium
                Text(tool.name, fontWeight = FontWeight.SemiBold, maxLines = if (open) Int.MAX_VALUE else 1, style = style)
                Text(
                    about, Modifier.weight(1f), MaterialTheme.colorScheme.onSurfaceVariant, maxLines = if (open) Int.MAX_VALUE else 1,
                    // Both ends of a path say something.
                    overflow = TextOverflow.MiddleEllipsis, style = style,
                )
            }
            changed?.let { DiffCounts(it.first, it.second) }
            Turning(open)
        }
        tool.image?.let { Box(Modifier.padding(start = 10.dp, end = 10.dp, bottom = 10.dp)) { Thumbnails(listOf(it), host) } }
        if (open) {
            Column(Modifier.padding(start = 10.dp, end = 10.dp, bottom = 10.dp), Arrangement.spacedBy(8.dp)) {
                if (tool.diff != null) {
                    DiffView(tool.diff, tool.diffDetail)
                    FullScreenButton(Modifier.align(Alignment.End)) { tools.full = id }
                } else {
                    CodeBlock(tr("Input"), tool.input.pretty)
                }
                if (!tool.excerpt.isNullOrEmpty()) CodeBlock(tr("Output"), tool.excerpt)
            }
        }
    }
}

@Composable
private fun FullScreenButton(modifier: Modifier = Modifier, onClick: () -> Unit) = IconButton(onClick, modifier) {
    Icon(Icons.Default.OpenInFull, tr("Full Screen"), Modifier.size(18.dp), MaterialTheme.colorScheme.primary)
}

@Composable
private fun ToolState(tool: TimelineItem.Tool) {
    val quiet = MaterialTheme.colorScheme.onSurfaceVariant
    when {
        tool.running -> Spinner(14.dp)
        tool.untold -> Icon(Icons.Outlined.RadioButtonUnchecked, null, tint = quiet)
        tool.ok == true -> Icon(Icons.Outlined.CheckCircle, null, tint = quiet)
        tool.denied -> Icon(Icons.Default.PanTool, null, tint = signals.warning)
        else -> Icon(Icons.Default.ErrorOutline, null, tint = signals.bad)
    }
}

/** "5 tools · 1 file edited · 1 failed". */
private fun said(fold: Fold): String = listOfNotNull(
    tr("%lld tools", fold.tools),
    if (fold.files == 1) tr("1 file edited") else if (fold.files > 1) tr("%lld files edited", fold.files) else null,
    if (fold.failed > 0) tr("%lld failed", fold.failed) else null,
    if (fold.denied > 0) tr("%lld denied", fold.denied) else null,
).joinToString(" · ")

/** Tool calls in one line: a turn's that has ended, or finished ones next to each other. */
@Composable
fun FoldedTools(fold: Fold, cwd: String, host: HostConnection, open: Boolean, onToggle: () -> Unit) =
    Column(Modifier.fillMaxWidth(), Arrangement.spacedBy(12.dp)) {
        Outlined {
            Row(
                Modifier.fillMaxWidth().clickable(onClick = onToggle).heightIn(min = 44.dp).padding(horizontal = 10.dp, vertical = 8.dp),
                Arrangement.spacedBy(8.dp), Alignment.CenterVertically,
            ) {
                val quiet = MaterialTheme.colorScheme.onSurfaceVariant
                val size = Modifier.size(18.dp)
                when {
                    fold.failed > 0 -> Icon(Icons.Default.ErrorOutline, null, size, signals.bad)
                    fold.denied > 0 -> Icon(Icons.Default.PanTool, null, size, signals.warning)
                    else -> Icon(Icons.Outlined.CheckCircle, null, size, quiet)
                }
                Text(said(fold), Modifier.weight(1f), quiet, style = MaterialTheme.typography.bodyMedium)
                if (fold.files > 0) DiffCounts(fold.added, fold.removed)
                Turning(open)
            }
        }
        if (open) {
            for (entry in fold.entries) {
                when (entry) {
                    is TimelineEntry.Tools -> ToolGroup(entry.items, cwd, host)
                    is TimelineEntry.Notice -> NoticeRow(entry.item.kind as TimelineItem.Notice, entry.times)
                    is TimelineEntry.Item -> TimelineRow(entry.item, host)
                    is TimelineEntry.Folded -> {}
                }
            }
        }
    }

// What a command said

private val shut = 220.dp

/** A command's Markdown, cut to a few lines until opened. */
@Composable
private fun OutputCard(output: TimelineItem.Output) = Outlined {
    var open by rememberSaveable { mutableStateOf(false) }
    var long by remember { mutableStateOf(false) }
    val most = with(LocalDensity.current) { shut.roundToPx() }
    Column(Modifier.padding(12.dp), Arrangement.spacedBy(8.dp)) {
        Row(Modifier, Arrangement.spacedBy(8.dp)) {
            val icon = if (output.title != null) Icons.AutoMirrored.Default.HelpOutline else Icons.Default.Terminal
            Icon(icon, null, Modifier.size(20.dp), MaterialTheme.colorScheme.onSurfaceVariant)
            Column {
                Text("/" + output.name, style = MaterialTheme.typography.labelLarge.mono)
                output.title?.let { Text(it, style = MaterialTheme.typography.titleSmall) }
            }
        }
        // As tall as it is, or cut where it is much longer than that.
        Box(
            Modifier.clipToBounds().layout { measurable, constraints ->
                val placed = measurable.measure(constraints.copy(minHeight = 0, maxHeight = androidx.compose.ui.unit.Constraints.Infinity))
                long = placed.height > most * 6 / 5
                layout(placed.width, if (long && !open) most else placed.height) { placed.place(0, 0) }
            },
        ) {
            if (output.format == null) {
                Markdown(output.text)
            } else {
                SelectionContainer { Text(output.text, style = MaterialTheme.typography.bodySmall.mono) }
            }
        }
        if (long) SmallButton(if (open) tr("Show less") else tr("Show all")) { open = !open }
    }
}

/** What `/diff` said: each file with its counts and its diff. With more than three, each opens on a tap. */
@Composable
private fun DiffOutput(output: TimelineItem.Output) = Outlined {
    val files = remember(output.text) { UnifiedDiff.files(output.text).map { it to UnifiedDiff.stats(UnifiedDiff.parse(it.diff)) } }
    val folds = files.size > 3
    var open by remember { mutableStateOf(setOf<String>()) }
    var full by remember { mutableStateOf<UnifiedDiff.File?>(null) }
    Column(Modifier.padding(12.dp), Arrangement.spacedBy(10.dp)) {
        Row(Modifier, Arrangement.spacedBy(8.dp), Alignment.CenterVertically) {
            Icon(Icons.Default.Terminal, null, Modifier.size(20.dp), MaterialTheme.colorScheme.onSurfaceVariant)
            Text("/" + output.name, Modifier.weight(1f), style = MaterialTheme.typography.labelLarge.mono)
            Quiet(tr("%lld files", files.size))
            DiffCounts(files.sumOf { it.second.first }, files.sumOf { it.second.second })
        }
        for ((file, counts) in files) {
            val shown = !folds || file.path in open
            Row(
                Modifier.fillMaxWidth()
                    .then(if (folds) Modifier.clickable { open = if (shown) open - file.path else open + file.path } else Modifier)
                    .heightIn(min = 36.dp),
                Arrangement.spacedBy(6.dp), Alignment.CenterVertically,
            ) {
                Text(
                    file.path, Modifier.weight(1f), maxLines = 1, overflow = TextOverflow.StartEllipsis,
                    style = MaterialTheme.typography.bodySmall.mono,
                )
                DiffCounts(counts.first, counts.second)
                if (folds) Turning(shown)
            }
            if (shown) {
                DiffView(file.diff)
                FullScreenButton(Modifier.align(Alignment.End)) { full = file }
            }
        }
    }
    full?.let { DiffSheet(it.path, it.diff, null) { full = null } }
}
