package dev.hsbrysk.denrei.model

import dev.hsbrysk.denrei.Strings
import dev.hsbrysk.denrei.tr
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle

/**
 * `/export`: a session's timeline as Markdown (docs/spec/07-ios-app.md#composer). Only what this
 * device has: the history it got from the Mac, not the agent's whole transcript.
 */
object SessionExport {
    private fun local(at: Long) = Instant.ofEpochMilli(at).atZone(ZoneId.systemDefault())

    private fun time(at: Long) = local(at).format(DateTimeFormatter.ofLocalizedTime(FormatStyle.SHORT).withLocale(Strings.locale))

    /** Its name, its agent and directory, then each instruction and reply, a line for each tool, and what commands said. */
    fun markdown(title: String, agent: String, cwd: String, items: List<TimelineItem>, now: Long): String {
        val stamp = local(now).format(DateTimeFormatter.ofLocalizedDateTime(FormatStyle.MEDIUM, FormatStyle.SHORT).withLocale(Strings.locale))
        val name = Agent.name(agent)
        val out = mutableListOf("# $title", "", "$name · $cwd · $stamp")
        var tools = false
        fun part(heading: String, at: Long, body: String) {
            out += listOf("", "## $heading · ${time(at)}", "", body)
            tools = false
        }
        for (item in items) {
            when (val kind = item.kind) {
                is TimelineItem.User -> {
                    val (videos, images) = kind.attachments.partition { it.seconds != null }
                    val text = listOfNotNull(
                        kind.text.takeIf { it.isNotEmpty() },
                        images.size.takeIf { it > 0 }?.let { tr("(%lld images)", it) },
                        if (videos.isEmpty()) null else tr("(1 video)"),
                    ).joinToString("\n\n")
                    part(if (kind.fromDevice) tr("You") else tr("You, at the Mac"), item.at, text)
                }
                is TimelineItem.Assistant -> part(name, item.at, kind.markdown)
                is TimelineItem.Tool -> {
                    if (!tools) out += ""
                    tools = true
                    val mark = if (kind.denied) tr("denied") else if (kind.ok == false) tr("failed") else null
                    out += "- `${kind.summary.replace('`', '\'')}`" + mark?.let { " ($it)" }.orEmpty()
                }
                is TimelineItem.Output -> part(
                    "/" + kind.name + kind.title?.let { ": $it" }.orEmpty(), item.at,
                    if (kind.format == null) kind.text else "```${if (kind.format == "diff") "diff" else ""}\n${kind.text}\n```",
                )
                is TimelineItem.Notice -> {}
            }
        }
        return out.joinToString("\n") + "\n"
    }

    /** "shop 2026-12-21.md", without what a file's name can't have. */
    fun fileName(title: String, day: LocalDate): String {
        val name = title.map { if (it in "/\\:?%*|\"<>" || it.isISOControl()) '-' else it }.joinToString("").trim()
        return "${name.take(80).ifEmpty { "session" }} $day.md"
    }
}
