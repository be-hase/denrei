package dev.hsbrysk.denrei.model

import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.hsbrysk.denrei.tr
import java.text.BreakIterator
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject

/** The sections of the session list. */
enum class Section {
    NEEDS_YOU, RUNNING, IDLE, ENDED;

    val title: String
        get() = when (this) {
            NEEDS_YOU -> tr("Needs You")
            RUNNING -> tr("Running")
            IDLE -> tr("Idle")
            ENDED -> tr("Ended")
        }
}

/** An instruction as it goes to the Mac. Sent again unchanged, it keeps its command, so it runs once. */
data class PromptAttempt(
    val text: String,
    val attachments: List<String>,
    val command: PromptCommand?,
    val commandId: String,
    val sentAt: Long,
) {
    companion object {
        fun of(o: JsonObject) = PromptAttempt(
            o.str("text").orEmpty(), o.strings("attachments"), PromptCommand.of(o.obj("command")),
            o.str("command_id").orEmpty(), o.long("sent_at") ?: 0,
        )
    }
}

/** Send Again asked for an instruction's row: the composer sends its text. */
data class ResendRequest(val commandId: String, val text: String, val command: PromptCommand?)

sealed interface CommandsState {
    data object NotLoaded : CommandsState

    data object Loading : CommandsState

    data object Loaded : CommandsState

    /** The Mac is too old to list them. */
    data object Unsupported : CommandsState

    data class Failed(val why: String) : CommandsState

    companion object {
        fun of(e: JsonElement): CommandsState = when (e.text) {
            null -> Failed((e as JsonObject).str("failed").orEmpty())
            "loading" -> Loading
            "loaded" -> Loaded
            "unsupported" -> Unsupported
            else -> NotLoaded
        }
    }
}

/**
 * What the app shows of one session. What the Mac says and what the user does go to the core in Rust,
 * which has the rules (`daemon/crates/denrei-app`); this is what it answered, for the screens.
 */
class SessionModel(summary: SessionSummary, val host: HostConnection) {
    val id = summary.id
    var summary by mutableStateOf(summary)
        private set
    var section by mutableStateOf(Section.IDLE)
        private set

    /**
     * What a launched session runs with, chosen or not; nothing while its conversation is open at the
     * Mac, which has settings of its own.
     */
    var runs by mutableStateOf(LaunchSettings())
        private set

    /** The model the last reply came from, or it runs with. Null until the agent says, and from a Mac that doesn't. */
    var replying by mutableStateOf<String?>(null)
        private set

    /** What a device may do with it, and is told of that. */
    var may by mutableStateOf(May())
        private set
    private val rows = mutableStateListOf<TimelineItem>()
    val items: List<TimelineItem> get() = rows
    private var laid by mutableStateOf(listOf<Laid>())

    /** How [items] are laid out. */
    val entries: List<TimelineEntry> by derivedStateOf { Laid.entries(laid, rows.toList()) }

    /** The latest final reply that came live: read aloud when that is on. */
    var latestReply by mutableStateOf<Pair<String, String>?>(null)
        private set

    /** The images of the instruction being written. */
    val images = ImageDraft()
    val side = SideChat(::did)
    val copy = CopyInProgress { what, fields -> did(what, *fields) }

    /** The approval's card as the user has it, kept while the lock or a turn of the device closes it. */
    var card: Any? = null

    /** The latest turn was stopped, and none has begun since. */
    var turnStopped by mutableStateOf(false)
        private set

    /** Instructions not yet delivered, the latest last. */
    var pending by mutableStateOf(listOf<PendingPrompt>())
        private set

    /** Sent or about to be, with no answer yet: any may have reached the Mac. */
    var unanswered by mutableStateOf(listOf<PromptAttempt>())
        private set
    var resendRequest by mutableStateOf<ResendRequest?>(null)
    private var dropped = setOf<String>()
    private var imagesBack = setOf<String>()

    /** The open approval, if any (only the latest can be answered). */
    var approval by mutableStateOf<ApprovalRequest?>(null)
        private set

    /**
     * Between a welcome and its `caught_up`. The welcome says only whether an approval is open, not
     * which: until the replay is over, one kept from before shows but can't be answered.
     */
    var catchingUp by mutableStateOf(false)
        private set
    private var written by mutableStateOf("")

    /** Unsent text in the composer. */
    var draft: String
        get() = written
        set(value) {
            if (value != written) did("write", "text" to value)
        }
    var lastSeq = 0L
        private set
    var lastActivity by mutableStateOf(0L)
        private set

    /** The latest assistant line, for the session list. */
    var lastLine by mutableStateOf<String?>(null)
        private set

    /** The slash commands it offers, the app's own among them. */
    var commands by mutableStateOf(listOf<SlashCommand>())
        private set

    /** Any of the session's own is known. */
    var commandsKnown by mutableStateOf(false)
        private set
    var commandsState by mutableStateOf<CommandsState>(CommandsState.NotLoaded)
        private set
    private var typedAs by mutableStateOf<JsonObject?>(null)

    /** What the draft says of commands; null while it begins as none does. */
    val typed by derivedStateOf { typedAs?.let { TypedCommand.of(it, commands) } }

    /** The user's name for it, else the agent's title, else its conversation's or its latest instruction. */
    var title by mutableStateOf("")
        private set

    /** The name of the directory it runs in; in a worktree an agent made, of the repository's. */
    var directory by mutableStateOf("")
        private set

    // The turn

    /** What the running turn is doing; null while none runs. */
    var activity by mutableStateOf<Activity?>(null)
        private set

    /** Since when, by the Mac's clock, or when this device first saw it run. */
    var activitySince by mutableStateOf<Long?>(null)
        private set
    var turnRuns by mutableStateOf(false)
        private set

    /** The timeline ends with the row of the tool running: what [activity] says is on screen just above. */
    var toolShownLast by mutableStateOf(false)
        private set

    /** A turn runs that Stop ends. */
    var stoppable by mutableStateOf(false)
        private set

    /** It was started in a terminal at the Mac: Stop ends it there, so it asks first. */
    var stopsAtMac by mutableStateOf(false)
        private set
    private var stopGen: Long? = null

    /** Stop, for the turn shown now. */
    val stop get() = Op.turnStop(id, stopGen)

    /** The core has it do [what]: its answer, with what changed shown. */
    private fun did(what: String, vararg fields: Pair<String, Any?>): JsonElement? = host.did(id, what, *fields)

    // The approval

    val approvalActionable get() = approval != null && !catchingUp

    /** [request] is still the open approval, and can be answered. */
    fun canAnswer(request: ApprovalRequest) =
        approvalActionable && approval?.n == request.n && approval?.digest == request.digest

    // Instructions

    /** What the composer has, as it is sent. */
    fun instruction(): Instruction = Instruction.of(did("instruction") as JsonObject)

    /** The command for this instruction: the unanswered one if it is the same, else a new one. */
    fun attempt(text: String, attachments: List<String>, command: PromptCommand? = null): PromptAttempt =
        PromptAttempt.of(did("attempt", "text" to text, "attachments" to attachments, "command" to command?.json) as JsonObject)

    /** Answered, or never handed to the channel: a new instruction from now on. */
    fun settled(attempt: PromptAttempt) {
        did("settled", "id" to attempt.commandId)
    }

    fun awaits(attempt: PromptAttempt) = attempt in unanswered

    /**
     * The same instruction among those that were unanswered ([before]) as Send was tapped, if the Mac
     * has been seen to have it since: sending it now would run it twice.
     */
    fun seenSince(before: List<PromptAttempt>, text: String, attachments: List<String>, command: PromptCommand? = null) =
        before.find { it.text == text && it.attachments == attachments && it.command == command && !awaits(it) }

    /**
     * Handed to the channel. Until it is delivered, it shows at the end of the timeline; its text is
     * kept a while, for the composer to have it back if the Mac drops it. [draft] is the composer's text,
     * of which a slash command's is made.
     */
    fun handedOver(attempt: PromptAttempt, draft: String = attempt.text) {
        did(
            "handed_over", "id" to attempt.commandId, "text" to attempt.text, "attachments" to attempt.attachments,
            "command" to attempt.command?.json, "draft" to draft,
        )
    }

    /** The Mac refused it in its result: the composer keeps it and says why, so no row shows it. */
    fun refused(attempt: PromptAttempt) {
        did("refused", "id" to attempt.commandId)
    }

    /**
     * Whether the Mac got it isn't known. [draft] and [images] are what the composer sent. False when what
     * the Mac said of it came first: it has it, and this changes nothing.
     */
    fun unanswered(attempt: PromptAttempt, draft: String = "", images: ImageDraft.Uploaded? = null): Boolean =
        did("unanswered", "id" to attempt.commandId, "draft" to draft, "images" to images?.chips).isTrue

    /** The Mac can take an instruction out of its queue. */
    var cancelsPrompts by mutableStateOf(false)
        private set

    /** The instructions Cancel was tapped for, while the Mac hasn't answered. */
    var cancelling by mutableStateOf(setOf<String>())
        private set

    fun cancelBegan(commandId: String) {
        did("cancel_began", "id" to commandId)
    }

    fun cancelAnswered(commandId: String) {
        did("cancel_answered", "id" to commandId)
    }

    /** The Mac dropped it: its words went back into the composer. */
    fun wasDropped(commandId: String) = commandId in dropped

    /** Its images are in the composer again, to be sent anew. */
    fun hasImagesBack(commandId: String) = commandId in imagesBack

    fun requestResend(item: TimelineItem) {
        val text = (item.kind as? TimelineItem.User)?.text ?: return
        if (item.failure?.resendable == true) resendRequest = ResendRequest(item.commandId!!, text, item.command)
    }

    /** The composer sends it: the old row goes, and the new one counts its failures. */
    fun resending(request: ResendRequest) {
        resendRequest = null
        did("resending", "id" to request.commandId, "text" to request.text)
    }

    // Slash commands

    /** Whether the Mac is to be asked for them, which goes out then. [old]: only if there are none, or they are old. */
    fun loadsCommands(old: Boolean): Boolean = did("load_commands", "old" to old).isTrue

    fun commandsListed(data: JsonObject?) {
        did("commands_listed", "data" to (data ?: JsonObject(emptyMap())))
    }

    /** The Mac is too old to list them. */
    fun commandsUnsupported() {
        did("commands_unsupported")
    }

    fun commandsFailed(why: String) {
        did("commands_failed", "why" to why)
    }

    /**
     * Command [name] goes out, taken from the composer: the id to send it by. One whose answer never
     * came may have reached the Mac, so the same sent again a moment later has the same id.
     */
    fun sending(name: String, args: String): String = did("sending", "name" to name, "args" to args).text ?: UuidV7.make()

    fun commandTaken(id: String) {
        did("command_taken", "id" to id)
    }

    /** It didn't go through: its words are back in the composer. */
    fun commandFailed(id: String, refused: Boolean) {
        did("command_failed", "id" to id, "refused" to refused)
    }

    /** The line that says a command runs, until what it says comes, or it fails. */
    fun runningNotice(name: String, command: String) {
        did("running_notice", "name" to name, "id" to command)
    }

    // The timeline

    /** Something the app itself says there. */
    fun notice(text: String, level: String = Level.INFO) {
        did("notice", "text" to text, "level" to level)
    }

    /** The last final reply's Markdown, or the latest text of a turn that hasn't given one. */
    val lastReply: String?
        get() {
            val replies = items.asReversed().asSequence().mapNotNull { it.kind as? TimelineItem.Assistant }
            return (replies.find { it.final } ?: replies.firstOrNull())?.markdown
        }

    val imageIds: List<String>
        get() = items.flatMap {
            when (val kind = it.kind) {
                is TimelineItem.User -> kind.attachments.map(Attachment::id)
                is TimelineItem.Tool -> listOfNotNull(kind.image?.id)
                else -> emptyList()
            }
        }

    /** [ids]: the tool calls whose details show, and the folds that are open. The calls don't fold away from under the reader. */
    fun opens(ids: Set<String>) {
        did("opens", "ids" to ids.toList())
    }

    /** What the Mac answered to new settings: said here only when no notice of the Mac's says it. */
    fun settingsAnswered(message: MacText?) {
        if (message != null && message.code !in setOf("claude_settings_taken", "claude_settings_later", "next_turn")) {
            notice(message.userText)
        }
    }

    // What the core says

    /** Takes what changed. */
    internal fun take(change: JsonObject) {
        change.obj("set")?.forEach { (field, value) -> set(field, value) }
        change.objects("rows").forEach(::row)
        change.objects("layout").takeIf { it.isNotEmpty() }?.let { splices ->
            val now = laid.toMutableList()
            for (splice in splices) {
                val at = splice.int("at") ?: 0
                now.subList(at, at + (splice.int("gone") ?: 0)).clear()
                now.addAll(at, splice.list("then").orEmpty().map(Laid::of))
            }
            laid = now
        }
        change.obj("images")?.let { said ->
            images.clear(ImageDraft.Uploaded(emptyList(), said.strings("clear").toSet()))
            if (said.isOn("forget")) images.forgetUploads()
            said.strings("put_back").takeIf { it.isNotEmpty() }?.let { images.putBack(it, host) }
            images.take(host.launching.written(said.strings("take")), host)
        }
    }

    private fun set(field: String, value: JsonElement) {
        fun list() = (value as? JsonArray).orEmpty()
        fun objects() = list().filterIsInstance<JsonObject>()
        fun texts() = list().mapNotNull { it.text }
        when (field) {
            "summary" -> SessionSummary.of(value as JsonObject)?.let { summary = it }
            "section" -> section = Section.valueOf(value.text!!.uppercase())
            "may" -> may = May.of(value as JsonObject)
            "runs" -> runs = LaunchSettings.of(value as JsonObject)
            "replying" -> replying = value.text
            "title" -> title = title(value as? JsonObject)
            "directory" -> directory = value.text.orEmpty()
            "activity" -> activity = Activity.of(value)
            "activity_since" -> activitySince = value.number
            "tool_shown_last" -> toolShownLast = value.isTrue
            "turn_runs" -> turnRuns = value.isTrue
            "turn_stopped" -> turnStopped = value.isTrue
            "stoppable" -> stoppable = value.isTrue
            "stops_at_mac" -> stopsAtMac = value.isTrue
            "stop_gen" -> stopGen = value.number
            "catching_up" -> catchingUp = value.isTrue
            "approval" -> approval = (value as? JsonObject)?.let(ApprovalRequest::of)
            "draft" -> written = value.text.orEmpty()
            "pending" -> pending = objects().map(PendingPrompt::of)
            "unanswered" -> unanswered = objects().map(PromptAttempt::of)
            "cancels" -> cancelsPrompts = value.isTrue
            "cancelling" -> cancelling = texts().toSet()
            "dropped" -> dropped = texts().toSet()
            "images_back" -> imagesBack = texts().toSet()
            "latest_reply" -> latestReply = texts().takeIf { it.size == 2 }?.let { (row, markdown) -> row to markdown }
            "last_line" -> lastLine = value.text
            "last_seq" -> lastSeq = value.number ?: 0
            "last_activity" -> lastActivity = value.number ?: 0
            "copy" -> copy.set(value as JsonObject)
            "commands" -> commands = objects().map(SlashCommand::of)
            "commands_known" -> commandsKnown = value.isTrue
            "commands_state" -> commandsState = CommandsState.of(value)
            "typed" -> typedAs = value as? JsonObject
            else -> side.set(field, value)
        }
    }

    /** One change of the rows: they are the core's, at the same places. */
    private fun row(change: JsonObject) {
        val (what, value) = change.entries.first()
        fun at() = (value as JsonArray)[0].number!!.toInt()
        fun with() = (value as JsonArray)[1] as JsonObject
        when (what) {
            "add" -> rows += TimelineItem.of(value as JsonObject, id)
            "set" -> rows[at()] = TimelineItem.of(with(), id)
            "tool" -> rows[at()] = rows[at()].let { it.copy(kind = (it.kind as TimelineItem.Tool).ended(with())) }
            "fate" -> rows[at()] = rows[at()].fared(with())
            "remove" -> rows.removeAt(value.number!!.toInt())
            "drop" -> rows.removeRange(0, value.number!!.toInt())
        }
    }

    companion object {
        internal const val CLAUDE_WORKTREES = "/.claude/worktrees/"
        internal const val CODEX_WORKTREES = "/.codex/worktrees/"

        /** What a session is called, as the core says. */
        internal fun title(o: JsonObject?): String = o?.str("text").orEmpty().let { if (o?.isOn("long") == true) cut(it) else it }

        /** An instruction's line as a title. By characters as they are seen: an emoji isn't cut in two. */
        private fun cut(line: String): String {
            val ends = BreakIterator.getCharacterInstance().apply { setText(line) }
            val end = ends.next(80)
            return if (end == BreakIterator.DONE || end == line.length) line else line.take(end) + "…"
        }

        /**
         * The directory [cwd] stands for, and whether it is in a worktree an agent made. Claude Code
         * makes one in the repository, under a made-up name: the same place in the repository then.
         * Codex's is named after the repository already.
         */
        fun home(cwd: String): Pair<String, Boolean> {
            if (CLAUDE_WORKTREES !in cwd) return cwd to (CODEX_WORKTREES in cwd)
            val below = cwd.substringAfter(CLAUDE_WORKTREES).dropWhile { it != '/' }
            return cwd.substringBefore(CLAUDE_WORKTREES) + below to true
        }

        /** The name Claude Code made up for the worktree [cwd] is in. */
        fun worktreeName(cwd: String): String? =
            if (CLAUDE_WORKTREES in cwd) cwd.substringAfter(CLAUDE_WORKTREES).substringBefore('/') else null
    }
}
