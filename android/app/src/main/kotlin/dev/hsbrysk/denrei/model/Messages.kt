package dev.hsbrysk.denrei.model

import dev.hsbrysk.denrei.tr
import java.security.SecureRandom
import java.util.UUID
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonObjectBuilder
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.add
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import kotlinx.serialization.json.putJsonObject

// Application messages (docs/spec/05-protocol.md#application-messages). Values of an open set are
// kept as the texts they are: one this version doesn't know changes nothing.

object Agent {
    const val CLAUDE = "claude"
    const val CODEX = "codex"
    val all = listOf(CLAUDE, CODEX)

    fun name(agent: String): String = when (agent) {
        CLAUDE -> "Claude Code"
        CODEX -> "Codex"
        else -> agent
    }
}

object Turn {
    const val IDLE = "idle"
    const val RUNNING = "running"
    const val AWAITING_APPROVAL = "awaiting_approval"
    const val STOPPING = "stopping"
}

object Decision {
    const val ALLOW = "allow"
    const val ALLOW_SESSION = "allow_session"
    const val DENY = "deny"

    // How one was resolved only.
    const val EXPIRED = "expired"
    const val PC = "pc"
    const val HANDED_BACK = "handed_back"
}

object Level {
    const val INFO = "info"
    const val WARN = "warn"
    const val ERROR = "error"
}

/** UUID version 7: the time in ms, then random bits. For command ids. */
object UuidV7 {
    private val random = SecureRandom()

    fun make(now: Long = System.currentTimeMillis()): String {
        val high = (now shl 16) or 0x7000L or (random.nextLong() and 0x0fff)
        val low = (random.nextLong() and 0x3fffffffffffffffL) or Long.MIN_VALUE
        return UUID(high, low).toString()
    }
}

// Device to daemon

/** A command: its operation and fields. [Command.json] makes the message. */
class Op internal constructor(val name: String, internal val fields: JsonObjectBuilder.() -> Unit) {
    companion object {
        private fun ofSession(name: String, session: String, fields: JsonObjectBuilder.() -> Unit = {}) = Op(name) {
            put("s", session)
            fields()
        }

        fun promptSend(session: String, text: String, attachments: List<String> = emptyList(), command: PromptCommand? = null) =
            ofSession("prompt.send", session) {
                put("text", text)
                texts("attachments", attachments)
                if (command != null) {
                    putJsonObject("command") {
                        put("name", command.name)
                        if (command.args.isNotEmpty()) put("args", command.args)
                    }
                }
            }

        /** [digest], from the request, binds the decision to what was shown. */
        fun approvalDecide(session: String, n: Long, decision: String, reason: String?, digest: String?) =
            ofSession("approval.decide", session) {
                put("n", n)
                put("decision", decision)
                some("reason", reason)
                some("digest", digest)
            }

        /** With [gen], only that turn is stopped. */
        fun turnStop(session: String, gen: Long?) = ofSession("turn.stop", session) { if (gen != null) put("gen", gen) }

        fun sessionRcOff(session: String) = ofSession("session.rc_off", session)

        fun sessionRename(session: String, label: String) = ofSession("session.rename", session) { put("label", label) }

        fun sessionTakeOver(session: String, how: TakeOver, cancel: Boolean = false) =
            ofSession("session.take_over", session) {
                put("hold", how.hold)
                if (how.interrupt) put("interrupt", true)
                if (how.whenIdle || cancel) put("when_idle", !cancel)
            }

        fun sessionUnarchive(session: String) = ofSession("session.unarchive", session)

        fun launchCandidates(agent: String, query: String?, cursor: String?) = Op("launch.candidates") {
            put("agent", agent)
            some("query", query)
            some("cursor", cursor)
        }

        fun launchModels(agent: String) = Op("launch.models") { put("agent", agent) }

        /** What [agent] runs with in [path], or wherever, when nothing is chosen. */
        fun launchDefaults(agent: String, path: String?) = Op("launch.defaults") {
            put("agent", agent)
            if (path != null) put("path", path)
        }

        fun launchHistory(agent: String, path: String, cursor: String?) = Op("launch.history") {
            put("agent", agent)
            put("path", path)
            some("cursor", cursor)
        }

        fun launchStart(q: LaunchRequest) = Op("launch.start") {
            put("agent", q.agent)
            put("path", q.candidate.path)
            if (q.worktree) put("worktree", true)
            some("prompt", q.prompt.takeIf { it.isNotEmpty() })
            texts("attachments", q.attachments)
            settings(q.settings)
            some("resume", q.resume)
            if (q.takeOver != null) {
                putJsonObject("take_over") {
                    put("hold", q.takeOver.hold)
                    if (q.takeOver.interrupt) put("interrupt", true)
                    if (q.takeOver.whenIdle) put("when_idle", true)
                }
            }
            if (q.copy) put("copy", true)
            if (q.read) put("read", true)
        }

        /** All the settings of a launched session. The Mac keeps its own for those in [keep]. */
        fun launchSettings(session: String, settings: LaunchSettings, keep: Set<String>) =
            ofSession("launch.settings", session) {
                settings(settings)
                texts("keep", keep.sorted())
            }

        /** Ends a launched session, or, with [launch], a launch. */
        fun sessionEnd(session: String? = null, launch: String? = null) = Op("session.end") {
            if (launch != null) put("launch", launch) else some("s", session)
        }

        fun attachBegin(mime: String, bytes: Int, sha256: String) = Op("attach.begin") {
            put("mime", mime)
            put("bytes", bytes)
            put("sha256", sha256)
        }

        fun attachChunk(id: String, offset: Int, base64: String) = Op("attach.chunk") {
            put("attachment_id", id)
            put("offset", offset)
            put("data", base64)
        }

        fun attachEnd(id: String) = Op("attach.end") { put("attachment_id", id) }

        fun attachDiscard(id: String) = Op("attach.discard") { put("attachment_id", id) }

        fun attachGet(id: String, offset: Int) = Op("attach.get") {
            put("attachment_id", id)
            if (offset > 0) put("offset", offset)
        }

        /** Part of a file that event [seq] of [session] names; with [asset], of one its page needs. */
        fun fileGet(session: String, seq: Long, path: String, asset: String?, offset: Int) = Op("file.get") {
            put("s", session)
            put("seq", seq)
            put("path", path)
            some("asset", asset)
            if (offset > 0) put("offset", offset)
        }

        /** Words for speech recognition, for a session or a candidate's path. */
        fun vocabGet(session: String? = null, path: String? = null) = Op("vocab.get") {
            some("s", session)
            some("path", path)
        }

        fun commandsList(session: String) = ofSession("commands.list", session)

        fun sessionCommand(session: String, name: String, args: String) = ofSession("session.command", session) {
            put("name", name)
            some("args", args.takeIf { it.isNotEmpty() })
        }

        fun tasksList(session: String) = ofSession("tasks.list", session)

        fun taskOutput(session: String, task: String) = ofSession("task.output", session) { put("task", task) }

        fun taskLog(session: String, task: String, after: String? = null, before: String? = null) =
            ofSession("task.log", session) {
                put("task", task)
                some("after", after)
                some("before", before)
            }

        fun taskStop(session: String, task: String?, mac: Boolean = false) = ofSession("task.stop", session) {
            some("task", task)
            if (mac) put("mac", true)
        }

        fun scheduleCancel(session: String, task: String) = ofSession("schedule.cancel", session) { put("task", task) }

        /** Takes the instruction with command id [prompt] out of the queue, if it still waits there. */
        fun promptCancel(session: String, prompt: String) = ofSession("prompt.cancel", session) { put("prompt", prompt) }

        fun sideAsk(session: String, side: String, text: String) = ofSession("side.ask", session) {
            put("side", side)
            put("text", text)
        }

        fun sideCancel(session: String, side: String, asked: String) = ofSession("side.cancel", session) {
            put("side", side)
            put("asked", asked)
        }

        fun sideClear(session: String, side: String) = ofSession("side.clear", session) { put("side", side) }

        private fun JsonObjectBuilder.settings(s: LaunchSettings) {
            some("model", s.model)
            some("effort", s.effort)
            some("mode", s.mode)
        }

        private fun JsonObjectBuilder.texts(key: String, list: List<String>) {
            if (list.isNotEmpty()) putJsonArray(key) { list.forEach { add(it) } }
        }
    }

    /**
     * The command as a message. [commandId] stays the same when it is sent again; [id] pairs one
     * attempt with its result.
     */
    fun message(id: String, commandId: String, sentAt: Long): String = buildJsonObject {
        put("t", "cmd")
        put("id", id)
        put("command_id", commandId)
        put("sent_at", sentAt)
        put("op", name)
        fields()
    }.toString()
}

// Daemon to device

/** An image of an instruction, or one the agent read. */
data class Attachment(
    val id: String,
    val mime: String,
    val bytes: Int,
    val width: Int,
    val height: Int,
    /** The Mac's JPEG preview, base64. */
    val thumb: String? = null,
) {
    companion object {
        fun of(o: JsonObject?): Attachment? {
            val id = o?.some("id") ?: return null
            return Attachment(id, o.str("mime").orEmpty(), o.int("bytes") ?: 0, o.int("width") ?: 0, o.int("height") ?: 0, o.str("thumb"))
        }
    }
}

/** A session started from a device: `launch.updated`, and the launches of `welcome`. */
data class Launch(
    val id: String,
    val agent: String,
    val path: String,
    val worktree: Boolean = false,
    val state: String,
    val device: String = "",
    val session: String? = null,
    val reason: MacText? = null,
    val attachHint: String? = null,
    val commandId: String? = null,
    val settings: LaunchSettings = LaunchSettings(),
) {
    /** Starting, or bound: it can still be ended. */
    val active get() = state == STARTING || state == BOUND

    companion object {
        const val STARTING = "starting"
        const val BOUND = "bound"
        const val FAILED = "failed"
        const val ENDED = "ended"

        fun of(o: JsonObject): Launch? = Launch(
            id = o.str("launch") ?: return null,
            agent = o.str("agent").orEmpty(),
            path = o.str("path").orEmpty(),
            worktree = o.isOn("worktree"),
            state = o.str("state").orEmpty(),
            device = o.str("device").orEmpty(),
            session = o.str("session"),
            reason = MacText.of(o, "reason"),
            attachHint = o.str("attach_hint"),
            commandId = o.str("command_id"),
            settings = LaunchSettings.of(o.obj("settings")),
        )
    }
}

/** A directory a launch can start in. */
data class LaunchCandidate(val name: String, val path: String, val lastUsed: Long, val git: Boolean) {
    companion object {
        fun of(o: JsonObject): LaunchCandidate? {
            val path = o.str("path") ?: return null
            return LaunchCandidate(o.str("name") ?: fileName(path), path, o.long("last_used") ?: 0, o.isOn("git"))
        }
    }
}

fun fileName(path: String): String = path.trimEnd('/').substringAfterLast('/').ifEmpty { "/" }

/** What has a conversation at the Mac. */
data class AtMac(
    /** `terminal`, `claude_app`, `other`, `codex_app` (an app with a Codex of its own, [app]) or `codex`. */
    val place: String,
    val state: String,
    val since: Long? = null,
    /** Names the terminal's process, when the Mac can close it for this device to go on. */
    val hold: String? = null,
    val remote: Boolean = false,
    val whenIdle: Boolean = false,
    val closing: Boolean = false,
    val app: String? = null,
    /** This device can go on in a copy of the conversation. */
    val copy: Boolean = false,
    val scheduled: Boolean = false,
    /** This device can open the conversation as it is there. */
    val read: Boolean = false,
) {
    /** Opening it changes nothing at the Mac. */
    val opens get() = copy || read

    val working get() = state == BUSY || state == WAITING

    companion object {
        const val BUSY = "busy"
        const val WAITING = "waiting"
        const val UNKNOWN = "unknown"
        private val places = setOf("terminal", "claude_app", "other", "codex_app", "codex")
        private val states = setOf("idle", BUSY, WAITING, "background", "suspended")

        fun of(o: JsonObject?): AtMac? {
            if (o == null) return null
            return AtMac(
                place = o.str("place")?.takeIf { it in places } ?: UNKNOWN,
                state = o.str("state")?.takeIf { it in states } ?: UNKNOWN,
                since = o.long("since"),
                hold = o.some("hold")?.takeIf { o.isOn("take_over") },
                remote = o.isOn("remote"),
                whenIdle = o.isOn("when_idle"),
                closing = o.isOn("closing"),
                app = o.some("app"),
                copy = o.isOn("copy"),
                scheduled = o.isOn("scheduled"),
                read = o.isOn("read"),
            )
        }
    }
}

/** The Mac closes the terminal that has a conversation, so it goes on here. */
data class TakeOver(val hold: String, val interrupt: Boolean = false, val whenIdle: Boolean = false)

data class BackgroundTask(
    val id: String,
    /** `shell`, `subagent`, `schedule`, or another the agent names. */
    val kind: String,
    val description: String,
    val agentType: String?,
    /** `mac` for one started at the Mac, `unsure` for one that may have been. */
    val by: String?,
)

data class Subagent(val id: String, val agentType: String?)

/** A session's state, in `welcome` and in `session.updated`. */
data class SessionSummary(
    val id: String,
    val agent: String,
    val cwd: String,
    val label: String? = null,
    val title: String? = null,
    val surface: String = LAUNCHED,
    val rc: Boolean = true,
    val status: String = ACTIVE,
    val turn: String = Turn.IDLE,
    val turnGen: Long? = null,
    /** [turn] only shows that a background subagent asks for something: there is none to stop. */
    val aside: Boolean = false,
    val queue: Int = 0,
    val attachHint: String? = null,
    val held: String? = null,
    val mac: AtMac? = null,
    val archived: Boolean = false,
    val launchId: String? = null,
    val settings: LaunchSettings = LaunchSettings(),
    /**
     * The model it runs with, chosen or not; while Claude Code's conversation is open at the Mac, the one
     * the last reply came from. Null until the agent says, and from a Mac that doesn't.
     */
    val model: String? = null,
    /** ...and its effort and permission mode, while the Mac's Denrei runs it. */
    val effort: String? = null,
    val mode: String? = null,
    val restarting: Boolean = false,
    val restartReason: String? = null,
    val background: List<BackgroundTask> = emptyList(),
    val subagents: List<Subagent> = emptyList(),
    val turnAtMac: Boolean = false,
) {
    val closed get() = status == CLOSED

    /**
     * What a launched session runs with, chosen or not; nothing while its conversation is open at the
     * Mac, which has settings of its own.
     */
    val runs get() = if (held == "mac" || mac != null) LaunchSettings() else LaunchSettings(model, effort, mode)

    /** Where it runs, when that isn't the app's own. */
    val placeText: String?
        get() = when (surface) {
            LAUNCHED -> null
            "terminal" -> tr("Mac Terminal")
            "desktop" -> tr("Mac desktop app")
            else -> surface
        }

    companion object {
        const val ACTIVE = "active"
        const val CLOSED = "closed"
        const val LAUNCHED = "launched"

        /** Where a launched conversation is, of the ones this version knows. */
        private val places = setOf("daemon", "releasing", "released", "mac", "leftover")

        fun of(o: JsonObject): SessionSummary? {
            val launch = o.obj("launch") ?: JsonObject(emptyMap())
            val runs = LaunchSettings.checked(launch)
            return SessionSummary(
                id = o.str("id") ?: return null,
                agent = o.str("agent").orEmpty(),
                cwd = o.str("cwd").orEmpty(),
                label = o.str("label"),
                title = o.str("title"),
                surface = o.str("surface").orEmpty(),
                rc = o.isOn("rc"),
                status = o.str("status").orEmpty(),
                turn = o.str("turn").orEmpty(),
                turnGen = o.long("turn_gen"),
                aside = o.isOn("aside"),
                queue = o.int("queue") ?: 0,
                attachHint = launch.str("attach_hint"),
                held = launch.str("held")?.takeIf { it in places },
                mac = AtMac.of(launch.obj("mac")),
                archived = launch.isOn("archived"),
                launchId = launch.str("id"),
                settings = LaunchSettings.of(launch.obj("settings")),
                model = runs.model,
                effort = runs.effort,
                mode = runs.mode,
                restarting = launch.isOn("restarting"),
                restartReason = launch.str("restart_reason"),
                background = o.objects("background").mapNotNull {
                    BackgroundTask(
                        it.str("id") ?: return@mapNotNull null, it.str("kind").orEmpty(),
                        it.str("description").orEmpty(), it.str("agent_type"), it.str("by"),
                    )
                },
                subagents = o.objects("subagents").mapNotNull {
                    Subagent(it.str("id") ?: return@mapNotNull null, it.str("agent_type"))
                },
                turnAtMac = o.isOn("turn_at_mac"),
            )
        }
    }
}

/** An approval request (`approval.requested`). */
data class ApprovalRequest(
    val n: Long,
    val tool: String,
    val summary: String,
    val input: JsonElement,
    /** What Allow for this session adds. */
    val sessionRules: JsonElement?,
    val sessionRulesPartial: Boolean,
    val diff: String?,
    val diffPartial: Boolean,
    val diffDetail: JsonObject?,
    val command: String?,
    val cwd: String?,
    val options: List<String>,
    val waitUntil: Long,
    val displayable: Boolean,
    val digest: String?,
    /** What is shown of it is all that was sent ([readsBack]). */
    val exact: Boolean,
) {
    /** It runs in a directory outside [project], by the parts of the paths as written. */
    fun runsOutside(project: String?): Boolean {
        if (cwd == null || project.isNullOrEmpty()) return false
        fun parts(path: String): List<String> {
            val out = mutableListOf<String>()
            for (part in path.split('/')) {
                when (part) {
                    "", "." -> {}
                    ".." -> out.removeLastOrNull()
                    else -> out += part
                }
            }
            return out
        }
        val dir = parts(project)
        return parts(cwd).take(dir.size) != dir
    }
}

/** An entry of a session's log, or a host-wide one, with [s] empty. */
data class Event(val s: String, val seq: Long, val at: Long, val body: Body) {
    sealed interface Body

    data class SessionUpdated(val summary: SessionSummary) : Body

    data class SessionConnected(val by: String) : Body

    data class SessionDisconnected(val by: String, val reason: MacText) : Body

    data class MessageUser(
        val origin: String,
        val commandId: String?,
        val text: String,
        val attachments: List<Attachment>,
        val command: PromptCommand?,
    ) : Body

    data class MessageAssistant(val final: Boolean, val markdown: String, val files: List<NamedFile>) : Body

    data class ToolStarted(
        val id: String?,
        val name: String,
        val summary: String,
        val input: JsonElement,
        val diff: String?,
        val diffDetail: JsonObject?,
    ) : Body

    data class ToolFinished(
        val id: String?,
        val ok: Boolean,
        val excerpt: String?,
        val image: Attachment?,
        /** How it went isn't known. */
        val lost: Boolean,
    ) : Body

    data class ApprovalRequested(val request: ApprovalRequest) : Body

    data class ApprovalResolved(val n: Long, val decision: String) : Body

    data class LaunchUpdated(val launch: Launch) : Body

    data class TurnUpdated(val state: String, val generation: Long) : Body

    data class PromptStateChanged(
        val commandId: String,
        val state: String,
        val reason: MacText?,
        val position: Int?,
        /** What a queued instruction says, the first time. */
        val queued: Queued?,
    ) : Body

    data class Queued(val text: String, val partial: Boolean, val images: Int, val command: PromptCommand?)

    data class Notice(
        val level: String,
        val code: String,
        val text: MacText,
        val launch: String?,
        val command: String?,
    ) : Body

    /** What a command the Mac ran said. [format] is null for Markdown, `diff`, or another for plain text. */
    data class CommandOutput(
        val commandId: String?,
        val name: String,
        val args: String?,
        val text: String,
        val format: String?,
    ) : Body

    data class SideUpdated(val update: SideUpdate) : Body

    data object Unknown : Body

    companion object {
        fun of(o: JsonObject, json: String): Event? {
            val body = runCatching { body(o, json) }.getOrNull() ?: Unknown
            return Event(o.str("s") ?: return null, o.long("seq") ?: return null, o.long("at") ?: 0, body)
        }

        private fun body(o: JsonObject, json: String): Body? = when (o.str("kind")) {
            "session.updated" -> SessionSummary.of(o)?.let(::SessionUpdated)
            "session.connected" -> SessionConnected(o.str("by").orEmpty())
            "session.disconnected" ->
                SessionDisconnected(o.str("by").orEmpty(), MacText.of(o, "reason") ?: MacText("", o.obj("detail")))
            "message.user" -> MessageUser(
                o.str("origin").orEmpty(), o.str("command_id"), o.str("text")!!,
                o.objects("attachments").mapNotNull(Attachment::of), PromptCommand.of(o.obj("command")),
            )
            "message.assistant" -> MessageAssistant(
                o.isOn("final"), o.str("markdown")!!, o.objects("files").mapNotNull(NamedFile::of),
            )
            "tool.started" -> ToolStarted(
                o.str("tool_use_id"), o.str("name").orEmpty(), o.str("summary").orEmpty(), o["input"] ?: JsonNull,
                o.str("diff"), o.obj("diff_detail"),
            )
            "tool.finished" -> ToolFinished(
                o.str("tool_use_id"), o.isOn("ok"), o.str("excerpt"), Attachment.of(o.obj("image")), o.isOn("lost"),
            )
            "approval.requested" -> ApprovalRequested(
                ApprovalRequest(
                    n = o.long("n")!!,
                    tool = o.str("tool").orEmpty(),
                    summary = o.str("summary").orEmpty(),
                    input = o["input"] ?: JsonNull,
                    sessionRules = o["session_rules"]?.takeIf { it !is JsonNull },
                    sessionRulesPartial = o.isOn("session_rules_partial"),
                    diff = o.str("diff"),
                    diffPartial = o.isOn("diff_partial"),
                    diffDetail = o.obj("diff_detail"),
                    command = o.str("command"),
                    cwd = o.str("cwd"),
                    options = o.strings("options"),
                    waitUntil = o.long("wait_until") ?: 0,
                    displayable = o.isOn("displayable"),
                    digest = o.str("digest"),
                    exact = readsBack(json),
                ),
            )
            "approval.resolved" -> ApprovalResolved(o.long("n")!!, o.str("decision").orEmpty())
            "launch.updated" -> Launch.of(o)?.let(::LaunchUpdated)
            "turn.updated" -> TurnUpdated(o.str("state").orEmpty(), o.long("gen") ?: 0)
            "prompt.state" -> PromptStateChanged(
                o.str("command_id")!!, o.str("state").orEmpty(), MacText.of(o, "reason"), o.int("position"),
                o.str("text")?.let {
                    Queued(it, o.isOn("partial"), o.int("images") ?: 0, PromptCommand.of(o.obj("command")))
                },
            )
            "notice" -> Notice(
                o.str("level").orEmpty(), o.str("code").orEmpty(), MacText.of(o, "text") ?: MacText("", o.obj("detail")),
                o.str("launch"), o.str("command_id"),
            )
            "command.output" ->
                CommandOutput(o.str("command_id"), o.str("name")!!, o.some("args"), o.str("text")!!, o.str("format"))
            "side.updated" -> SideUpdate.of(o)?.let(::SideUpdated)
            else -> null
        }
    }
}

/** The Mac's answer to a command. */
data class CommandResult(
    val id: String?,
    val commandId: String,
    val ok: Boolean,
    val code: String? = null,
    val message: MacText? = null,
    val data: JsonObject? = null,
) {
    companion object {
        fun of(o: JsonObject): CommandResult? = CommandResult(
            o.str("id"), o.str("command_id").orEmpty(), o.bool("ok") ?: return null, o.str("code"),
            MacText.of(o, "message"), o.obj("data"),
        )
    }
}

/** How a question of a side chat stands (`side.updated`). */
data class SideUpdate(
    val side: String,
    val commandId: String,
    val state: String,
    val question: String?,
    val answer: String?,
    val reason: MacText?,
) {
    companion object {
        const val ASKING = "asking"
        const val ANSWERED = "answered"
        const val FAILED = "failed"
        const val CANCELLED = "cancelled"
        const val CLEARED = "cleared"

        fun of(o: JsonObject): SideUpdate? = SideUpdate(
            o.str("side") ?: return null,
            o.str("command_id") ?: return null,
            o.str("state")?.takeIf { it in setOf(ASKING, ANSWERED, FAILED, CANCELLED, CLEARED) } ?: return null,
            o.str("question"), o.str("answer"), MacText.of(o, "reason"),
        )
    }
}

data class Welcome(
    val name: String,
    val sideChat: Boolean,
    /** An instruction that waits in the queue can be cancelled ([Op.promptCancel]). */
    val promptCancel: Boolean,
    val sessions: List<SessionSummary>,
    val gaps: Map<String, String>,
    val launches: List<Launch>,
)

/** A message of the Mac's on the channel. */
sealed interface ServerMessage {
    data class Welcomed(val welcome: Welcome) : ServerMessage

    /** The replay is over: what comes before it is history, and later events are live. */
    data object CaughtUp : ServerMessage

    data class Happened(val event: Event) : ServerMessage

    data class Answered(val result: CommandResult) : ServerMessage

    /** The answer to a side question so far. */
    data class SidePartial(val s: String, val side: String, val commandId: String, val text: String) : ServerMessage

    companion object {
        fun of(json: String): ServerMessage? {
            val o = parseObject(json) ?: return null
            return when (o.str("t")) {
                "welcome" -> {
                    val host = o.obj("host") ?: return null
                    Welcomed(
                        Welcome(
                            host.str("name").orEmpty(), host.isOn("side_chat"), host.isOn("prompt_cancel"),
                            o.objects("sessions").mapNotNull(SessionSummary::of),
                            o.obj("gaps").orEmpty().mapNotNull { (k, v) -> (v as? JsonPrimitive)?.let { k to it.content } }.toMap(),
                            o.objects("launches").mapNotNull(Launch::of),
                        ),
                    )
                }
                "caught_up" -> CaughtUp
                "event" -> Event.of(o, json)?.let(::Happened)
                "result" -> CommandResult.of(o)?.let(::Answered)
                "side.partial" -> SidePartial(
                    o.str("s") ?: return null, o.str("side") ?: return null, o.str("command_id") ?: return null,
                    o.str("text") ?: return null,
                )
                else -> null
            }
        }
    }
}
