package dev.hsbrysk.denrei.model

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.hsbrysk.denrei.core.SessionCore
import dev.hsbrysk.denrei.tr
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import kotlinx.coroutines.delay
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

// Launching and resuming sessions from this device (docs/spec/05-protocol.md#launching).

/** What New Session sends. [of] makes one. */
data class LaunchRequest(
    val agent: String,
    val candidate: LaunchCandidate,
    val worktree: Boolean = false,
    val prompt: String = "",
    /** The images uploaded for the first prompt. */
    val attachments: List<String> = emptyList(),
    val settings: LaunchSettings = LaunchSettings(),
    /** The agent's conversation to go on with, in place of a new one. */
    val resume: String? = null,
    /** With [resume]: what the Mac does about a terminal there that has it open. */
    val takeOver: TakeOver? = null,
    /** With [resume]: goes on in a copy of it. */
    val copy: Boolean = false,
    /** With [resume]: opens it as it is at the Mac, to be read. */
    val read: Boolean = false,
    /** Its title, to show when the request is put back in the form; the Mac isn't sent it. */
    val resumeTitle: String? = null,
    /** Written in the form for a conversation opened to be read: it goes to its session's composer. */
    val draft: String? = null,
) {
    /** The same launch: what the Mac is sent is equal. */
    fun same(other: LaunchRequest) = sent == other.sent

    private val sent
        get() = copy(candidate = LaunchCandidate("", candidate.path, 0, false), resumeTitle = null, draft = null)

    val json: JsonObject
        get() = jsonOf(
            "agent" to agent, "path" to candidate.path, "name" to candidate.name, "git" to candidate.git,
            "worktree" to worktree, "prompt" to prompt, "attachments" to attachments, "model" to settings.model,
            "effort" to settings.effort, "mode" to settings.mode, "resume" to resume, "hold" to takeOver?.hold,
            "interrupt" to takeOver?.interrupt, "when_idle" to takeOver?.whenIdle, "copy" to copy, "read" to read,
            "title" to resumeTitle, "draft" to draft,
        )

    companion object {
        fun of(o: JsonObject?): LaunchRequest? {
            val path = o?.some("path") ?: return null
            return LaunchRequest(
                o.str("agent") ?: return null, LaunchCandidate(o.str("name") ?: fileName(path), path, 0, o.isOn("git")),
                o.isOn("worktree"), o.str("prompt").orEmpty(), o.strings("attachments"), LaunchSettings.of(o), o.str("resume"),
                o.str("hold")?.let { TakeOver(it, o.isOn("interrupt"), o.isOn("when_idle")) }, o.isOn("copy"), o.isOn("read"),
                o.str("title"), o.str("draft"),
            )
        }
    }
}

/**
 * A launch sent whose answer didn't come: sent again with the same command, it starts nothing twice.
 * Kept for each Mac across restarts of the app.
 */
data class UnansweredLaunch(
    val request: LaunchRequest,
    val commandId: String,
    /** When the user asked for it: a retry too late is refused as stale. */
    val sentAt: Long,
) {
    companion object {
        fun of(o: JsonObject?): UnansweredLaunch? {
            val request = LaunchRequest.of(o?.obj("request")) ?: return null
            return UnansweredLaunch(request, o?.str("command") ?: return null, o.long("at") ?: 0)
        }
    }
}

/** How the unanswered launch was settled after its wait was given up: for New Session to show. */
data class SettledLaunch(
    val commandId: String,
    /** The launch, if the Mac took it. */
    val launch: String? = null,
    private val refused: JsonElement? = null,
    /** What was refused, to put back in the form. */
    val request: LaunchRequest? = null,
    /** Refused for its images: put back, they are uploaded anew. */
    val attachmentsRefused: Boolean = false,
) {
    val refusal: String? get() = refused.saidIfAny()

    companion object {
        fun of(o: JsonObject?): SettledLaunch? = SettledLaunch(
            o?.str("command") ?: return null, o.str("launch"), o["refusal"], LaunchRequest.of(o.obj("request")),
            o.isOn("attachments_refused"),
        )
    }
}

/** A host-wide notice: about a launch with no session. */
data class HostNotice(val id: Long, val level: String, private val said: JsonElement?, val launch: String?) {
    val text: String get() = said.said()

    companion object {
        /** As the core gives it. */
        fun of(o: JsonObject) = HostNotice(o.long("id") ?: 0, o.str("level").orEmpty(), o["text"], o.str("launch"))
    }
}

/** A past conversation of an agent in a directory, as `launch.history` lists it. */
data class PastConversation(
    /** What `resume` is sent as. */
    val id: String,
    val title: String?,
    val updated: Long?,
    /** Nothing has it, the Mac can close the terminal that does, or it can be read here. */
    val available: Boolean,
    val atMac: Boolean,
    /** With [atMac]: what has it there. Null from a Mac that doesn't say. */
    val mac: AtMac?,
    private val use: JsonElement?,
) {
    /** Where it is in use. */
    val says: String? get() = use.saidIfAny()

    /** Its title as it is shown. */
    val name: String get() = title ?: tr("Untitled conversation")

    enum class Day { TODAY, YESTERDAY, EARLIER }

    fun day(today: LocalDate = LocalDate.now(), zone: ZoneId = ZoneId.systemDefault()): Day {
        val day = updated?.let { Instant.ofEpochMilli(it).atZone(zone).toLocalDate() }
        return when {
            day == null || day < today.minusDays(1) -> Day.EARLIER
            day < today -> Day.YESTERDAY
            else -> Day.TODAY
        }
    }

    companion object {
        /** As the core gives it. */
        fun of(o: JsonObject) = PastConversation(
            o.str("id").orEmpty(), o.str("title"), o.long("updated"), o.isOn("available"), o.isOn("at_mac"), AtMac.of(o.obj("mac")),
            o["says"],
        )
    }
}

/** Those whose titles have every word of [query]: all, for none. */
fun List<PastConversation>.found(query: String): List<PastConversation> {
    if (isEmpty() || query.isBlank()) return this
    val found = SessionCore.ask("search", jsonOf("query" to query, "titles" to map { it.name })) as? JsonArray
    return zip(found.orEmpty()).filter { (_, found) -> found == JsonPrimitive(true) }.map { it.first }
}

/** The past conversations of the directory picked in New Session. */
data class PastList(
    val list: List<PastConversation> = emptyList(),
    val more: Boolean = false,
    val loading: Boolean = false,
    private val failure: JsonElement? = null,
) {
    val error: String? get() = failure.saidIfAny()

    companion object {
        /** As the core gives it. */
        fun of(o: JsonObject) =
            PastList(o.objects("list").map(PastConversation::of), o.isOn("more"), o.isOn("loading"), o["error"])
    }
}

/** Continue in a Copy, for a session's screen (docs/spec/07-ios-app.md#going-on-in-a-copy). [did]: has the core do it. */
class CopyInProgress(private val did: (String, Array<out Pair<String, Any?>>) -> JsonElement?) {
    /** A copy asked for, from when the request is handed to the channel. */
    class Sent(val commandId: String, val draft: String, val images: ImageDraft.Uploaded?) {
        internal val json get() = jsonOf("command" to commandId, "draft" to draft, "images" to images?.chips)
    }

    /** From the tap until the copy is there, or couldn't be made. */
    var starting by mutableStateOf(false)
        private set

    /** The launch of the copy that is there: its screen opens in place of this one's. */
    var opened by mutableStateOf<String?>(null)
        private set
    private var failure by mutableStateOf<JsonElement?>(null)
    val error: String? get() = failure.saidIfAny()

    private fun tell(what: String, vararg fields: Pair<String, Any?>) = did(what, fields)

    fun begin() {
        tell("copy_begin")
    }

    /** The command to send [request] with: the same one again while it has no answer. */
    fun command(request: LaunchRequest): String = tell("copy_command", "request" to request.json).text ?: UuidV7.make()

    fun sent(sent: Sent) {
        tell("copy_sent", *sent.json.map { it.toPair() }.toTypedArray())
    }

    /** The Mac took it, and makes it with [launch]. */
    fun taken(launch: String, sent: Sent) {
        tell("copy_taken", "launch" to launch, "sent" to sent.json)
    }

    /** It didn't go through; [why] is what the user is told. */
    fun failed(error: Trouble, why: JsonElement?) {
        val refused = error as? CommandFailed
        tell("copy_failed", "refused" to (refused != null), "attachments" to (refused?.code == "bad_attachment"), "why" to why)
    }

    fun openedSeen() {
        tell("copy_opened_seen")
    }

    fun errorSeen() {
        tell("copy_error_seen")
    }

    internal fun set(o: JsonObject) {
        starting = o.isOn("starting")
        opened = o.str("opened")
        failure = o["error"]
    }
}

// Where a conversation is

/** What a list says of a conversation something at the Mac has. */
fun atMacLabel(mac: AtMac?): String =
    SessionCore.ask("at_mac", jsonOf("place" to mac?.place, "state" to mac?.state, "app" to mac?.app)).said()

/** What has it at the Mac; null when nothing does, and from a Mac that doesn't say. */
val SessionModel.atMac get() = summary.mac.takeIf { summary.held == "mac" }

/** The other Codex at the Mac that has its thread. */
val SessionModel.elsewhere get() = summary.mac.takeIf { may.copy }

fun conversationStays(resumable: Boolean): String = if (resumable) {
    tr("The conversation stays, and you can resume it at any time.")
} else {
    tr("The conversation stays, and you can continue it at the Mac.")
}

/** What a resumption of it sends: its agent and directory, with [settings]. */
fun SessionModel.resumeRequest(
    settings: LaunchSettings,
    takeOver: TakeOver? = null,
    copy: Boolean = false,
    read: Boolean = false,
): LaunchRequest? = may.conversation?.let {
    LaunchRequest(
        summary.agent, LaunchCandidate(fileName(summary.cwd), summary.cwd, 0, false), settings = settings, resume = it,
        takeOver = takeOver, copy = copy, read = read,
    )
}
