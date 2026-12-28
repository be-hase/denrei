package dev.hsbrysk.denrei.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.CheckBox
import androidx.compose.material.icons.filled.CheckBoxOutlineBlank
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import dev.hsbrysk.denrei.tr
import org.commonmark.ext.gfm.strikethrough.Strikethrough
import org.commonmark.ext.gfm.strikethrough.StrikethroughExtension
import org.commonmark.ext.gfm.tables.TableBlock
import org.commonmark.ext.gfm.tables.TableCell
import org.commonmark.ext.gfm.tables.TableRow
import org.commonmark.ext.gfm.tables.TablesExtension
import org.commonmark.node.BlockQuote
import org.commonmark.node.BulletList
import org.commonmark.node.Code
import org.commonmark.node.Emphasis
import org.commonmark.node.FencedCodeBlock
import org.commonmark.node.HardLineBreak
import org.commonmark.node.Heading
import org.commonmark.node.HtmlBlock
import org.commonmark.node.HtmlInline
import org.commonmark.node.Image
import org.commonmark.node.IndentedCodeBlock
import org.commonmark.node.Link
import org.commonmark.node.ListBlock
import org.commonmark.node.ListItem
import org.commonmark.node.Node
import org.commonmark.node.OrderedList
import org.commonmark.node.Paragraph
import org.commonmark.node.SoftLineBreak
import org.commonmark.node.StrongEmphasis
import org.commonmark.node.ThematicBreak
import org.commonmark.parser.Parser

private val parser: Parser =
    Parser.builder().extensions(listOf(TablesExtension.create(), StrikethroughExtension.create())).build()

private val Node.children get() = generateSequence(firstChild) { it.next }

@Composable
fun Markdown(markdown: String, modifier: Modifier = Modifier) {
    val root = remember(markdown) { parser.parse(markdown) }
    SelectionContainer(modifier) { Blocks(root) }
}

@Composable
private fun Blocks(parent: Node) = Column(Modifier.fillMaxWidth()) {
    parent.children.forEach { Box(Modifier.padding(top = it.previous?.space(it) ?: 0.dp)) { Block(it) } }
}

/** The room between two blocks: what belongs together is closer. */
private fun Node.space(below: Node) = when {
    isTitle -> 8.dp
    below.isTitle -> 26.dp
    this is Paragraph && below is ListBlock -> 10.dp
    else -> blockSpace
}

/** A heading, or a paragraph all in bold, which agents write for one. */
private val Node.isTitle get() = this is Heading || this is Paragraph && firstChild is StrongEmphasis && firstChild === lastChild

/** Between paragraphs, and between the rows of a timeline. A line has some room of its own. */
val blockSpace = 20.dp
private val itemSpace = 8.dp

/** Room between the lines: Japanese text fills its lines from top to bottom. */
private val body: TextStyle @Composable get() = MaterialTheme.typography.bodyLarge.copy(lineHeight = 1.5.em)

@Composable
private fun Block(node: Node) {
    when (node) {
        is Heading -> Text(
            inline(node), Modifier.semantics { heading() }, fontWeight = FontWeight.Bold,
            style = when (node.level) {
                1 -> MaterialTheme.typography.titleLarge
                2 -> MaterialTheme.typography.titleMedium.run { copy(fontSize = fontSize * 1.15f) }
                else -> MaterialTheme.typography.titleMedium
            },
        )
        is Paragraph -> Text(inline(node), style = body)
        is FencedCodeBlock -> CodeBlock(node.info.trim().substringBefore(' ').ifEmpty { null }, node.literal.removeSuffix("\n"), true)
        is IndentedCodeBlock -> CodeBlock(null, node.literal.removeSuffix("\n"))
        is HtmlBlock -> Text(node.literal, style = body)
        is BulletList -> Items(node)
        is OrderedList -> Items(node) { "${(node.markerStartNumber ?: 1) + it}." }
        is BlockQuote -> Row(Modifier.height(IntrinsicSize.Min), Arrangement.spacedBy(10.dp)) {
            Box(Modifier.width(3.dp).fillMaxHeight().background(MaterialTheme.colorScheme.outlineVariant, RoundedCornerShape(2.dp)))
            CompositionLocalProvider(LocalContentColor provides MaterialTheme.colorScheme.onSurfaceVariant) { Blocks(node) }
        }
        is TableBlock -> Table(node)
        is ThematicBreak -> HorizontalDivider()
        else -> Text(inline(node), style = body)
    }
}

private val box = Regex("""^\[([ xX])] """)

/** `number`: what is before each; a bullet without. */
@Composable
private fun Items(list: Node, number: ((Int) -> String)? = null) = Column(Modifier.padding(start = 8.dp), Arrangement.spacedBy(itemSpace)) {
    list.children.filterIsInstance<ListItem>().forEachIndexed { i, item ->
        val first = item.firstChild as? Paragraph
        val text = first?.let { inline(it) }
        val checked = text?.let { box.find(it) }
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            if (checked != null) {
                val done = checked.groupValues[1] != " "
                Icon(
                    if (done) Icons.Default.CheckBox else Icons.Default.CheckBoxOutlineBlank, if (done) tr("Done") else tr("To do"),
                    Modifier.padding(top = 2.dp).size(20.dp), MaterialTheme.colorScheme.onSurfaceVariant,
                )
            } else if (number != null) {
                Text(number(i), color = MaterialTheme.colorScheme.onSurfaceVariant, style = body)
            } else {
                Text("•", fontWeight = FontWeight.Black, style = body)
            }
            Column(Modifier.weight(1f), Arrangement.spacedBy(itemSpace)) {
                if (text != null) Text(if (checked != null) text.subSequence(4, text.length) else text, style = body)
                item.children.drop(if (text != null) 1 else 0).forEach { Block(it) }
            }
        }
    }
}

// Inline

@Composable
private fun inline(node: Node): AnnotatedString {
    val link = MaterialTheme.colorScheme.primary
    val tint = signals.faint
    return remember(node, link, tint) { buildAnnotatedString { node.children.forEach { add(it, link, tint) } } }
}

private fun codeStyle(tint: Color) = SpanStyle(fontFamily = FontFamily.Monospace, fontSize = 0.92.em, background = tint)

private fun AnnotatedString.Builder.add(node: Node, link: Color, tint: Color) {
    fun inside() = node.children.forEach { add(it, link, tint) }
    fun styled(style: SpanStyle, what: () -> Unit) {
        val at = pushStyle(style)
        what()
        pop(at)
    }
    when (node) {
        is org.commonmark.node.Text -> append(node.literal)
        is SoftLineBreak, is HardLineBreak -> append('\n')
        is Code -> styled(codeStyle(tint)) { append(node.literal) }
        is Emphasis -> styled(SpanStyle(fontStyle = FontStyle.Italic), ::inside)
        is StrongEmphasis -> styled(SpanStyle(fontWeight = FontWeight.Bold), ::inside)
        is Strikethrough -> styled(SpanStyle(textDecoration = TextDecoration.LineThrough), ::inside)
        // Agents break the lines of a table's cell with it.
        is HtmlInline -> append(if (node.literal.matches(Regex("<br ?/?>"))) "\n" else node.literal)
        is Link -> {
            val file = fileLine(node.destination)
            if (file != null) {
                // A file on the Mac, which this device can't open: its name.
                styled(codeStyle(tint)) {
                    val from = length
                    inside()
                    if (file.isNotEmpty() && ":$file" !in toAnnotatedString().text.substring(from)) append(":$file")
                }
            } else if (Regex("^(https?|mailto):", RegexOption.IGNORE_CASE).containsMatchIn(node.destination)) {
                val at = pushLink(LinkAnnotation.Url(node.destination, TextLinkStyles(SpanStyle(link, textDecoration = TextDecoration.Underline))))
                inside()
                pop(at)
            } else {
                inside()
            }
        }
        is Image -> inside()
        else -> inside()
    }
}

/** The line [link] names in a file on the Mac, empty for none; null for a link that isn't to a file. */
internal fun fileLine(link: String): String? {
    val path = link.removePrefix("file://").substringBefore('#')
    if (Regex("^[A-Za-z][A-Za-z0-9+.-]*:(?!\\d)").containsMatchIn(path) || path.startsWith("//") || path.isEmpty()) return null
    Regex("^L(\\d+)").find(link.substringAfter('#', ""))?.let { return it.groupValues[1] }
    return path.split(':').getOrNull(1)?.takeIf { it.isNotEmpty() && it.all(Char::isDigit) }.orEmpty()
}

// Code

private const val FOLDED = 30

/** Code, a tool's input or its output, folded when long. [colored]: by its language. */
@Composable
fun CodeBlock(language: String?, code: String, colored: Boolean = false) {
    val context = LocalContext.current
    var open by rememberSaveable { mutableStateOf(false) }
    val lines = remember(code) { code.split("\n") }
    val long = lines.size > FOLDED
    val shown = if (long && !open) lines.take(FOLDED) else lines
    val good = signals.good
    val bad = signals.bad
    val isDiff = colored && language?.lowercase() in setOf("diff", "patch")
    val syntax = if (colored) CodeColors.language(language) else null
    val palette = signals.code
    // Its text shows at once, and gets its colours a moment later. The whole of it is coloured, as a
    // comment or a string may end below the fold.
    var colors by remember(syntax, palette) { mutableStateOf(syntax?.let { CodeColors.known(code, it, palette) }) }
    LaunchedEffect(code, syntax, palette) { if (syntax != null) colors = CodeColors.color(code, syntax, palette) }
    val text = remember(shown, isDiff, colors, good) {
        if (isDiff) return@remember diffColored(shown, good, bad)
        val plain = shown.joinToString("\n")
        val before = colors?.takeIf { code.startsWith(it.text) } ?: return@remember AnnotatedString(plain)
        // While a reply is being written, what was there keeps its colours.
        if (before.length < plain.length) before + AnnotatedString(plain.substring(before.length)) else before.subSequence(0, plain.length)
    }
    Column(Modifier.fillMaxWidth().clip(RoundedCornerShape(10.dp)).background(MaterialTheme.colorScheme.surfaceContainer)) {
        Row(Modifier.fillMaxWidth().padding(start = 12.dp), verticalAlignment = Alignment.CenterVertically) {
            Quiet(language ?: tr("Code"), Modifier.weight(1f))
            IconButton({ context.copyText(code) }) {
                Icon(Icons.Default.ContentCopy, tr("Copy code"), Modifier.size(16.dp), MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }
        SelectionContainer {
            Text(
                text, Modifier.horizontalScroll(rememberScrollState()).padding(start = 12.dp, end = 12.dp, bottom = 12.dp),
                color = MaterialTheme.colorScheme.onSurface, softWrap = false, style = MaterialTheme.typography.bodySmall.mono,
            )
        }
        if (long) SmallButton(if (open) tr("Show less") else tr("Show all %lld lines", lines.size)) { open = !open }
    }
}

private fun diffColored(lines: List<String>, good: Color, bad: Color) = buildAnnotatedString {
    lines.forEachIndexed { n, line ->
        if (n > 0) append('\n')
        // The names of the file before and after aren't lines of it.
        val name = line.startsWith("--- ") && lines.getOrNull(n + 1)?.startsWith("+++ ") == true ||
            line.startsWith("+++ ") && lines.getOrNull(n - 1)?.startsWith("--- ") == true
        val color = if (name) null else if (line.startsWith("+")) good else if (line.startsWith("-")) bad else null
        if (color == null) {
            append(line)
        } else {
            val at = pushStyle(SpanStyle(color))
            append(line)
            pop(at)
        }
    }
}

// Tables

private val gap = 14.dp
private val narrowest = 84.dp
private val widest = 220.dp

@Composable
private fun Table(table: TableBlock) {
    val rows = remember(table) { table.children.flatMap { it.children }.filterIsInstance<TableRow>().toList() }
    val columns = rows.firstOrNull()?.children?.count() ?: return
    // On the screen's width with its cells wrapped; with too many columns for that, scrolled sideways.
    BoxWithConstraints(Modifier.clip(RoundedCornerShape(10.dp)).background(MaterialTheme.colorScheme.surfaceContainerLow)) {
        val inner = maxWidth - 24.dp
        val fits = narrowest * columns + gap * (columns - 1) <= inner
        val modifier = if (fits) Modifier.fillMaxWidth() else Modifier.horizontalScroll(rememberScrollState())
        TableLayout(modifier.padding(horizontal = 12.dp, vertical = 4.dp), columns, if (fits) null else widest) {
            rows.forEachIndexed { n, row ->
                val cells = row.children.filterIsInstance<TableCell>().toList()
                for (column in 0 until columns) {
                    val cell = cells.getOrNull(column)
                    Text(
                        cell?.let { inline(it) } ?: AnnotatedString(""), Modifier.padding(vertical = 9.dp),
                        if (n == 0) MaterialTheme.colorScheme.onSurfaceVariant else Color.Unspecified,
                        fontWeight = if (n == 0) FontWeight.Bold else null,
                        textAlign = when (cell?.alignment) {
                            TableCell.Alignment.CENTER -> TextAlign.Center
                            TableCell.Alignment.RIGHT -> TextAlign.End
                            else -> TextAlign.Start
                        },
                        style = MaterialTheme.typography.bodyMedium,
                    )
                }
            }
            repeat(rows.size - 1) { HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant) }
        }
    }
}

/** The columns' widths in [available]: as wide as they would be, or the wide ones evenly narrower until all fit. */
internal fun columnWidths(ideal: List<Int>, available: Int): List<Int> {
    val widths = ideal.toMutableList()
    var left = available
    // From the narrowest: each gets what it needs, up to an even share of what is left.
    ideal.indices.sortedBy { ideal[it] }.forEachIndexed { n, column ->
        widths[column] = minOf(ideal[column], maxOf(0, left / (ideal.size - n)))
        left -= widths[column]
    }
    return widths
}

/** The cells, left to right, then the lines between the rows. */
@Composable
private fun TableLayout(modifier: Modifier, columns: Int, widest: Dp?, content: @Composable () -> Unit) =
    Layout(content, modifier) { all, constraints ->
        val rows = (all.size + 1) / (columns + 1)
        val cells = all.take(rows * columns)
        val lines = all.drop(rows * columns)
        val between = gap.roundToPx()
        val ideal = (0 until columns).map { c -> (0 until rows).maxOf { cells[it * columns + c].maxIntrinsicWidth(Constraints.Infinity) } }
        val widths = if (widest != null) {
            ideal.map { minOf(it, widest.roundToPx()) }
        } else {
            columnWidths(ideal, constraints.maxWidth - between * (columns - 1))
        }
        val placed = cells.mapIndexed { i, cell -> cell.measure(Constraints.fixedWidth(widths[i % columns])) }
        val heights = placed.chunked(columns).map { row -> row.maxOf { it.height } }
        val width = maxOf(widths.sum() + between * (columns - 1), constraints.minWidth)
        val drawn = lines.map { it.measure(Constraints.fixedWidth(width)) }
        layout(width, heights.sum()) {
            var y = 0
            placed.chunked(columns).forEachIndexed { n, row ->
                if (n > 0) drawn[n - 1].place(0, y)
                var x = 0
                row.forEachIndexed { c, cell ->
                    cell.placeRelative(x, y)
                    x += widths[c] + between
                }
                y += heights[n]
            }
        }
    }
