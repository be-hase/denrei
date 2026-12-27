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
    /** What became of a device's instruction. */
    val delivery: Delivery? = null,
    val failure: FailedPrompt? = null,
    /** For a notice that can be acted on. */
    val next: NextStep? = null,
) {
    /** The instruction got that far. */
    fun fared(o: JsonObject) = copy(delivery = Delivery.of(o["delivery"]), failure = o.obj("failure")?.let(FailedPrompt::of))

    companion object {
        /** One row of [session], as the core gives it. */
        fun of(o: JsonObject, session: String): TimelineItem {
            val user = o.obj("user")
            val reply = o.obj("assistant")
            val tool = o.obj("tool")
            val notice = o.obj("notice")
            val output = o.obj("output") ?: JsonObject(emptyMap())
            val kind = when {
                user != null -> User(user.str("text").orEmpty(), user.isOn("device"), user.objects("attachments").mapNotNull(Attachment::of))
                reply != null -> Assistant(reply.str("markdown").orEmpty(), reply.isOn("final"))
                tool != null -> Tool(
                    tool.str("id"), tool["name"], tool.str("summary").orEmpty(), tool.asSent("input") ?: JsonNull,
                    tool.str("diff"), tool.obj("diff_detail"),
                ).ended(tool)
                notice != null -> Notice(notice["text"], notice.str("level").orEmpty())
                else -> Output(output.str("name").orEmpty(), output.str("text").orEmpty(), output.str("title"), output.str("format"))
            }
            return TimelineItem(
                o.str("id").orEmpty(), o.long("at") ?: 0, kind, o.str("command_id"), PromptCommand.of(o.obj("command")),
                files = reply?.obj("files")?.let { ReplyFiles.of(session, it.long("seq") ?: 0, it.objects("files").mapNotNull(NamedFile::of)) },
                next = notice?.obj("next")?.let { NextStep(it["title"], it["next"], it.str("hint")) },
            ).fared(o)
        }
    }

    sealed interface Kind

    data class User(val text: String, val fromDevice: Boolean, val attachments: List<Attachment> = emptyList()) : Kind

    data class Assistant(val markdown: String, val final: Boolean) : Kind

    data class Tool(
        val id: String?,
        private val named: JsonElement?,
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
        val name: String get() = named.said()
        val running get() = ok == null && !untold

        /** ...as the core says it went, or that it runs. */
        fun ended(o: JsonObject) = copy(
            ok = o.bool("ok"), untold = o.isOn("untold"), denied = o.isOn("denied"), excerpt = o.str("excerpt"),
            image = Attachment.of(o.obj("image")),
        )

        /** The lines its edit added and removed. */
        val changed: Pair<Int, Int>? by lazy { diff?.let { UnifiedDiff.stats(UnifiedDiff.parse(it)) } }

        /** What the call is about: the Mac's summary, without the tool's name it starts with. */
        val about: String
            get() {
                val name = name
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

    data class Notice(private val said: JsonElement?, val level: String) : Kind {
        val text: String get() = said.said()
    }

    /** What a command the Mac's denrei ran said, with the question it answers. */
    data class Output(val name: String, val text: String, val title: String?, val format: String?) : Kind
}

/** A notice with a short title, what to do next, and the command for it. */
data class NextStep(private val titled: JsonElement?, private val then: JsonElement?, val hint: String?) {
    val title: String get() = titled.said()
    val next: String get() = then.said()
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
        /** As the core says it. */
        fun of(said: JsonElement?): Delivery? = when (said.text) {
            "sending" -> Sending
            "sent" -> Sent
            "delivered" -> Delivered
            "unconfirmed" -> Unconfirmed
            "not_delivered" -> NotDelivered
            else -> (said as? JsonObject)?.takeIf { "queued" in it }?.let { Queued(it.int("queued")) }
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
) {
    companion object {
        fun of(o: JsonObject) = PendingPrompt(
            o.str("command_id").orEmpty(), o.str("text").orEmpty(), o.int("images") ?: 0, Delivery.of(o["delivery"]) ?: Delivery.Sending,
            PromptCommand.of(o.obj("command")), o.int("failures") ?: 0, o.isOn("partial"),
        )
    }
}

/** An instruction the Mac refused or discarded after it was handed over: its row says why. */
data class FailedPrompt(private val why: JsonElement?, val count: Int, val images: Int, val partial: Boolean) {
    val reason: String? get() = why.saidIfAny()
    val resendable get() = images == 0 && !partial

    companion object {
        fun of(o: JsonObject) =
            FailedPrompt(o["reason"], o.int("count") ?: 1, o.int("images") ?: 0, o.isOn("partial"))
    }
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
        /** As the core says it. */
        fun of(said: JsonElement): Activity? = when (said.text) {
            "thinking" -> Thinking
            "approval" -> Approval
            "waiting_at_mac" -> WaitingAtMac
            "stopping" -> Stopping
            else -> (said as? JsonObject)?.obj("running")
                ?.let { Running(it.str("name").orEmpty(), it.str("about").orEmpty(), it.str("whole").orEmpty()) }
        }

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

/** Tool calls folded into one line, as the core says it. [items] has their rows, and [entries] what shows when it is open. */
data class Fold(
    val id: String,
    val items: List<TimelineItem>,
    val entries: List<TimelineEntry>,
    val tools: Int,
    val files: Int,
    val added: Int,
    val removed: Int,
    val failed: Int,
    val denied: Int,
)

/** How a session's timeline is laid out (docs/spec/07-ios-app.md#session). */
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
        /** The entries for a subagent's log, where nothing folds. */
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

/** An entry as the core says it: how many of the rows it takes, one entry after the other, and what they show. */
class Laid private constructor(private val what: String, private val rows: Int, private val fold: JsonObject?, private val holds: List<Laid>) {
    private fun over(items: List<TimelineItem>): TimelineEntry = when (what) {
        "notice" -> TimelineEntry.Notice(items.first(), rows)
        "tools" -> TimelineEntry.Tools(items)
        "fold" -> TimelineEntry.Folded(
            Fold(
                fold?.str("id").orEmpty(), items, entries(holds, items), count("tools"), count("files"), count("added"), count("removed"),
                count("failed"), count("denied"),
            ),
        )
        else -> TimelineEntry.Item(items.first())
    }

    private fun count(what: String) = fold?.int(what) ?: 0

    companion object {
        fun of(said: JsonElement): Laid {
            val (what, value) = (said as? JsonObject)?.entries?.firstOrNull() ?: return Laid("row", 1, null, emptyList())
            val fold = value as? JsonObject ?: return Laid(what, value.number?.toInt() ?: 1, null, emptyList())
            val holds = fold.list("holds").orEmpty().map(::of)
            return Laid(what, holds.sumOf { it.rows }, fold, holds)
        }

        /** What [laid] shows of [items]. */
        fun entries(laid: List<Laid>, items: List<TimelineItem>): List<TimelineEntry> {
            var at = 0
            return laid.map { entry ->
                entry.over(items.subList(at, at + entry.rows)).also { at += entry.rows }
            }
        }
    }
}
