package dev.hsbrysk.denrei.model

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.hsbrysk.denrei.Strings
import dev.hsbrysk.denrei.tr
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.coroutineScope
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

/** What the agent runs beside its turn, or did, or scheduled: an entry of `tasks.list`. */
data class SessionTask(
    val id: String,
    val kind: Kind,
    val state: String,
    val title: String = "",
    /** The command line, when it is more than [title] says. */
    val command: String? = null,
    val agentType: String? = null,
    val startedAt: Long? = null,
    val endedAt: Long? = null,
    val exit: Long? = null,
    /** `mac`, or another when it may have been; null for the session. */
    val by: String? = null,
    val canStop: Boolean = false,
    val nextAt: Long? = null,
    val recurring: Boolean = false,
    /** `together`: with every other schedule that says so. `ask`: the agent is asked to, in a turn. */
    val cancel: String? = null,
    /** How many tools a subagent has called, and the one it waits for. */
    val calls: Int? = null,
    val tool: String? = null,
) {
    enum class Kind { COMMAND, SUBAGENT, SCHEDULE, OTHER }

    val running get() = state == RUNNING

    val kindText: String
        get() = when (kind) {
            Kind.COMMAND -> tr("Command")
            Kind.SUBAGENT -> agentType?.let { tr("Subagent (%@)", it) } ?: tr("Subagent")
            Kind.SCHEDULE -> tr("Scheduled")
            Kind.OTHER -> tr("Background task")
        }

    val name get() = title.ifEmpty { kindText }

    val stateText: String
        get() = when (state) {
            RUNNING -> tr("Running")
            SCHEDULED -> tr("Scheduled")
            "done" -> tr("Done")
            "failed" -> exit?.let { tr("Failed (exit code %lld)", it) } ?: tr("Failed")
            "stopped" -> tr("Stopped")
            else -> tr("Ended")
        }

    val byText: String?
        get() = when (by) {
            null -> null
            "mac" -> tr("Started at the Mac")
            else -> tr("May have been started at the Mac")
        }

    /** How long it has run by [now], or ran. */
    fun elapsed(now: Long): String? {
        val end = (if (running) now else endedAt) ?: return null
        return startedAt?.let { Activity.elapsed((end - it + 500) / 1000) }
    }

    val workText: String?
        get() = calls?.takeIf { running && it > 0 }?.let {
            listOfNotNull(tr("%lld tools", it), tool?.let { t -> tr("Running %@", t) }).joinToString(" · ")
        }

    val endedText get() = endedAt?.let(::whenIsIt)

    val scheduleText get() = listOfNotNull(nextAt?.let(::whenIsIt), if (recurring) tr("Repeats") else null).joinToString(" · ")

    companion object {
        const val RUNNING = "running"
        const val SCHEDULED = "scheduled"
        private val states = setOf(RUNNING, SCHEDULED, "done", "failed", "stopped")

        fun state(o: JsonObject) = o.str("state")?.takeIf { it in states } ?: "ended"

        fun of(o: JsonObject): SessionTask? = SessionTask(
            id = o.str("id") ?: return null,
            kind = when (o.str("kind") ?: return null) {
                "shell" -> Kind.COMMAND
                "subagent" -> Kind.SUBAGENT
                "schedule" -> Kind.SCHEDULE
                else -> Kind.OTHER
            },
            state = state(o), title = o.str("title").orEmpty(), command = o.str("command"), agentType = o.str("agent_type"),
            startedAt = o.long("started_at"), endedAt = o.long("ended_at"), exit = o.long("exit"), by = o.str("by"),
            canStop = o.isOn("can_stop"), nextAt = o.long("next_at"), recurring = o.isOn("recurring"), cancel = o.str("cancel"),
            calls = o.int("calls"), tool = o.str("tool"),
        )

        /** What a session's summary names, until the Mac has answered, and on one too old to. */
        fun named(session: SessionModel): List<SessionTask> {
            if (session.section == Section.ENDED) return emptyList()
            return session.summary.background.map {
                val kind = when (it.kind) {
                    "schedule" -> Kind.SCHEDULE
                    "subagent" -> Kind.SUBAGENT
                    else -> Kind.COMMAND
                }
                SessionTask(it.id, kind, if (kind == Kind.SCHEDULE) SCHEDULED else RUNNING, it.description, agentType = it.agentType)
            } + session.summary.subagents.filter { a -> session.summary.background.none { it.id == a.id } }
                .map { SessionTask(it.id, Kind.SUBAGENT, RUNNING, agentType = it.agentType) }
        }

        private fun whenIsIt(at: Long): String {
            val local = Instant.ofEpochMilli(at).atZone(ZoneId.systemDefault())
            val time = local.format(DateTimeFormatter.ofLocalizedTime(FormatStyle.SHORT).withLocale(Strings.locale))
            if (local.toLocalDate() == LocalDate.now()) return time
            return local.format(DateTimeFormatter.ofLocalizedDate(FormatStyle.MEDIUM).withLocale(Strings.locale)) + " " + time
        }
    }
}

/** The end of what a task wrote: plain text, masked by the Mac. */
data class TaskOutput(val text: String, val truncated: Boolean, val binary: Boolean, val state: String)

/** What a subagent was told, did and said, as far as this device has it, page by page. */
data class SubagentLog(val items: List<Item> = emptyList(), private val more: Boolean = false) {
    data class Item(val id: String, val at: Long?, val content: Content)

    sealed interface Content

    data class Prompt(val text: String) : Content

    data class Said(val text: String) : Content

    data class Tool(
        val name: String,
        val summary: String,
        val input: JsonElement,
        val diff: String?,
        val diffDetail: JsonObject?,
        val ok: Boolean?,
        val excerpt: String?,
        /** It still runs. */
        val open: Boolean,
    ) : Content

    /** What comes after an item (or the latest), or right before one. */
    data class Asked(val after: String? = null, val before: String? = null)

    /** There is more before the first item, and room for it. */
    val earlier get() = more && items.size < MOST

    /** To go on: from the first item that may still change. */
    val next: Asked
        get() = Asked(after = items.takeWhile { (it.content as? Tool)?.open != true }.lastOrNull()?.id)

    fun take(data: JsonObject, asked: Asked): SubagentLog {
        val new = data.objects("items").mapNotNull(::item)
        val gap = data.isOn("gap")
        val earlier = data.isOn("earlier")
        if (asked.before != null) {
            return if (items.firstOrNull()?.id == asked.before) SubagentLog((new + items).takeLast(MOST), earlier) else this
        }
        val same = if (asked.after != null && !gap) {
            // Asked for before the items were replaced: past.
            items.indexOfFirst { it.id == asked.after }.takeIf { it >= 0 }?.plus(1) ?: return this
        } else {
            // Earlier pages stay where the latest one goes on from them.
            if (gap) -1 else items.indexOfFirst { it.id == new.firstOrNull()?.id }
        }
        val known = if (same >= 0) items.take(same) else emptyList()
        // One that comes in another place by now is there once.
        return SubagentLog(
            (known.filter { k -> new.none { it.id == k.id } } + new).takeLast(MOST), if (same >= 0) more else earlier,
        )
    }

    /** What it was told, each by itself, and between them what it did and said. */
    sealed interface Part {
        data class Told(val id: String, val text: String) : Part

        data class Entry(val entry: TimelineEntry) : Part
    }

    val parts: List<Part>
        get() {
            val out = mutableListOf<Part>()
            val rows = mutableListOf<TimelineItem>()
            fun flush() {
                out += TimelineEntry.group(rows.toList()).map(Part::Entry)
                rows.clear()
            }
            for (item in items) {
                val kind = when (val c = item.content) {
                    is Prompt -> {
                        flush()
                        out += Part.Told(item.id, c.text)
                        continue
                    }
                    // The last thing it said is its final reply.
                    is Said -> TimelineItem.Assistant(c.text, item == items.last())
                    is Tool -> TimelineItem.Tool(
                        item.id, JsonPrimitive(c.name), c.summary, c.input, c.diff, c.diffDetail, c.ok, c.excerpt, untold = c.ok == null && !c.open,
                    )
                }
                rows += TimelineItem(item.id, item.at ?: 0, kind)
            }
            flush()
            return out
        }

    companion object {
        private const val MOST = 1000

        private fun item(o: JsonObject): Item? {
            val content = when (o.str("kind")) {
                "prompt" -> Prompt(o.str("text").orEmpty())
                "text" -> Said(o.str("text").orEmpty())
                "tool" -> Tool(
                    o.str("name").orEmpty(), o.str("summary").orEmpty(), o["input"] ?: JsonNull, o.str("diff"), o.obj("diff_detail"),
                    o.bool("ok"), o.str("excerpt"), o.isOn("open"),
                )
                else -> return null
            }
            return Item(o.str("id") ?: return null, o.long("at"), content)
        }
    }
}

/**
 * What runs in the background of a session, what is scheduled in it, and what ended last
 * (docs/spec/07-ios-app.md#background-tasks). The Mac is asked only while the screen is open.
 */
class BackgroundTasks(private val host: HostConnection, private val session: SessionModel) {
    private var listed by mutableStateOf<List<SessionTask>?>(null)

    /** The Mac only names what runs. */
    var unsupported by mutableStateOf(false)
        private set

    /** Being stopped, or cancelled. */
    var ending by mutableStateOf(setOf<String>())
        private set

    val tasks get() = listed ?: SessionTask.named(session)
    val running get() = tasks.filter { it.running }
    val scheduled get() = tasks.filter { it.state == SessionTask.SCHEDULED }
    val finished get() = tasks.filter { !it.running && it.state != SessionTask.SCHEDULED }

    /** What Stop All ends: what runs, but for what the Mac may have started. */
    val stoppable get() = running.filter { it.canStop && it.by == null }

    /** The other schedules that go with [task] when it is cancelled. */
    fun together(task: SessionTask) =
        if (task.cancel == "together") scheduled.count { it.cancel == "together" && it.id != task.id } else 0

    suspend fun load() {
        if (!host.online) return
        try {
            listed = host.send(Op.tasksList(session.id)).data?.objects("tasks").orEmpty().mapNotNull(SessionTask::of)
            unsupported = false
        } catch (e: Trouble) {
            // Otherwise what is shown stays; the connection says what is wrong with it.
            if ((e as? CommandFailed)?.code == "unsupported") {
                unsupported = true
                listed = null
            }
        }
    }

    sealed interface Read {
        data class Output(val output: TaskOutput) : Read

        /** The log was read, with the subagent's state as it was. */
        data class Logged(val state: String) : Read

        /** The Mac has none. */
        data object None : Read

        /** Not now: asked again. */
        data object Failed : Read
    }

    suspend fun read(task: SessionTask): Read = try {
        val data = host.send(Op.taskOutput(session.id, task.id)).data
        data?.str("text")
            ?.let { Read.Output(TaskOutput(it, data.isOn("truncated"), data.isOn("binary"), SessionTask.state(data))) } ?: Read.Failed
    } catch (e: Trouble) {
        if ((e as? CommandFailed)?.code in setOf("no_output", "not_found")) Read.None else Read.Failed
    }

    /** What each subagent was told, did and said, as far as it was read. */
    val logs = mutableStateMapOf<String, SubagentLog>()

    /** The Mac is too old to send it: a subagent's page shows its output, as a command's does. */
    var logsUnsupported by mutableStateOf(false)
        private set
    private var asks = 0

    /** The last read of each log taken in: one that comes after a later one is past. */
    private val taken = mutableMapOf<String, Int>()

    /** Reads what came since in the log of subagent [task], or with [earlier] what comes before. */
    suspend fun readLog(task: SessionTask, earlier: Boolean = false): Read {
        val log = logs[task.id] ?: SubagentLog()
        val asked = if (earlier) SubagentLog.Asked(before = log.items.firstOrNull()?.id) else log.next
        asks += 1
        val ask = asks
        return try {
            val data = host.send(Op.taskLog(session.id, task.id, asked.after, asked.before)).data
            if (data?.list("items") == null || !earlier && ask <= (taken[task.id] ?: 0)) return Read.Failed
            if (!earlier) taken[task.id] = ask
            logs[task.id] = (logs[task.id] ?: SubagentLog()).take(data, asked)
            Read.Logged(SessionTask.state(data))
        } catch (e: Trouble) {
            val code = (e as? CommandFailed)?.code
            if (code == "unsupported") logsUnsupported = true
            if (code in setOf("unsupported", "unavailable", "not_found")) Read.None else Read.Failed
        }
    }

    /** Stops [tasks], those the user was asked about, each by its id. What went wrong, if something did. */
    suspend fun stop(tasks: List<SessionTask>): String? = ending(tasks) {
        coroutineScope {
            tasks.map { task ->
                async {
                    try {
                        host.send(Op.taskStop(session.id, task.id, task.by != null))
                        null
                    } catch (e: Trouble) {
                        e.userText
                    }
                }
            }.awaitAll().firstNotNullOfOrNull { it }
        }
    }

    /** What the Mac says of it, and what went wrong, if something did. */
    suspend fun cancel(task: SessionTask): Pair<MacText?, String?> = ending(listOf(task)) {
        try {
            host.send(Op.scheduleCancel(session.id, task.id)).message to null
        } catch (e: Trouble) {
            null to e.userText
        }
    }

    private suspend fun <T> ending(tasks: List<SessionTask>, end: suspend () -> T): T {
        val ids = tasks.map { it.id }.toSet()
        ending = ending + ids
        try {
            return end().also { load() }
        } finally {
            ending = ending - ids
        }
    }
}
