package dev.hsbrysk.denrei.model

import dev.hsbrysk.denrei.tr
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject

/** One row of a session's timeline. */
data class TimelineItem(
    /** The event's sequence number, or a local id for rows made on this device. */
    val id: String,
    val at: Long,
    val kind: Kind,
    /** A device's instruction: its command, whose delivery the row shows. */
    val commandId: String? = null,
    /** An instruction that runs a slash command (its text is what the agent got). */
    val command: PromptCommand? = null,
    /** The files a reply names, which open from its row. */
    val files: ReplyFiles? = null,
) {
    sealed interface Kind

    data class User(val text: String, val fromDevice: Boolean, val attachments: List<Attachment> = emptyList()) : Kind

    data class Assistant(val markdown: String, val final: Boolean) : Kind

    data class Tool(
        val id: String?,
        val name: String,
        val summary: String,
        val input: JsonElement = JsonNull,
        val diff: String? = null,
        val diffDetail: JsonObject? = null,
        /** Null while running. */
        val ok: Boolean? = null,
        val excerpt: String? = null,
        /** An image the agent read, or the tool returned. */
        val image: Attachment? = null,
        /** Its approval was denied, so it never ran ([ok] is false). */
        val denied: Boolean = false,
        /** It doesn't run any more, and nothing tells how it went ([ok] is null). */
        val untold: Boolean = false,
    ) : Kind {
        val running get() = ok == null && !untold

        /** The lines its edit added and removed. */
        val changed: Pair<Int, Int>? by lazy { diff?.let { UnifiedDiff.stats(UnifiedDiff.parse(it)) } }

        /** What the call is about: the Mac's summary, without the tool's name it starts with. */
        val about: String
            get() {
                if (!summary.startsWith(name)) return summary
                val rest = summary.drop(name.length)
                return when {
                    rest.isEmpty() -> ""
                    rest.startsWith(": ") -> rest.drop(2)
                    rest.startsWith(" ") -> rest.drop(1)
                    else -> summary
                }
            }

        /** [about], with a file's path relative to [cwd] when it is under it. */
        fun about(cwd: String): String = if (name in pathTools) relative(about, cwd) ?: about else about

        companion object {
            private val pathTools = setOf("Read", "Write", "Edit", "MultiEdit", "NotebookEdit")

            /** [path] relative to [cwd], when it is cleanly under it. */
            fun relative(path: String, cwd: String): String? {
                val base = cwd.trimEnd('/')
                if (!base.startsWith("/") || !path.startsWith("$base/")) return null
                val rest = path.drop(base.length + 1)
                return rest.takeIf { it.split('/').none { part -> part in setOf("", ".", "..") } }
            }
        }
    }

    data class Notice(val text: String, val level: String) : Kind

    /** What a command the Mac's denrei ran said, with the question it answers. */
    data class Output(val name: String, val text: String, val title: String?, val format: String?) : Kind
}

/** How far an instruction sent from a device got, as its `prompt.state` events say. */
sealed interface Delivery {
    data object Sending : Delivery

    data class Queued(val position: Int?) : Delivery

    /** Codex: delivered once it goes on with it. */
    data object Sent : Delivery

    data object Delivered : Delivery

    /** Handed to the agent, with no sign it got it. */
    data object Unconfirmed : Delivery

    /** It never reached the agent. */
    data object NotDelivered : Delivery

    val text: String
        get() = when (this) {
            Sending -> tr("Sending…")
            is Queued -> if (position != null) tr("Queued (position %lld)", position) else tr("Queued")
            Sent -> tr("Sent to Codex")
            Delivered -> tr("Delivered")
            Unconfirmed -> tr("May not have arrived")
            NotDelivered -> tr("Not delivered")
        }

    companion object {
        fun of(state: String, position: Int?): Delivery? = when (state) {
            "queued" -> Queued(position)
            "sent" -> Sent
            "delivered" -> Delivered
            "discarded", "rejected" -> NotDelivered
            "unknown" -> Unconfirmed
            else -> null
        }
    }
}

/** An instruction that hasn't reached the agent yet, shown at the end of the timeline. */
data class PendingPrompt(
    val commandId: String,
    val text: String,
    val images: Int,
    val delivery: Delivery,
    val command: PromptCommand? = null,
    /** How many times the Mac refused it before. */
    val failures: Int = 0,
    /** Its text isn't all the Mac has of it. */
    val partial: Boolean = false,
)

/** An instruction the Mac refused or discarded after it was handed over: its row says why. */
data class FailedPrompt(val reason: String?, val count: Int, val images: Int, val partial: Boolean) {
    val resendable get() = images == 0 && !partial
}

/** What the session's running turn is doing, for the row at the end of its timeline. */
sealed interface Activity {
    data object Thinking : Activity

    /** [about] as shown, and [whole] for a screen reader. */
    data class Running(val name: String, val about: String, val whole: String) : Activity

    data object Approval : Activity

    data object WaitingAtMac : Activity

    data object Stopping : Activity

    val text: String
        get() = when (this) {
            Thinking -> tr("Thinking…")
            is Running -> running(name, about)
            Approval -> tr("Waiting for your approval")
            WaitingAtMac -> tr("Waiting for your answer at the Mac")
            Stopping -> tr("Stopping…")
        }

    val spoken: String get() = if (this is Running) running(name, whole) else text

    companion object {
        private fun running(name: String, about: String) =
            if (about.isEmpty()) tr("Running %@", name) else tr("Running %@: %@", name, about)

        /** "12 s", "3 min 4 s", "1 h 5 min". */
        fun elapsed(seconds: Long): String {
            val s = maxOf(0, seconds)
            return when {
                s < 60 -> tr("%lld s", s)
                s < 3600 -> tr("%lld min %lld s", s / 60, s % 60)
                else -> tr("%lld h %lld min", s / 3600, s / 60 % 60)
            }
        }
    }
}

/**
 * Tool calls folded into one line. [run]: finished ones next to each other, rather than a turn's.
 * Their line isn't the one the turn gets at its end, which starts closed.
 */
data class Fold(val items: List<TimelineItem>, val run: Boolean = false) {
    val id = if (run) runId(items.first()) else "fold-" + items.first().id
    private val calls = items.mapNotNull { it.kind as? TimelineItem.Tool }
    val tools = calls.size
    val denied = calls.count { it.denied }
    val failed = calls.count { !it.denied && it.ok == false }
    val files = calls.filter { it.diff != null }.map { it.about }.toSet().size
    val added = calls.sumOf { it.changed?.first ?: 0 }
    val removed = calls.sumOf { it.changed?.second ?: 0 }

    companion object {
        /** The id of the fold of calls next to each other that starts with [first]. */
        fun runId(first: TimelineItem) = "run-" + first.id
    }
}

/**
 * How a session's timeline is laid out (docs/spec/07-ios-app.md#session): tool calls next to each
 * other share one box, the same notice said again shows once with a count, and the tool calls of a
 * turn that ended with a reply fold into one line, and so do those next to each other in a turn that runs,
 * but for the one that runs now.
 */
sealed interface TimelineEntry {
    val id: String

    data class Item(val item: TimelineItem) : TimelineEntry {
        override val id get() = item.id
    }

    data class Notice(val item: TimelineItem, val times: Int) : TimelineEntry {
        override val id get() = item.id
    }

    data class Tools(val items: List<TimelineItem>) : TimelineEntry {
        override val id get() = "tools-" + items.first().id
    }

    data class Folded(val fold: Fold) : TimelineEntry {
        override val id get() = fold.id
    }

    companion object {
        /** Fewer tool calls aren't folded. */
        private const val FOLD_FROM = 3

        /**
         * [running]: the last turn hasn't ended, so the text between its tool calls stays in view.
         * [open]: the tool calls whose details show, which don't fold away from under the reader
         * while the turn runs; and the folds that are open, where they show anyway.
         */
        fun layout(items: List<TimelineItem>, running: Boolean, open: Set<String> = emptySet()): List<TimelineEntry> {
            // A turn starts at each instruction.
            val starts = items.indices.filter { it == 0 || items[it].kind is TimelineItem.User }
            return starts.flatMapIndexed { n, from ->
                val turn = items.subList(from, starts.getOrElse(n + 1) { items.size })
                val span = if (running && n == starts.lastIndex) null else foldable(turn)
                if (span == null) {
                    group(turn).flatMap { foldRun(it, open) }
                } else {
                    group(turn.subList(0, span.first)) +
                        Folded(Fold(turn.subList(span.first, span.last + 1).toList())) +
                        group(turn.subList(span.last + 1, turn.size))
                }
            }
        }

        /**
         * Tool calls next to each other, with the finished ones in one line when there are enough.
         * From the first that still runs or is open, they stay as rows.
         */
        private fun foldRun(entry: TimelineEntry, open: Set<String>): List<TimelineEntry> {
            if (entry !is Tools) return listOf(entry)
            val shown = Fold.runId(entry.items.first()) in open
            val done = entry.items.takeWhile { !(it.kind as TimelineItem.Tool).running && (shown || it.id !in open) }
            if (done.size < FOLD_FROM) return listOf(entry)
            val rest = entry.items.drop(done.size)
            return listOf(Folded(Fold(done, true))) + if (rest.isEmpty()) emptyList() else listOf(Tools(rest))
        }

        /**
         * From a turn's first tool call to its last, when nothing between has to stay in view. One
         * with no final reply after them, as when it was stopped, stays as it was while it ran.
         */
        private fun foldable(turn: List<TimelineItem>): IntRange? {
            if (turn.count { it.kind is TimelineItem.Tool } < FOLD_FROM) return null
            val span = turn.indexOfFirst { it.kind is TimelineItem.Tool }..turn.indexOfLast { it.kind is TimelineItem.Tool }
            if (turn.drop(span.last).none { (it.kind as? TimelineItem.Assistant)?.final == true }) return null
            return span.takeIf {
                it.all { i ->
                    when (val kind = turn[i].kind) {
                        is TimelineItem.Tool -> true
                        is TimelineItem.Assistant -> !kind.final
                        is TimelineItem.Notice -> kind.level == Level.INFO
                        else -> false
                    }
                }
            }
        }

        fun group(items: List<TimelineItem>): List<TimelineEntry> {
            val out = mutableListOf<TimelineEntry>()
            for (item in items) {
                val last = out.lastOrNull()
                when {
                    item.kind is TimelineItem.Tool && last is Tools -> out[out.lastIndex] = Tools(last.items + item)
                    item.kind is TimelineItem.Tool -> out += Tools(listOf(item))
                    item.kind is TimelineItem.Notice && last is Notice && last.item.kind == item.kind ->
                        out[out.lastIndex] = last.copy(times = last.times + 1)
                    item.kind is TimelineItem.Notice -> out += Notice(item, 1)
                    else -> out += Item(item)
                }
            }
            return out
        }
    }
}
