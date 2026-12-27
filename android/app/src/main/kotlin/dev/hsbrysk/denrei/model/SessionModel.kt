package dev.hsbrysk.denrei.model

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.hsbrysk.denrei.tr
import java.text.BreakIterator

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

val SessionSummary.section: Section
    get() = when {
        // Closed, or not used from devices any more.
        closed || !rc -> Section.ENDED
        turn == Turn.AWAITING_APPROVAL -> Section.NEEDS_YOU
        turn == Turn.RUNNING || turn == Turn.STOPPING -> Section.RUNNING
        // A turn of what has it at the Mac, which isn't the session's.
        mac?.state == AtMac.WAITING -> Section.NEEDS_YOU
        mac?.state == AtMac.BUSY -> Section.RUNNING
        else -> Section.IDLE
    }

/** An instruction as it goes to the Mac. Sent again unchanged, it keeps its command, so it runs once. */
data class PromptAttempt(
    val text: String,
    val attachments: List<String>,
    val command: PromptCommand?,
    val commandId: String,
    val sentAt: Long,
)

/** Send Again asked for an instruction's row: the composer sends its text. */
data class ResendRequest(val commandId: String, val text: String, val command: PromptCommand?)

/** A built-in command (`session.command`) sent from here, until what came of it is known. */
private data class SentCommand(
    val id: String,
    val name: String,
    val args: String,
    /** What the composer had for it. */
    val written: String,
    val at: Long,
    val state: State = State.SENT,
    /** The composer as it was once [written] was back in it. */
    val restored: String? = null,
) {
    enum class State {
        SENT,

        /** The Mac answered that it runs it. */
        TAKEN,

        /** The answer didn't come: the Mac may have it. */
        LOST,
    }
}

sealed interface CommandsState {
    data object NotLoaded : CommandsState

    data object Loading : CommandsState

    data object Loaded : CommandsState

    /** The Mac is too old to list them. */
    data object Unsupported : CommandsState

    data class Failed(val why: String) : CommandsState
}

/** What the app knows about one session: its summary and timeline. */
class SessionModel(summary: SessionSummary, val host: HostConnection? = null) {
    val id = summary.id
    private var stored by mutableStateOf(summary)
    var summary: SessionSummary
        get() = stored
        set(value) {
            // The title the Mac listed may have been the name the user gave: not to come back once
            // that is cleared.
            if (value.label != stored.label) conversationTitle = null
            stored = value
        }

    private val rows = mutableStateListOf<TimelineItem>()
    val items: List<TimelineItem> get() = rows

    /** The latest final reply that came live: read aloud when that is on. */
    var latestReply by mutableStateOf<Pair<String, String>?>(null)
        private set

    /** The images of the instruction being written. */
    val images = ImageDraft()
    val side = SideChat()
    val copy = CopyInProgress()

    /** The approval's card as the user has it, kept while the lock or a turn of the device closes it. */
    var card: Any? = null

    /** The running turn's generation: a new one means the last turn's tools aren't running. */
    private var turnGen: Long? = null

    private data class Call(val id: String?, val name: String, val summary: String)

    /** The tools running, the latest last. */
    private var running by mutableStateOf(listOf<Call>())

    /** The latest turn was stopped, and none has begun since. */
    var turnStopped by mutableStateOf(false)
        private set

    /** When the running turn started, by the Mac's clock, or when this device first saw it run. */
    var turnSince by mutableStateOf<Long?>(null)
        private set

    /** How far each instruction sent from a device got, by command (the latest). */
    private val deliveries = mutableStateMapOf<String, Delivery>()
    private val deliveryOrder = ArrayDeque<String>()

    /** Instructions not yet delivered, the latest last. */
    var pending by mutableStateOf(listOf<PendingPrompt>())
        private set

    /** Sent or about to be, with no answer yet: any may have reached the Mac. */
    var unanswered by mutableStateOf(listOf<PromptAttempt>())
        private set

    /** The composer as an unanswered instruction left it: its words stay there, to be sent again. */
    private class Left(val commandId: String, val draft: String, val images: ImageDraft.Uploaded?)

    private var left = listOf<Left>()

    /** Instructions refused or discarded after they were handed over, by command. */
    private val failures = mutableStateMapOf<String, FailedPrompt>()
    private val failureOrder = ArrayDeque<String>()
    var resendRequest by mutableStateOf<ResendRequest?>(null)

    /** The failures of an instruction sent again, for its new row. */
    private var resent: Pair<String, Int>? = null
    private val refused = Latest(32)

    private class Handed(val id: String, val text: String, val draft: String, val attachments: List<String>)

    /** What was handed over, for the composer to have back if the Mac drops it. */
    private val handed = ArrayDeque<Handed>()
    private val dropped = Latest(32)
    private val imagesBack = Latest(32)

    /** The open approval, if any (only the latest can be answered). */
    var approval by mutableStateOf<ApprovalRequest?>(null)
        private set

    /**
     * Between a welcome and its `caught_up`. The welcome says only whether an approval is open, not
     * which: until the replay is over, one kept from before shows but can't be answered.
     */
    var catchingUp by mutableStateOf(false)
        private set

    /** Unsent text in the composer. */
    var draft by mutableStateOf("")
    var lastSeq = 0L
        private set
    var lastActivity by mutableStateOf(0L)
        private set

    /** The Mac no longer lists it: only a live update, or a welcome with it, brings it back. */
    private var gone = false

    /** The latest assistant line, for the session list. */
    var lastLine by mutableStateOf<String?>(null)
        private set

    /** The latest instruction's first line: names a session that has no title. */
    private var lastPrompt by mutableStateOf<String?>(null)

    /** Its conversation's title, as the Mac last listed it among the past ones. */
    var conversationTitle by mutableStateOf<String?>(null)

    private var commands by mutableStateOf(listOf<SlashCommand>())
    var commandsState by mutableStateOf<CommandsState>(CommandsState.NotLoaded)
        private set
    private var commandsAt = 0L
    private var sent = listOf<SentCommand>()

    // What it is called, and where it is

    /** The user's name for it, else the agent's title, else its conversation's or its latest instruction. */
    val title: String
        get() = summary.label?.takeIf { it.isNotEmpty() }
            ?: summary.title?.trim()?.takeIf { it.isNotEmpty() && !namesDirectory(it) }
            ?: conversationTitle ?: lastPrompt ?: directory

    /** The name of the directory it runs in; in a worktree an agent made, of the repository's. */
    val directory get() = fileName(home(summary.cwd).first)

    /** [title] is only the name of its directory, or of the repository its worktree is of. */
    private fun namesDirectory(title: String) =
        title == directory || title == fileName(summary.cwd) || CLAUDE_WORKTREES in summary.cwd && title == fileName(summary.cwd.substringBefore(CLAUDE_WORKTREES))

    // The turn

    /** What the running turn is doing; null while none runs. */
    val activity: Activity?
        get() = when {
            summary.status != SessionSummary.ACTIVE || !summary.rc -> null
            summary.turn == Turn.AWAITING_APPROVAL -> Activity.Approval
            summary.turn == Turn.STOPPING -> Activity.Stopping
            summary.turn == Turn.RUNNING || summary.mac?.state == AtMac.BUSY -> working
            summary.mac?.state == AtMac.WAITING -> Activity.WaitingAtMac
            else -> null
        }

    private val working: Activity
        get() {
            val call = running.lastOrNull() ?: return Activity.Thinking
            val tool = TimelineItem.Tool(call.id, call.name, call.summary)
            return Activity.Running(call.name, tool.about(summary.cwd), tool.about)
        }

    val turnRuns get() = summary.turn != Turn.IDLE || summary.mac?.working == true
    val activitySince get() = if (summary.turn == Turn.IDLE) summary.mac?.since else turnSince

    /** The timeline ends with the row of the tool running: what [activity] says is on screen just above. */
    val toolShownLast: Boolean
        get() {
            val tool = items.lastOrNull()?.kind as? TimelineItem.Tool ?: return false
            return activity is Activity.Running && pending.isEmpty() && tool.running && tool.id == running.lastOrNull()?.id
        }

    /** A turn runs that Stop ends. */
    val stoppable get() = summary.turn in setOf(Turn.RUNNING, Turn.AWAITING_APPROVAL) && !summary.aside

    /** It was started in a terminal at the Mac: Stop ends it there, so it asks first. */
    val stopsAtMac get() = stoppable && summary.turnAtMac

    /** Stop, for the turn shown now. */
    val stop get() = Op.turnStop(id, summary.turnGen ?: turnGen)

    private fun noteTurnSeen() {
        turnSince = if (summary.turn == Turn.IDLE) null else turnSince ?: System.currentTimeMillis()
    }

    // The approval

    val approvalActionable get() = approval != null && !catchingUp

    /** [request] is still the open approval, and can be answered. */
    fun canAnswer(request: ApprovalRequest) =
        approvalActionable && approval?.n == request.n && approval?.digest == request.digest

    // Instructions

    fun delivery(item: TimelineItem) = item.commandId?.let { deliveries[it] }

    fun failure(item: TimelineItem) = item.commandId?.let { failures[it] }

    /** The command for this instruction: the unanswered one if it is the same, else a new one. */
    fun attempt(text: String, attachments: List<String>, command: PromptCommand? = null): PromptAttempt {
        unanswered.find { it.text == text && it.attachments == attachments && it.command == command }?.let { return it }
        return PromptAttempt(text, attachments, command, UuidV7.make(), System.currentTimeMillis()).also { unanswered = unanswered + it }
    }

    /** Answered, or never handed to the channel: a new instruction from now on. */
    fun settled(attempt: PromptAttempt) {
        unanswered = unanswered - attempt
    }

    fun awaits(attempt: PromptAttempt) = attempt in unanswered

    /**
     * The same instruction among those that were unanswered ([before]) as Send was tapped, if the Mac
     * has been seen to have it since: sending it now would run it twice.
     */
    fun seenSince(before: List<PromptAttempt>, text: String, attachments: List<String>, command: PromptCommand? = null) =
        before.find { it.text == text && it.attachments == attachments && it.command == command && !awaits(it) }

    /**
     * What the Mac says of instruction [commandId] shows that it has it, which is as good as its answer:
     * the same words are a new instruction from now on. With [gone], those left in the composer go, as
     * with the answer, unless the composer was changed since.
     */
    private fun seen(commandId: String, gone: Boolean) {
        unanswered = unanswered.filter { it.commandId != commandId }
        val was = left.find { it.commandId == commandId } ?: return
        left = left - was
        if (!gone || draft != was.draft || !images.unchangedSince(was.images)) return
        draft = ""
        was.images?.let(images::clear)
    }

    /**
     * Handed to the channel. Until it is delivered, it shows at the end of the timeline; its text is
     * kept a while, for the composer to have it back if the Mac drops it. [draft] is the composer's text,
     * of which a slash command's is made.
     */
    fun handedOver(attempt: PromptAttempt, draft: String = attempt.text) {
        val id = attempt.commandId
        left = left.filter { it.commandId != id }
        if (pending.any { it.commandId == id }) {
            // Sent again after an unknown outcome.
            deliver(id, Delivery.Sending) { it == Delivery.Unconfirmed }
        } else if (id !in deliveries && items.none { it.commandId == id }) {
            val failed = resent?.takeIf { it.first == attempt.text }?.second ?: 0
            resent = null
            // A queue holds 50, and more may be on their way.
            pending = (
                pending + PendingPrompt(id, attempt.text, attempt.attachments.size, Delivery.Sending, attempt.command, failed)
                ).takeLast(64)
        }
        keep(Handed(id, attempt.text, draft, attempt.attachments))
    }

    /** The instruction a launch was sent with, which wasn't delivered: kept as those sent from the composer. */
    fun handedOver(commandId: String, text: String, attachments: List<String>) {
        if (text.isEmpty() && attachments.isEmpty() || !keep(Handed(commandId, text, text, attachments))) return
        if (pending.none { it.commandId == commandId }) {
            pending = pending + PendingPrompt(commandId, text, attachments.size, Delivery.Sending)
        }
    }

    private fun keep(one: Handed): Boolean {
        if (handed.any { it.id == one.id }) return false
        handed.addLast(one)
        // Those still waiting stay longest: their words may be asked for.
        if (handed.size > 64) handed.remove(handed.find { old -> pending.none { it.commandId == old.id } } ?: handed.first())
        return true
    }

    private fun deliver(commandId: String, delivery: Delivery, from: (Delivery) -> Boolean = { true }) {
        pending = pending.map { if (it.commandId == commandId && from(it.delivery)) it.copy(delivery = delivery) else it }
    }

    /** The Mac refused it in its result: the composer keeps it and says why, so no row shows it. */
    fun refused(attempt: PromptAttempt) {
        pending = pending.filter { it.commandId != attempt.commandId }
        rows.removeAll { it.id == "failed-${attempt.commandId}" }
        refused += attempt.commandId
    }

    /**
     * Whether the Mac got it isn't known. [draft] and [images] are what the composer sent. False when what
     * the Mac said of it came first: it has it, and this changes nothing.
     */
    fun unanswered(attempt: PromptAttempt, draft: String = "", images: ImageDraft.Uploaded? = null): Boolean {
        if (!awaits(attempt)) return false
        left = left + Left(attempt.commandId, draft, images)
        deliver(attempt.commandId, Delivery.Unconfirmed) { it == Delivery.Sending }
        return true
    }

    /** The Mac can take an instruction out of its queue. */
    var cancelsPrompts by mutableStateOf(false)

    /** The instructions Cancel was tapped for, while the Mac hasn't answered. */
    var cancelling by mutableStateOf(setOf<String>())
        private set

    /** Those cancelled from here, whose words come back. */
    private val cancelledHere = mutableSetOf<String>()

    fun cancelBegan(commandId: String) {
        cancelling += commandId
        cancelledHere += commandId
    }

    fun cancelAnswered(commandId: String) {
        cancelling -= commandId
    }

    /**
     * The Mac took it out of its queue. Cancelled from here, it is in the composer again, with its
     * images, unless something else was written there meanwhile.
     */
    private fun cancelled(commandId: String) {
        val sent = handed.find { it.id == commandId }
        if (sent != null) handed.remove(sent)
        val prompt = pending.find { it.commandId == commandId }
        if (!cancelledHere.remove(commandId) || prompt == null || sent == null && prompt.partial) return
        // Still there as it was sent, when this comes before the answer to its sending: it stays.
        val left = sent != null && draft == sent.draft && images.uploadedIds == sent.attachments
        if (!left && (draft.isNotBlank() || !images.isEmpty)) return
        if (!left) draft = sent?.draft ?: prompt.text
        dropped += commandId
        if (sent != null && sent.attachments.isNotEmpty() && images.putBack(sent.attachments, host)) imagesBack += commandId
    }

    /** The Mac dropped it: its words went back into the composer. */
    fun wasDropped(commandId: String) = commandId in dropped

    /** Its images are in the composer again, to be sent anew. */
    fun hasImagesBack(commandId: String) = commandId in imagesBack

    fun requestResend(item: TimelineItem) {
        val text = (item.kind as? TimelineItem.User)?.text ?: return
        if (failure(item)?.resendable == true) resendRequest = ResendRequest(item.commandId!!, text, item.command)
    }

    /** The composer sends it: the old row goes, and the new one counts its failures. */
    fun resending(request: ResendRequest) {
        resendRequest = null
        resent = request.text to (failures[request.commandId]?.count ?: 0)
        rows.removeAll { it.id == "failed-${request.commandId}" }
    }

    /**
     * Whether an instruction the Mac dropped goes back into the composer, rather than staying as a
     * row that wasn't delivered: an image of it was gone, or another app had just opened the
     * conversation or archived it. With the latter its images come back too, if there is room.
     */
    private fun comesBack(commandId: String, state: String, reason: MacText?): Boolean {
        if (state == "rejected") return reason?.code == "attachment_gone"
        if (state != "discarded" || reason?.code !in setOf("codex_open_in_app", "codex_archived")) return false
        val sent = handed.find { it.id == commandId } ?: return false
        if (sent.attachments.isEmpty()) return true
        if (!images.putBack(sent.attachments, host)) return false
        imagesBack += commandId
        return true
    }

    // Slash commands

    val paletteCommands: List<SlashCommand>
        get() {
            // Nothing goes on in a Codex thread another Codex has, or an archived one.
            val open = elsewhere == null && !archived
            return SlashCommand.merged(if (open) commands else commands.filter { it.name != "compact" }, side.offered)
        }

    /** None of the session's own commands is known. */
    val commandsMissing get() = commands.isEmpty()

    /** The list is older than the Mac keeps one, or there is none. */
    val commandsStale: Boolean
        get() = commandsState != CommandsState.Loaded && commandsState != CommandsState.Unsupported ||
            System.currentTimeMillis() - commandsAt > 600_000

    fun commandsLoading() {
        commandsState = CommandsState.Loading
    }

    fun commandsLoaded(list: List<SlashCommand>, unsupported: Boolean = false) {
        commands = list
        commandsState = if (unsupported) CommandsState.Unsupported else CommandsState.Loaded
        commandsAt = System.currentTimeMillis()
    }

    fun commandsFailed(why: String) {
        commandsState = CommandsState.Failed(why)
    }

    /**
     * Command [name] goes out, taken from the composer: the id to send it by. One whose answer never
     * came may have reached the Mac, so the same sent again a moment later has the same id.
     */
    fun sending(name: String, args: String, now: Long = System.currentTimeMillis()): String {
        val written = draft.trim()
        draft = ""
        val lost = sent.findLast { it.name == name && it.args == args && it.state == SentCommand.State.LOST }
        if (lost != null && now - lost.at < 600_000) {
            mark(lost.id, SentCommand.State.SENT)
            return lost.id
        }
        val command = SentCommand(UuidV7.make(), name, args, written, now)
        sent = (sent + command).takeLast(8)
        return command.id
    }

    private fun mark(id: String, state: SentCommand.State) {
        sent = sent.map { if (it.id == id) it.copy(state = state) else it }
    }

    fun commandTaken(id: String) = mark(id, SentCommand.State.TAKEN)

    /** It didn't go through: its words are back in the composer. */
    fun commandFailed(id: String, refused: Boolean) {
        // What came of it was seen already: only its answer was lost.
        val command = sent.find { it.id == id } ?: return
        stopRunning(command.name, id)
        if (refused) sent = sent - command else mark(id, SentCommand.State.LOST)
        giveBack(command)
    }

    /** Beside what was written since, only when there is more to them than the command's name. */
    private fun giveBack(command: SentCommand) {
        val now = draft.trim()
        if (now.isEmpty()) {
            draft = command.written
        } else if (command.args.isNotEmpty() && command.written !in now) {
            draft = draft.appending(command.written)
        } else {
            return
        }
        sent = sent.map { if (it.id == command.id) it.copy(restored = draft) else it }
    }

    /** What came of a command: it is over. Words that went back, as its answer was lost, go again. */
    private fun commandOver(id: String?, name: String): SentCommand? {
        val command = sent.find { if (id == null) it.name == name else it.id == id } ?: return null
        sent = sent - command
        // Only as they were put there: what was written since is the user's.
        if (command.state == SentCommand.State.LOST && draft == command.restored) {
            draft = draft.removeSuffix(command.written).trim()
        }
        return command
    }

    private fun stopRunning(name: String, command: String?) {
        rows.removeAll { if (command != null) it.id == "running-$name-$command" else it.id.startsWith("running-$name-") }
    }

    /** The line that says a command runs, until what it says comes, or it fails. */
    fun runningNotice(name: String, command: String) = note("running-$name-$command", tr("Running %@", "/$name"))

    // The timeline

    fun notice(text: String, level: String = Level.INFO) = note("local-" + UuidV7.make(), text, level)

    private fun note(id: String, text: String, level: String = Level.INFO, at: Long = System.currentTimeMillis()) =
        append(TimelineItem(id, at, TimelineItem.Notice(text, level)))

    private fun append(item: TimelineItem) {
        rows += item
        // The timeline keeps the latest rows; older ones are on the Mac.
        if (rows.size > 2000) rows.removeRange(0, rows.size - 2000)
    }

    private inline fun replaceTool(at: Int, change: (TimelineItem.Tool) -> TimelineItem.Tool) {
        val item = rows[at]
        rows[at] = item.copy(kind = change(item.kind as TimelineItem.Tool))
    }

    /** Nothing was said in it yet, as far as its history tells. */
    val unbegun: Boolean
        get() = items.isNotEmpty() && items.none {
            it.id.startsWith("gap-") || it.kind is TimelineItem.Assistant || it.kind is TimelineItem.Tool ||
                it.kind is TimelineItem.User && !it.id.startsWith("failed-")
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

    /** What the Mac answered to new settings: said here only when no notice of the Mac's says it. */
    fun settingsAnswered(message: MacText?) {
        if (message != null && message.code !in setOf("claude_settings_taken", "claude_settings_later", "next_turn")) {
            notice(message.userText)
        }
    }

    // What the Mac says

    /** A welcome listed the session: its summary is the current state. */
    fun welcomed(summary: SessionSummary) {
        this.summary = summary
        gone = false
        catchingUp = true
        side.catchingUp()
        if (summary.turn != Turn.AWAITING_APPROVAL) approval = null
        noteTurnSeen()
    }

    /** The replay after the welcome is over: what shows now is current. */
    fun caughtUp() {
        catchingUp = false
        // Some history may be gone, and with it what became of instructions shown as queued: the
        // latest are the ones the Mac still has.
        val over = pending.filter { it.delivery is Delivery.Queued }.dropLast(summary.queue).toSet()
        if (over.isNotEmpty()) pending = pending.filter { it !in over }
    }

    fun gap(reason: String) {
        val reset = reason == "reset"
        if (reset) {
            // Another history: what was applied belongs to the old one.
            rows.clear()
            approval = null
            lastSeq = 0
            lastLine = null
            lastPrompt = null
            pending = emptyList()
            side.reset()
            turnGen = null
            turnSince = null
            turnStopped = false
            running = emptyList()
            noteTurnSeen()
        }
        note("gap-" + UuidV7.make(), if (reset) tr("The Mac's history was reset.") else tr("Earlier history is no longer available."))
    }

    /** The Mac no longer lists the session: nothing about it can be answered from here. */
    fun markClosed() {
        gone = true
        close()
        pending = emptyList()
    }

    private fun close() {
        summary = summary.copy(status = SessionSummary.CLOSED, rc = false, turn = Turn.IDLE)
        approval = null
    }

    /**
     * Applies one event; those at or below the cursor were applied already. History (the replay)
     * adds to the timeline; only [live] events change the session's state, which the welcome gave.
     */
    fun apply(event: Event, live: Boolean) {
        if (event.seq <= lastSeq) return
        lastSeq = event.seq
        lastActivity = maxOf(lastActivity, event.at)
        val id = event.seq.toString()
        when (val body = event.body) {
            is Event.SessionUpdated -> if (live) {
                summary = body.summary
                gone = false
                noteTurnSeen()
            }
            is Event.SessionConnected -> note(id, started(body.by == DEVICE, items.isNotEmpty()), at = event.at)
            is Event.SessionDisconnected -> {
                note(id, ended(body.by == DEVICE, body.reason), at = event.at)
                approval = null
            }
            is Event.MessageUser -> {
                // The ChatGPT app ends some with a line break, which would show as an empty line.
                val text = body.text.trim('\n', '\r')
                val kind = TimelineItem.User(text, body.origin == DEVICE, body.attachments)
                append(TimelineItem(id, event.at, kind, body.commandId, body.command))
                name(text, body.command)?.let { lastPrompt = it }
                // Its `prompt.state` came just before it, and says how far it got.
                if (body.commandId != null) {
                    pending = pending.filter { it.commandId != body.commandId }
                    seen(body.commandId, true)
                }
            }
            is Event.MessageAssistant -> said(event, body, live)
            is Event.ToolStarted -> {
                val tool = TimelineItem.Tool(body.id, body.name, body.summary, body.input, body.diff, body.diffDetail)
                append(TimelineItem(id, event.at, tool))
                running = (running.filter { body.id == null || it.id != body.id } + Call(body.id, body.name, body.summary)).takeLast(16)
            }
            is Event.ToolFinished -> finished(id, event.at, body)
            // From history, only while the welcome said one is open: the latest not resolved later
            // in the replay is that one.
            is Event.ApprovalRequested ->
                if (live || summary.turn == Turn.AWAITING_APPROVAL) approval = body.request
            is Event.ApprovalResolved -> {
                approval?.takeIf { it.n == body.n }?.let { asked ->
                    approval = null
                    // A tool denied never runs, and no tool.finished comes for it.
                    if (body.decision == Decision.DENY) denied(asked.tool)
                }
                note(id, describe(body.decision), at = event.at)
            }
            is Event.TurnUpdated -> turn(body, event.at, live)
            is Event.PromptStateChanged -> promptState(id, event.at, body)
            is Event.Notice -> notice(id, event.at, body)
            is Event.CommandOutput -> {
                stopRunning(body.name, body.commandId)
                commandOver(body.commandId, body.name)
                val title = body.args.takeIf { body.name == "btw" }
                append(TimelineItem(id, event.at, TimelineItem.Output(body.name, body.text, title, body.format)))
            }
            is Event.SideUpdated -> side.apply(body.update, live)
            // Host-wide: HostConnection keeps launches.
            is Event.LaunchUpdated, Event.Unknown -> {}
        }
        if (gone) close()
    }

    private fun said(event: Event, body: Event.MessageAssistant, live: Boolean) {
        val row = event.seq.toString()
        val files = ReplyFiles.of(id, event.seq, body.files)
        val last = rows.indexOfLast { it.kind !is TimelineItem.Notice }
        val shown = rows.getOrNull(last)?.kind as? TimelineItem.Assistant
        if (body.final && shown != null && !shown.final && shown.markdown.trim() == body.markdown.trim()) {
            // Read from the transcript before Stop brought it as the reply: shown once.
            rows[last] = rows[last].copy(kind = TimelineItem.Assistant(body.markdown, true), files = files)
        } else {
            append(TimelineItem(row, event.at, TimelineItem.Assistant(body.markdown, body.final), files = files))
        }
        if (live && body.final) latestReply = row to body.markdown
        body.markdown.split(lineEnd).lastOrNull { it.isNotBlank() }?.let { lastLine = it }
    }

    private fun finished(id: String, at: Long, body: Event.ToolFinished) {
        // That tool use, or without an id the latest one.
        val call = running.indexOfLast { body.id == null || it.id == body.id }
        if (call >= 0) running = running.filterIndexed { i, _ -> i != call }
        val row = rows.indexOfLast { (it.kind as? TimelineItem.Tool)?.let { t -> t.running && t.id == body.id } == true }
        if (row >= 0) {
            replaceTool(row) {
                it.copy(ok = body.ok.takeUnless { body.lost }, untold = body.lost, excerpt = body.excerpt, image = body.image)
            }
        } else if (body.image != null) {
            // Its start isn't in the timeline: the image still shows.
            val tool = TimelineItem.Tool(body.id, tr("Image"), "", ok = body.ok, excerpt = body.excerpt, image = body.image)
            append(TimelineItem(id, at, tool))
        }
    }

    private fun denied(tool: String) {
        val call = running.findLast { it.name == tool } ?: return
        running = running - call
        val row = rows.indexOfLast { (it.kind as? TimelineItem.Tool)?.let { t -> t.ok == null && t.id == call.id && t.name == call.name } == true }
        if (row >= 0) replaceTool(row) { it.copy(ok = false, denied = true) }
    }

    private fun turn(body: Event.TurnUpdated, at: Long, live: Boolean) {
        // The summary that follows says whether it is a subagent's.
        if (live) summary = summary.copy(turn = body.state, turnGen = body.generation, aside = false)
        if (body.state == Turn.RUNNING) turnStopped = false
        if (body.state == Turn.IDLE) {
            turnGen = null
            turnSince = null
            running = emptyList()
        } else if (body.generation != turnGen) {
            // A new turn: the last one's tools aren't running (its idle may be missed).
            if (turnGen != null) running = emptyList()
            turnGen = body.generation
            turnSince = at
        }
    }

    private fun promptState(id: String, at: Long, body: Event.PromptStateChanged) {
        val command = body.commandId
        val over = body.state == "discarded" || body.state == "rejected"
        // `/compact`, which waited for its turn like an instruction, and never ran.
        if (over) commandOver(command, "compact")?.let(::giveBack)
        // Not known any more, after the app was started again: a failed row has the words and says
        // how many images it had.
        val cancelled = body.state == "discarded" && body.reason?.code == "cancelled"
        if (cancelled) cancelled(command)
        val words = handed.find { it.id == command }
        val back = words != null && comesBack(command, body.state, body.reason)
        if (back) {
            // Nothing reached the agent: the words go back into the composer, once.
            handed.remove(words)
            dropped += command
            if (words.text.isNotEmpty() && draft.trim() != words.text) draft = draft.appending(words.text)
        }
        fun shown() = pending.any { it.commandId == command } || items.any { it.commandId == command }
        // Sent by another device, or before the app was started again: it shows like this device's own.
        if (body.state == "queued" && body.queued != null && command !in refused && !shown()) {
            val q = body.queued
            pending = pending + PendingPrompt(command, q.text, q.images, Delivery.Queued(body.position), q.command, partial = q.partial)
        }
        val shown = shown()
        var kept = false
        val delivery = Delivery.of(body.state, body.position)
        if (delivery != null) {
            // Claude Code: `sent` is only its input still to be written, and `delivered` follows.
            val told = if (delivery == Delivery.Sent && summary.agent == Agent.CLAUDE) Delivery.Sending else delivery
            deliveries.keep(deliveryOrder, command, told)
            val prompt = pending.find { it.commandId == command }
            if (delivery != Delivery.NotDelivered && delivery != Delivery.Sent && delivery != Delivery.Delivered) {
                deliver(command, delivery)
            } else if (prompt != null) {
                // Handed to the agent (its own row comes next), or dropped.
                pending = pending - prompt
                if (delivery == Delivery.NotDelivered && !back && !cancelled && command !in refused) {
                    // Its row stays where it was sent, with why.
                    val failed = FailedPrompt(body.reason?.let(::why), prompt.failures + 1, prompt.images, prompt.partial)
                    failures.keep(failureOrder, command, failed)
                    append(TimelineItem("failed-$command", at, TimelineItem.User(prompt.text, true), command, prompt.command))
                    kept = true
                }
            }
        }
        // Not delivered, its words stay in the composer unless its row has them.
        seen(command, !back && (kept || !over))
        // `sent` and `delivered` come right before the instruction's own row.
        val quiet = kept || command in refused || body.state == "sent" || body.state == "delivered" ||
            shown && (body.state == "queued" || body.state == "unknown" || cancelled) || back && body.state == "discarded"
        if (!quiet) note(id, describe(body), if (body.state == "rejected") Level.WARN else Level.INFO, at)
    }

    private fun notice(id: String, at: Long, body: Event.Notice) {
        when (body.code) {
            "turn.stopped" -> turnStopped = true
            // Changed a few times in a row, they are said once: the composer shows what they are.
            "launch.settings_changed" ->
                if ((rows.lastOrNull()?.kind as? TimelineItem.Notice)?.text == body.text.userText) rows.removeAt(rows.lastIndex)
            "command.failed" -> {
                val name = body.text.detail?.str("name")
                if (name == null) {
                    rows.removeAll { it.id.startsWith("running-") }
                } else {
                    stopRunning(name, body.command)
                    // What it was to do is there to send again.
                    commandOver(body.command, name)?.let(::giveBack)
                }
            }
            // It may be another device's: one whose answer was lost stays, to be sent again as the same.
            "command.compacted" -> sent = sent.filterNot { it.name == "compact" && it.state == SentCommand.State.TAKEN }
        }
        if (body.text.code in stopNotices) stops[id] = body.text
        note(id, body.text.userText, body.level, at)
    }

    /** The notices that can be acted on, by their row. */
    private val stops = mutableStateMapOf<String, MacText>()

    /** A notice with a short title, what to do next, and the command for it. */
    data class NextStep(val title: String, val next: String, val hint: String?)

    fun nextStep(item: TimelineItem): NextStep? {
        val text = stops[item.id] ?: return null
        val stopped = tr("The session was stopped. It can be continued at the Mac.")
        val (title, next) = when (text.code) {
            "claude_not_resumed" ->
                tr("Claude Code couldn't be resumed") to tr("The next instruction tries again. It can also be continued at the Mac.")
            "claude_resume_stopped" -> tr("Claude Code couldn't be resumed") to stopped
            else -> tr("Claude Code couldn't restart with the new settings") to stopped
        }
        return NextStep(title, next, text.detail?.some("hint"))
    }

    private fun name(prompt: String, command: PromptCommand?): String? {
        val line = (command?.text(summary.agent) ?: prompt).splitToSequence(lineEnd).map { it.trim() }.find { it.isNotEmpty() } ?: return null
        // By characters as they are seen: an emoji isn't cut in two.
        val ends = BreakIterator.getCharacterInstance().apply { setText(line) }
        val end = ends.next(80)
        return if (end == BreakIterator.DONE || end == line.length) line else line.take(end) + "…"
    }

    companion object {
        const val DEVICE = "device"
        private val lineEnd = Regex("\\R")
        internal const val CLAUDE_WORKTREES = "/.claude/worktrees/"
        internal const val CODEX_WORKTREES = "/.codex/worktrees/"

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
        private val stopNotices = setOf("claude_not_resumed", "claude_resume_stopped", "claude_settings_stopped")

        private fun <T> MutableMap<String, T>.keep(order: ArrayDeque<String>, key: String, value: T) {
            if (put(key, value) == null) order.addLast(key)
            if (order.size > 64) remove(order.removeFirst())
        }

        private fun started(device: Boolean, again: Boolean): String = when {
            device && !again -> tr("Session started from a device")
            device -> tr("Session resumed from a device")
            !again -> tr("Session started at the Mac")
            else -> tr("Session resumed at the Mac")
        }

        /** Reasons that say no more than that it ended, and where. */
        private val plainEnds = setOf(
            "ended_at_mac", "session_ended", "turned_off_at_pc", "turned_off_from_device", "turned_off_daemon_off",
        )

        private fun ended(device: Boolean, reason: MacText): String {
            reason.detail?.str("device")?.takeIf { reason.code == "ended_from" }?.let { return tr("Session ended from %@", it) }
            return when {
                reason.code !in plainEnds && reason.english.isNotEmpty() -> tr("Session ended: %@", reason.userText)
                device -> tr("Session ended from a device")
                else -> tr("Session ended at the Mac")
            }
        }

        /** Why an instruction wasn't delivered. One discarded as remote control went off was as the session ended. */
        private fun why(reason: MacText): String {
            if (reason.code != "rc_turned_off") return reason.userText
            val inner = reason.detail?.obj("reason")?.let { MacText("", it) }
            inner?.localized?.takeIf { inner.code !in plainEnds }?.let { return it }
            return MacText("the session ended", jsonOf("code" to "session_ended")).userText
        }

        private fun describe(decision: String): String = when (decision) {
            Decision.ALLOW -> tr("Allowed")
            Decision.ALLOW_SESSION -> tr("Allowed for this session")
            Decision.DENY -> tr("Denied")
            Decision.EXPIRED -> tr("The approval expired")
            Decision.PC -> tr("Answered at the Mac")
            Decision.HANDED_BACK -> tr("Handed back to the Mac")
            else -> decision
        }

        private fun describe(body: Event.PromptStateChanged): String = when (body.state) {
            "queued" -> Delivery.Queued(body.position).text
            "discarded" -> body.reason?.let { tr("Discarded: %@", why(it)) } ?: tr("Discarded")
            "rejected" -> when {
                body.reason?.code == "attachment_gone" ->
                    tr("Not sent: an image was no longer kept on the Mac, so nothing reached the agent.")
                body.reason != null -> tr("Not sent: %@", why(body.reason))
                else -> tr("Not sent")
            }
            else -> Delivery.Unconfirmed.text
        }
    }
}

/** The latest few of something. */
private class Latest(private val most: Int) {
    private val kept = ArrayDeque<String>()

    operator fun plusAssign(one: String) {
        if (one in kept) return
        kept.addLast(one)
        if (kept.size > most) kept.removeFirst()
    }

    operator fun contains(one: String) = one in kept
}
