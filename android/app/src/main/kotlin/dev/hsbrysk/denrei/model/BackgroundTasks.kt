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
import kotlinx.serialization.json.JsonObject

/** What the agent runs beside its turn, or did, or scheduled, as the core says it. */
data class SessionTask(
    val id: String,
    val kind: Kind,
    val state: String,
    private val named: JsonElement?,
    private val what: JsonElement?,
    private val goes: JsonElement?,
    private val startedBy: JsonElement?,
    private val work: JsonElement?,
    /** The command line, when it is more than its name says. */
    val command: String?,
    val agentType: String?,
    val startedAt: Long?,
    val endedAt: Long?,
    val nextAt: Long?,
    val recurring: Boolean,
    val canStop: Boolean,
    /** `mac`, or `unsure` when it may have been; null for the session. */
    val by: String?,
    /** `together`: with every other schedule that says so. `ask`: the agent is asked to, in a turn. */
    val cancel: String?,
    /** The other schedules that go with it when it is cancelled. */
    val together: Int,
    /** Stop All ends it. */
    val stopAll: Boolean,
    private val does: JsonElement?,
    /** It is asked about before it is stopped or cancelled. */
    val asks: Boolean,
    private val asked: JsonElement?,
) {
    enum class Kind { COMMAND, SUBAGENT, SCHEDULE, OTHER }

    val running get() = state == RUNNING

    /** Its title, or what it is. */
    val name get() = named.said()
    val kindText get() = what.said()
    val stateText get() = goes.said()
    val byText get() = startedBy.saidIfAny()

    /** A subagent that runs: how many tools it has called, and the one that runs. */
    val workText get() = work.saidIfAny()

    /** What stopping or cancelling it does besides. */
    val effect get() = does.saidIfAny()

    /** What is asked before that. */
    val question get() = asked.said()

    /** How long it has run by [now], or ran. */
    fun elapsed(now: Long): String? {
        val end = (if (running) now else endedAt) ?: return null
        return startedAt?.let { Activity.elapsed((end - it + 500) / 1000) }
    }

    val endedText get() = endedAt?.let(::whenIsIt)

    val scheduleText get() = listOfNotNull(nextAt?.let(::whenIsIt), if (recurring) tr("Repeats") else null).joinToString(" · ")

    /** It left the list while it ran: how it ended isn't known. */
    fun gone() = copy(state = "ended", goes = jsonOf("key" to "Ended"), work = null, canStop = false)

    companion object {
        const val RUNNING = "running"
        const val SCHEDULED = "scheduled"

        fun of(o: JsonObject) = SessionTask(
            id = o.str("id").orEmpty(), kind = Kind.valueOf(o.str("kind")!!.uppercase()), state = o.str("state").orEmpty(),
            named = o["name"], what = o["what"], goes = o["goes"], startedBy = o["started_by"], work = o["work"],
            command = o.str("command"), agentType = o.str("agent_type"),
            startedAt = o.long("started_at"), endedAt = o.long("ended_at"), nextAt = o.long("next_at"), recurring = o.isOn("recurring"),
            canStop = o.isOn("can_stop"), by = o.str("by"), cancel = o.str("cancel"), together = o.int("together") ?: 0,
            stopAll = o.isOn("stop_all"), does = o["effect"], asks = o.isOn("asks"), asked = o["question"],
        )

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

/** What a subagent was told, did and said, as far as this device has it. What it was told is a [TimelineItem.User]. */
data class SubagentLog(
    val items: List<TimelineItem> = emptyList(),
    val entries: List<TimelineEntry> = emptyList(),
    /** There is more before the first item, and room for it. */
    val earlier: Boolean = false,
) {
    /** With what the core says is another in it. */
    fun take(o: JsonObject, session: String): SubagentLog {
        val at = o.int("at") ?: 0
        val now = items.take(at) + o.objects("then").map { TimelineItem.of(it, session) } + items.drop(at + (o.int("gone") ?: 0))
        return SubagentLog(now, Laid.entries(o.list("layout").orEmpty().map(Laid::of), now), o.isOn("earlier"))
    }
}

/**
 * What runs in the background of a session, what is scheduled in it, and what ended last
 * (docs/spec/07-ios-app.md#background-tasks), as the core says it. The Mac is asked only while the
 * screen is open.
 */
class BackgroundTasks(private val host: HostConnection, private val session: SessionModel) {
    private val n = host.did(session.id, "tasks_opened").number
    private var listed by mutableStateOf<List<SessionTask>?>(null)

    /** The Mac only names what runs. */
    var unsupported by mutableStateOf(false)
        private set

    /** Being stopped, or cancelled. */
    var ending by mutableStateOf(setOf<String>())
        private set

    /** What each subagent was told, did and said, as far as it was read. */
    val logs = mutableStateMapOf<String, SubagentLog>()

    /** The Mac is too old to send it: a subagent's page shows its output, as a command's does. */
    var logsUnsupported by mutableStateOf(false)
        private set

    /** Until the Mac has answered, and on one too old to, there is what the session's summary names. */
    val tasks get() = listed ?: session.tasks
    val running get() = tasks.filter { it.running }
    val scheduled get() = tasks.filter { it.state == SessionTask.SCHEDULED }
    val finished get() = tasks.filter { !it.running && it.state != SessionTask.SCHEDULED }

    /** What Stop All ends: what runs, but for what the Mac may have started. */
    val stoppable get() = tasks.filter { it.stopAll }

    /** The core has it do [what]: its answer, with what the sheet shows taken in. */
    private fun did(what: String, vararg fields: Pair<String, Any?>): JsonObject {
        val said = host.did(session.id, "tasks", "n" to n, "what" to jsonOf(what to jsonOf(*fields))) as? JsonObject
        said?.obj("sheet")?.let { sheet ->
            listed = sheet.list("listed")?.map { SessionTask.of(it as JsonObject) }
            unsupported = sheet.isOn("unsupported")
            ending = sheet.strings("ending").toSet()
            logsUnsupported = sheet.isOn("logs_unsupported")
        }
        return said ?: jsonOf()
    }

    fun close() {
        did("closed")
    }

    suspend fun load() {
        if (!host.online) return
        try {
            did("listed", "data" to host.send(Op.tasksList(session.id)).data)
        } catch (e: Trouble) {
            did("not_listed", "code" to e.code)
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

        companion object {
            /** As the core says it. */
            fun of(said: JsonElement?): Read {
                val o = said as? JsonObject ?: return if (said.text == "none") None else Failed
                o.obj("output")?.let {
                    return Output(TaskOutput(it.str("text").orEmpty(), it.isOn("truncated"), it.isOn("binary"), it.str("state").orEmpty()))
                }
                return Logged(o.str("logged").orEmpty())
            }
        }
    }

    suspend fun read(task: SessionTask): Read = Read.of(
        try {
            did("output", "data" to host.send(Op.taskOutput(session.id, task.id)).data)
        } catch (e: Trouble) {
            did("no_output", "code" to e.code)
        }["read"],
    )

    enum class Part {
        /** What came since. */
        NEW,

        /** All of the latest page, whatever there is. */
        LATEST,

        /** What comes before what there is. */
        EARLIER,
    }

    /** Reads [part] of the log of subagent [task]. */
    suspend fun readLog(task: SessionTask, part: Part = Part.NEW): Read {
        val asked = did("ask_log", "task" to task.id, "part" to part.name.lowercase()).obj("asked") ?: return Read.Failed
        val said = try {
            val data = host.send(Op.taskLog(session.id, task.id, asked.str("after"), asked.str("before"))).data
            did("log", "asked" to asked, "data" to data?.toString())
        } catch (e: Trouble) {
            did("no_log", "code" to e.code)
        }
        said.obj("log")?.let { logs[task.id] = (logs[task.id] ?: SubagentLog()).take(it, session.id) }
        return Read.of(said["read"])
    }

    /** Its page is closed. */
    fun forgetLog(id: String) {
        did("log_closed", "task" to id)
        logs.remove(id)
    }

    /** Stops [tasks], those the user was asked about, each by its id. What went wrong, if something did. */
    suspend fun stop(tasks: List<SessionTask>): JsonElement? = ending(tasks) {
        coroutineScope {
            tasks.map { task ->
                async {
                    try {
                        host.send(Op.taskStop(session.id, task.id, task.by != null))
                        null
                    } catch (e: Trouble) {
                        e.words()
                    }
                }
            }.awaitAll().firstNotNullOfOrNull { it }
        }
    }

    /** What the Mac says of it, and what went wrong, if something did. */
    suspend fun cancel(task: SessionTask): Pair<MacText?, JsonElement?> = ending(listOf(task)) {
        try {
            host.send(Op.scheduleCancel(session.id, task.id)).message to null
        } catch (e: Trouble) {
            null to e.words()
        }
    }

    private suspend fun <T> ending(tasks: List<SessionTask>, end: suspend () -> T): T {
        val ids = tasks.map { it.id }
        did("ending", "ids" to ids)
        try {
            return end().also { load() }
        } finally {
            did("ended", "ids" to ids)
        }
    }

    private val Trouble.code get() = (this as? CommandFailed)?.code
}
