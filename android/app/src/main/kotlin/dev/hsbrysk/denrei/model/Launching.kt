package dev.hsbrysk.denrei.model

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.hsbrysk.denrei.tr
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import kotlinx.coroutines.delay
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject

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

    /** The past conversation it goes on with, for the form to pick again. */
    val past: PastConversation?
        get() = resume?.let {
            // Still open at the Mac, until the Mac lists it as it is now.
            val mac = AtMac(if (read) AtMac.UNKNOWN else "codex", AtMac.UNKNOWN, copy = !read, read = read)
                .takeIf { copy || draft != null }
            PastConversation(it, resumeTitle, null, false, mac != null, mac)
        }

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
    val commandId: String = UuidV7.make(),
    /** When the user asked for it: a retry too late is refused as stale. */
    val sentAt: Long = System.currentTimeMillis(),
) {
    val json get() = jsonOf("request" to request.json, "command" to commandId, "at" to sentAt)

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
    val refusal: String? = null,
    /** What was refused, to put back in the form. */
    val request: LaunchRequest? = null,
    /** Refused for its images: put back, they are uploaded anew. */
    val attachmentsRefused: Boolean = false,
) {
    val json
        get() = jsonOf(
            "command" to commandId, "launch" to launch, "refusal" to refusal, "request" to request?.json,
            "attachments_refused" to attachmentsRefused,
        )

    companion object {
        fun of(o: JsonObject?): SettledLaunch? = SettledLaunch(
            o?.str("command") ?: return null, o.str("launch"), o.str("refusal"), LaunchRequest.of(o.obj("request")),
            o.isOn("attachments_refused"),
        )
    }
}

/** A host-wide notice: about a launch with no session. */
data class HostNotice(val id: Long, val level: String, val text: String, val launch: String?) {
    companion object {
        /** As the core gives it. */
        fun of(o: JsonObject) = HostNotice(o.long("id") ?: 0, o.str("level").orEmpty(), o["text"].said(), o.str("launch"))
    }
}

/** A past conversation of an agent in a directory, as `launch.history` lists it. */
data class PastConversation(
    /** What `resume` is sent as. */
    val id: String,
    val title: String?,
    val updated: Long?,
    /** It may be running, in denrei or at the Mac: it can't be resumed until it ends. */
    val running: Boolean,
    val atMac: Boolean,
    /** With [atMac]: what has it there. Null from a Mac that doesn't say. */
    val mac: AtMac?,
) {
    /** Nothing has it, the Mac can close the terminal that does, or it can be read here. */
    val available get() = !running && !atMac || mac?.hold != null || mac?.opens == true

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
        fun of(o: JsonObject): PastConversation? = PastConversation(
            o.some("id") ?: return null, o.str("title")?.trim()?.takeIf { it.isNotEmpty() },
            o.long("updated_at")?.takeIf { it > 0 }, o.isOn("running"), o.isOn("at_mac"), AtMac.of(o.obj("mac")),
        )
    }
}

/** A page of a list, with the cursor of the next one. */
data class Page<T>(val items: List<T>, val cursor: String?)

/**
 * The past conversations of the directory picked in New Session. Only the latest request's answer
 * is used.
 */
class PastList {
    var list by mutableStateOf(listOf<PastConversation>())
        private set
    private var cursor by mutableStateOf<String?>(null)
    var loading by mutableStateOf(false)
        private set
    var error by mutableStateOf<String?>(null)
        private set

    /** The Mac doesn't list past conversations. */
    var unsupported by mutableStateOf(false)
        private set
    private var latest = 0
    val more get() = cursor != null

    fun clear() {
        latest += 1
        list = emptyList()
        cursor = null
        loading = false
        error = null
    }

    /**
     * The first page, or with [more] the next. While a page brings nothing new that [shows], the one
     * after it is asked for too, up to a few of them.
     */
    suspend fun load(more: Boolean, shows: (PastConversation) -> Boolean, ask: suspend (String?) -> Page<PastConversation>) {
        if (!more) clear()
        if (unsupported || more && cursor == null) return
        latest += 1
        val asked = latest
        loading = true
        error = null
        try {
            repeat(PAGES) {
                val from = cursor
                try {
                    val page = ask(from)
                    if (asked != latest) return
                    // A page may repeat one the list has, if the Mac's list changed in between.
                    val new = page.items.filter { c -> list.none { it.id == c.id } }
                    list = list + new
                    cursor = page.cursor
                    if (page.cursor == null || page.cursor == from || new.any(shows)) return
                } catch (e: Trouble) {
                    if (asked != latest) return
                    val code = (e as? CommandFailed)?.code
                    when {
                        code == "unsupported" -> unsupported = true
                        // The Mac no longer takes the cursor: the list from the start.
                        code == "bad_request" && from != null -> {
                            list = emptyList()
                            cursor = null
                            return@repeat
                        }
                        else -> error = e.userText
                    }
                    return
                }
            }
        } finally {
            if (asked == latest) loading = false
        }
    }

    private companion object {
        const val PAGES = 10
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
    var error by mutableStateOf<String?>(null)
        private set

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
    fun failed(error: Trouble, why: String?) {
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
        error = o["error"]?.takeIf { it !is JsonNull }?.said()
    }
}

/**
 * The command a request is sent with. Sent again unchanged while it has no answer, it keeps its id,
 * so the Mac starts nothing more. Once refused, a try again is a new command.
 */
class Attempts {
    private var last: Pair<LaunchRequest, String>? = null

    fun commandId(request: LaunchRequest): String =
        last?.takeIf { it.first.same(request) }?.second ?: UuidV7.make().also { last = request to it }

    fun failed(error: Throwable) {
        if (error is CommandFailed) over()
    }

    private fun over() {
        last = null
    }
}

/** What has the conversation of an ended session at the Mac, for the Resume sheet. */
class ResumeHold {
    var atMac by mutableStateOf(false)
        private set
    var mac by mutableStateOf<AtMac?>(null)
        private set

    /** The Mac said what has it, or that nothing does. */
    var known by mutableStateOf(false)
        private set

    /** Looks for conversation [id] now, and again for as long as something at the Mac has it. */
    suspend fun follow(id: String, ask: suspend (String?) -> Page<PastConversation>) {
        do {
            look(id, ask)
            delay(5000)
        } while (atMac)
    }

    private suspend fun look(id: String, ask: suspend (String?) -> Page<PastConversation>) {
        var cursor: String? = null
        repeat(5) {
            val page = try {
                ask(cursor)
            } catch (_: Trouble) {
                return
            }
            page.items.find { it.id == id }?.let {
                atMac = it.atMac
                mac = it.mac
                known = true
                return
            }
            cursor = page.cursor?.takeIf { it != cursor } ?: return
        }
    }
}

// Where a conversation is

/** What a list says of a conversation something at the Mac has. */
fun atMacLabel(mac: AtMac?): String {
    val working = mac?.working == true
    return when {
        mac != null && mac.place in setOf("codex_app", "codex") -> when {
            mac.app != null -> if (working) tr("Working in the %@ App", mac.app) else tr("Open in the %@ App", mac.app)
            else -> if (working) tr("Working in Another Codex") else tr("Open in Another Codex")
        }
        mac?.state == AtMac.WAITING -> tr("Waiting at the Mac")
        working -> tr("Working at the Mac")
        else -> tr("Open at the Mac")
    }
}

/** What has it at the Mac; null when nothing does, and from a Mac that doesn't say. */
val SessionModel.atMac get() = summary.mac.takeIf { summary.held == "mac" }

/** The other Codex at the Mac that has its thread. */
val SessionModel.elsewhere get() = summary.mac.takeIf { may.copy }

fun conversationStays(resumable: Boolean): String = if (resumable) {
    tr("The conversation stays, and you can resume it at any time.")
} else {
    tr("The conversation stays, and you can continue it at the Mac.")
}

/**
 * The settings Resume starts from: those it last ran with, Default for each it left to the agent. Never
 * another session's: one may allow more than this one did.
 */
fun SessionModel.resumeSettings(host: HostConnection): SettingsDraft {
    val agent = summary.agent
    return SettingsDraft.of(agent, summary.settings, null, host.models[agent].orEmpty(), host.modes[agent])
        .copy(runs = summary.runs, continues = true)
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
