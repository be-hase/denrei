package dev.hsbrysk.denrei.model

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.hsbrysk.denrei.tr
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.JsonObject

/**
 * One paired Mac as the app shows it. The core connects and reconnects; this keeps the sessions and
 * launches, and sends commands. On the main thread.
 */
class HostConnection(record: JsonObject, private val core: Core, private val kept: Kept, val cache: ImageCache) {
    sealed interface State {
        data object Offline : State

        data object Connecting : State

        data object Online : State

        /** Waiting to try again, with the reason. */
        data class Failed(val why: String) : State
    }

    val id: String = record.str("id")!!

    /** The Mac as the core stored it last. */
    var record by mutableStateOf(record)
        private set
    var name by mutableStateOf(record.str("name").orEmpty())
        private set

    /** The Mac uses no internet path. */
    val localOnly get() = record.isOn("local_only")
    val hubLinkOn get() = !record.isOn("hub_link_off")
    var state by mutableStateOf<State>(State.Offline)
        private set
    val online get() = state == State.Online

    /** When the try under way began, while connecting. */
    var connectingSince by mutableStateOf<Long?>(null)
        private set

    /** Over the internet, while online. */
    var overInternet by mutableStateOf(false)
        private set

    /** The hub the channel, or the try under way, goes through. */
    var hub by mutableStateOf<String?>(null)
        private set
    /** How far a try over the internet has got: `offered`, `no_answer_yet` or `answered`. */
    var progress by mutableStateOf<String?>(null)
        private set

    /** The last try was refused in cleartext: shown, never acted on, with a way to forget the Mac here. */
    var refused by mutableStateOf(false)
        private set

    /** `app` or `mac`: the side that is too old for the other, until a channel is served again. */
    var outdated by mutableStateOf<String?>(null)
        private set
    private var outdatedByMac = false

    /** Between `welcome` and `caught_up`: events are history and don't change state. */
    var replaying by mutableStateOf(false)
        private set

    /** Online, and past the replay: what the sessions show is current. */
    val caughtUp get() = online && !replaying

    /** A command meant for one connection's Mac isn't sent on another. */
    private var welcomes = 0
    private var sideChat = false
    private var promptCancel = false

    val sessions = mutableStateMapOf<String, SessionModel>()

    /** The models of each agent's catalog, and the permission modes it takes; none until asked. */
    val models = mutableStateMapOf<String, List<AgentModel>>()
    val modes = mutableStateMapOf<String, List<String>>()

    /** What each agent runs with in a directory, or wherever (null), as the Mac last said; null when it couldn't. */
    private val launchDefaults = mutableStateMapOf<Pair<String, String?>, LaunchSettings?>()

    /** The agents whose conversations the Mac resumes. */
    var resumes by mutableStateOf(setOf<String>())
        private set

    /** The titles of past conversations, by the id of the session each would be. */
    private val titles = mutableMapOf<String, String>()

    /** The New Session form, kept while the lock closes it. */
    var form: Any? = null

    /** The links up to this number were of an earlier pairing with the Mac. */
    var earlierLinks = 0L

    /** What [link] says is about this pairing; 0 is no link's word. */
    fun hears(link: Long) = link == 0L || link > earlierLinks

    // What happens to the app
    /** The channel caught up, or was taken up again: what waits for one can go. */
    var ready: () -> Unit = {}

    /** A session's "needs you" changed. */
    var needsYouChanged: () -> Unit = {}

    // Sessions

    /** Most recent first, then by id, so that those of the same time keep their places. */
    fun sessions(section: Section): List<SessionModel> = sessions.values.filter { it.summary.section == section }
        .sortedWith(compareByDescending<SessionModel> { it.lastActivity }.thenBy { it.id })

    val needsAttention get() = sessions.values.count { it.summary.section == Section.NEEDS_YOU }

    private fun newSession(summary: SessionSummary) = SessionModel(summary, this).also {
        it.side.offered = sideChat
        it.cancelsPrompts = promptCancel
        val title = titles.remove(summary.id)
        // Of one the user named, it may be that name.
        if (summary.label.isNullOrEmpty()) it.conversationTitle = title
        sessions[summary.id] = it
    }

    /** A session that closed: the images it showed leave this device's cache. */
    private fun closed(session: SessionModel) {
        val ids = session.imageIds
        if (ids.isNotEmpty()) main.launch { ids.forEach { cache.evict(it, id) } }
    }

    // What the core says

    /** The core stored new details of the Mac. */
    fun stored(record: JsonObject) {
        this.record = record
        name = record.str("name") ?: name
    }

    fun event(kind: String, json: String) {
        when (kind) {
            "state" -> parseObject(json)?.let(::changed)
            "resumed" -> if (!replaying) goOn()
            "sent" -> parseObject(json)?.str("id")?.let { pending[it]?.handedOff() }
            "not_sent" -> parseObject(json)?.let { o ->
                pending.remove(o.str("id"))?.fail(ConnectionFailed(o.obj("error") ?: return))
            }
        }
    }

    fun message(message: ServerMessage) = when (message) {
        is ServerMessage.Welcomed -> welcomed(message.welcome)
        is ServerMessage.CaughtUp -> nowCaughtUp()
        is ServerMessage.Happened -> happened(message.event)
        is ServerMessage.Answered -> answered(message.result)
        is ServerMessage.SidePartial -> sessions[message.s]?.side?.apply(message) ?: Unit
    }

    private fun changed(o: JsonObject) {
        val was = state
        val error = o.obj("error")?.let(::ConnectionFailed)
        hub = o.str("hub")
        progress = o.str("progress")
        overInternet = o.str("path") == "internet"
        state = when (o.str("state")) {
            "online" -> State.Online
            "connecting" -> State.Connecting
            "failed" -> State.Failed(error?.let(::explain).orEmpty())
            else -> State.Offline
        }
        connectingSince = if (state != State.Connecting) null else connectingSince.takeIf { was == state } ?: System.currentTimeMillis()
        if (error != null) {
            // Not for one that says which side to update: forgetting the Mac wouldn't help.
            refused = error.refusal != null && error.outdated == null
            if (error.code == "outdated") outdatedByMac = true
            // The Mac's own word stays through later failures, until a welcome.
            if (!outdatedByMac || error.code == "outdated") outdated = error.outdated
        }
        // On a channel that is kept, results may still come.
        if (!o.isOn("kept") && !online) failPending(error ?: ConnectionFailed("closed"))
    }

    /** What the row says of a try under way. Through a hub, the hub is the one asked. */
    val note: String?
        get() {
            val hub = hub
            return when (progress) {
                "offered" -> if (hub != null) tr("Asking %@ over the internet…", hub) else tr("Asking the Mac over the internet…")
                "no_answer_yet" -> if (hub != null) {
                    tr("%@ didn't answer yet. It may be busy finding a way to connect. Still trying…", hub)
                } else {
                    tr("The Mac didn't answer yet. It may be busy finding a way to connect. Still trying…")
                }
                "answered" ->
                    if (hub != null) tr("%@ answered. Connecting through it…", hub) else tr("The Mac answered. Connecting directly…")
                else -> null
            }
        }

    /** What to update when one side is too old for the other. */
    fun update(side: String): String =
        if (side == "app") tr("Update Denrei on this iPhone.") else tr("Update Denrei for Mac on %@.", name)

    /**
     * Why connecting failed. A refusal arrives before the Mac is authenticated, so it is shown,
     * never acted on.
     */
    private fun explain(error: ConnectionFailed): String {
        error.outdated?.let { return update(it) }
        val hub = hub
        return when (error.code) {
            "not_found" -> tr("The Mac wasn't found on this network. Is it awake, with Denrei running, on the same Wi-Fi or Personal Hotspot?")
            "no_answer" ->
                if (hub != null) tr("%@ didn't answer over the internet in time.", hub) else tr("The Mac didn't answer over the internet in time.")
            "relay_offline" -> if (hub != null) {
                tr("%@ isn't reachable over the internet. Is it awake, with Denrei for Mac running?", hub)
            } else {
                tr("The Mac isn't reachable over the internet. Is it awake, with Denrei for Mac running?")
            }
            "no_direct_path" -> if (hub != null) {
                tr("This network can't connect directly to %@. Try the iPhone's Personal Hotspot, or the same Wi-Fi as %@.", hub, name)
            } else {
                tr("This network can't connect directly to the Mac. Try the iPhone's Personal Hotspot, or the same Wi-Fi as the Mac.")
            }
            "relay_limited" -> if (hub != null) {
                tr("Too many requests to %@ over the internet for now. Trying again later.", hub)
            } else {
                tr("Too many requests to the Mac over the internet for now. Trying again later.")
            }
            "hub_unreachable" ->
                tr("%@ couldn't reach %@. Connect to %@ on its network once, so the app learns its address.", hub.orEmpty(), name, name)
            "hub_busy" -> tr("%@ is busy with other connections.", hub.orEmpty())
            // Cleartext: only a reason the Mac gives is shown.
            "aborted" -> ConnectionFailed.known(error.refusal.orEmpty())
                ?.let { tr("The Mac refused this device (%@). If it was removed there, pair again.", it) }
                ?: tr("The connection was refused. If this device was removed at the Mac, pair again.")
            else -> error.said
        }
    }

    private fun welcomed(w: Welcome) {
        // A new channel: the results still to come on the last one are lost with it.
        failPending(ConnectionFailed("disconnected"))
        welcomes += 1
        refused = false
        outdated = null
        outdatedByMac = false
        replaying = true
        name = w.name
        sideChat = w.sideChat
        promptCancel = w.promptCancel
        sessions.values.forEach {
            it.side.offered = sideChat
            it.cancelsPrompts = promptCancel
        }
        // A session may have been named, and its name cleared, meanwhile.
        titles.clear()
        for (s in w.sessions) (sessions[s.id] ?: newSession(s)).welcomed(s)
        // The Mac lists open sessions only: one missing has closed meanwhile.
        val listed = w.sessions.map { it.id }.toSet()
        for (session in sessions.values.filter { it.id !in listed }) {
            val open = !session.summary.closed
            session.markClosed()
            if (open) closed(session)
        }
        w.gaps.forEach { (session, reason) -> sessions[session]?.gap(reason) }
        launching.welcomed(w)
    }

    private fun nowCaughtUp() {
        replaying = false
        sessions.values.forEach { it.caughtUp() }
        launching.caughtUp()
        goOn()
    }

    /** Uploads cut off by the connection go on, also of drafts not shown now, and so do shares. */
    private fun goOn() {
        sessions.values.forEach { it.images.resume(this) }
        (form as? LaunchForm)?.images?.resume(this)
        ready()
    }

    private fun happened(e: Event) {
        if (e.s.isEmpty()) {
            when (val body = e.body) {
                is Event.LaunchUpdated -> launching.updated(body.launch)
                is Event.Notice -> launching.notice(body, e.seq, e.at)
                else -> {}
            }
            return
        }
        // Before: a session new here that needs you changes that too.
        val needed = sessions[e.s]?.let { it.summary.section == Section.NEEDS_YOU }
        val body = e.body
        if (body is Event.SessionUpdated && e.s !in sessions) {
            // Replayed, so not in the welcome's list: it has closed.
            newSession(body.summary).let { if (replaying) it.markClosed() }
            launching.giveDrafts()
        }
        if (body is Event.Notice) launching.notice(body.code, body.launch)
        val session = sessions[e.s] ?: return
        val open = !session.summary.closed
        if (body is Event.PromptStateChanged && body.state in setOf("discarded", "rejected")) launching.undelivered(session, body.commandId)
        session.apply(e, !replaying)
        if (!replaying && (session.summary.section == Section.NEEDS_YOU) != needed) needsYouChanged()
        if (open && session.summary.closed) closed(session)
    }

    // Commands

    /** A command waiting for its result. */
    private class Pending(val commandId: String, val handedOff: () -> Unit) {
        val result = CompletableDeferred<CommandResult>()

        fun fail(why: Trouble) {
            result.completeExceptionally(why)
        }
    }

    private val pending = mutableMapOf<String?, Pending>()

    private fun failPending(why: Trouble) {
        val waiting = pending.values.toList()
        pending.clear()
        waiting.forEach { it.fail(why) }
    }

    private fun answered(result: CommandResult) {
        val waiting = pending.remove(result.id)
        if (waiting != null) waiting.result.complete(result) else launching.late(result)
    }

    /**
     * Sends a command and gives its result, ok or not; throws [ConnectionFailed] when none came. A
     * retry with the same [commandId] gets the same result, and isn't run again. [handedOff] is
     * called once the channel took it: a command that failed without it was never sent.
     */
    suspend fun result(
        op: Op,
        commandId: String = UuidV7.make(),
        sentAt: Long = System.currentTimeMillis(),
        handedOff: () -> Unit = {},
    ): CommandResult {
        if (!online) throw ConnectionFailed("not_connected")
        val attempt = UuidV7.make()
        val waiting = Pending(commandId, handedOff)
        pending[attempt] = waiting
        launching.sending(op, attempt, commandId)
        core.call("send", "host" to id, "id" to attempt, "json" to op.message(attempt, commandId, sentAt))
        try {
            return withTimeout(RESULT_TIMEOUT) { waiting.result.await() }
        } catch (_: TimeoutCancellationException) {
            throw ConnectionFailed("timeout")
        } finally {
            // Given up: it doesn't go out after all, if it still waits for room on the channel.
            if (pending.remove(attempt) != null) core.call("cancel", "host" to id, "id" to attempt)
        }
    }

    /** As [result], but throws [CommandFailed] for one that isn't ok. */
    suspend fun send(
        op: Op,
        commandId: String = UuidV7.make(),
        sentAt: Long = System.currentTimeMillis(),
        handedOff: () -> Unit = {},
    ): CommandResult = result(op, commandId, sentAt, handedOff).also {
        if (!it.ok) throw CommandFailed(it.code, it.message, it.data)
    }

    /** Starts [op] on its own: [failed] gets what the user is told. */
    fun start(op: Op, failed: (String) -> Unit): Job = main.launch {
        try {
            send(op)
        } catch (e: Trouble) {
            failed(e.userText)
        }
    }

    // Images

    /** Uploads [image]. Kept in the cache, so this device shows its own copy. */
    suspend fun upload(image: PreparedImage, began: (String) -> Unit, progress: (Int) -> Unit): Attachment {
        val epoch = cache.epoch(id)
        val attachment = try {
            Transfer.upload(image.data, image.mime, ::result, began, progress)
        } catch (e: TransferRefused) {
            // It expired between attach.begin and the end: a new upload.
            if (e.code != "not_found") throw e
            Transfer.upload(image.data, image.mime, ::result, began, progress)
        }
        cache.store(image.data, attachment.id, id, epoch)
        return attachment
    }

    private suspend fun result(op: Op): CommandResult = result(op, UuidV7.make())

    /** Attachment [attachment] whole, from the cache or the Mac. */
    suspend fun image(attachment: String): ByteArray {
        cache.data(attachment, id)?.let { return it }
        val epoch = cache.epoch(id)
        return Transfer.download(attachment, ::result).also { cache.store(it, attachment, id, epoch) }
    }

    /** A file that [reply] names, from the Mac as it is now; with [asset], one its page needs. */
    suspend fun file(reply: ReplyFiles, path: String, asset: String? = null): FileData =
        FileTransfer.download(reply, path, asset, ::result)

    // What the Mac offers

    /** One page of the directories [agent] was used in, newest first. */
    suspend fun candidates(agent: String, query: String, cursor: String?): Page<LaunchCandidate> {
        val data = send(Op.launchCandidates(agent, query.ifEmpty { null }, cursor)).data
        return Page(data?.objects("candidates").orEmpty().mapNotNull(LaunchCandidate::of), data?.some("cursor"))
    }

    /** One page of [agent]'s past conversations in [path], newest first. */
    suspend fun history(agent: String, path: String, cursor: String?): Page<PastConversation> {
        val data = send(Op.launchHistory(agent, path, cursor)).data
        val page = Page(data?.objects("conversations").orEmpty().mapNotNull(PastConversation::of), data?.some("cursor"))
        // For the sessions of these conversations that have no title of their own.
        for (c in page.items) {
            val session = sessions["$agent:${c.id}"]
            if (session == null) {
                if (c.title != null) titles["$agent:${c.id}"] = c.title
            } else if (session.summary.label.isNullOrEmpty()) {
                session.conversationTitle = c.title
            }
        }
        return page
    }

    /** Asks the Mac for what [agent] takes. What it had stays if the Mac doesn't answer. */
    suspend fun loadModels(agent: String) {
        val data = try {
            send(Op.launchModels(agent)).data
        } catch (_: Trouble) {
            return
        }
        models[agent] = AgentModel.list(data)
        modes[agent] = LaunchSettings.permissionModes(data, agent)
        note(agent, data?.isOn("resume") == true)
    }

    /**
     * Asks the Mac what [agent] runs with in [path] when nothing is chosen; null: wherever. What it said
     * before is dropped first, as it may have changed; a Mac that can't say (an older one) has none.
     */
    suspend fun loadDefaults(agent: String, path: String? = null) {
        if (!online) return
        launchDefaults.remove(agent to path)
        launchDefaults[agent to path] = try {
            LaunchSettings.checked(send(Op.launchDefaults(agent, path)).data?.obj("defaults"))
        } catch (_: Trouble) {
            null
        }
    }

    /** As the Mac said. Never what it said of another place: a project may be set up to ask about more. */
    fun defaults(agent: String, path: String? = null): LaunchSettings? = launchDefaults[agent to path]

    /** Whether the Mac is still to say what [agent] runs with in [path], and may. */
    fun awaitsDefaults(agent: String, path: String? = null) = online && (agent to path) !in launchDefaults

    /** What of [settings], launched with in [path], isn't the Mac's default there: the next New Session starts from it. */
    fun own(settings: LaunchSettings, agent: String, path: String): LaunchSettings =
        SettingsDraft.of(agent, settings, catalog = models[agent].orEmpty()).use(this, path).own

    private fun note(agent: String, takesResume: Boolean) {
        resumes = if (takesResume) resumes + agent else resumes - agent
    }

    /** The Mac said what it takes for [agent], and doesn't resume its conversations. */
    fun cannotResume(agent: String) = agent in models && agent !in resumes

    /** It hasn't said, or it didn't resume conversations, which it does once it is updated. */
    fun asksAgain(agent: String) = agent !in resumes || agent !in models

    /** A Mac too old for it gets the device's own built-ins. */
    suspend fun loadCommands(session: SessionModel) {
        if (!online || session.commandsState == CommandsState.Loading) return
        session.commandsLoading()
        try {
            session.commandsLoaded(SlashCommand.list(send(Op.commandsList(session.id)).data))
        } catch (e: Trouble) {
            if ((e as? CommandFailed)?.code == "unsupported") {
                session.commandsLoaded(SlashCommand.fallback(session.summary.surface == SessionSummary.LAUNCHED), true)
            } else {
                session.commandsFailed(e.userText)
            }
        }
    }

    // Launches

    val launching = Launching(this, kept)
    val launches: Map<String, Launch> get() = launching.launches
    val stopFailures: Set<String> get() = launching.stopFailures

    /** The launch that started [session], if this device knows it. */
    fun launchOf(session: String): Launch? = launching.of(session)

    /** Whether [request] fits in one channel message. */
    fun fits(request: LaunchRequest) =
        Op.launchStart(request).message(UuidV7.make(), UuidV7.make(), System.currentTimeMillis()).toByteArray().size <= MAX_MESSAGE

    /**
     * Starts [request]; the launch id. What happens next arrives as events. Sent again with the
     * same [commandId] ([resent]), it starts nothing more and gets the same id. [images]: those
     * written with the request's draft, which go with it.
     *
     * A resume goes only to a Mac that takes it (one that doesn't would start a new conversation),
     * and a copy only to one that makes them: this connection is asked first.
     */
    suspend fun launch(
        request: LaunchRequest,
        commandId: String = UuidV7.make(),
        sentAt: Long = System.currentTimeMillis(),
        resent: Boolean = false,
        images: ImageDraft? = null,
        handedOff: () -> Unit = {},
    ): String {
        if (request.resume != null) {
            val welcome = welcomes
            val data = send(Op.launchModels(request.agent)).data
            note(request.agent, data?.isOn("resume") == true)
            if (request.agent !in resumes || request.copy && data?.isOn("copy") != true || welcome != welcomes) {
                throw CommandFailed("unsupported")
            }
        }
        // Kept from before it goes: what becomes of its instruction may be told ahead of the answer.
        launching.keep(request, null, commandId)
        val launch = launchId(send(Op.launchStart(request), commandId, sentAt, handedOff)) ?: throw CommandFailed("bad_response")
        launching.keep(request, launch, commandId)
        launching.giveDraft(request.draft, launch, images)
        launching.accepted(Launch(launch, request.agent, request.candidate.path, request.worktree, Launch.STARTING), resent)
        return launch
    }

    /** Whether launch [launch] starts; null when neither its session nor its failure came in two minutes. */
    suspend fun started(launch: String): Boolean? = withTimeoutOrNull(120_000) {
        while (true) {
            when (launches[launch]?.state) {
                Launch.BOUND -> return@withTimeoutOrNull true
                Launch.STARTING, null -> delay(200)
                else -> return@withTimeoutOrNull false
            }
        }
        @Suppress("UNREACHABLE_CODE")
        null
    }

    /**
     * End for a launched session, as it is now: it names the launch the session runs in, so one that
     * arrives after the conversation was resumed ends nothing of the new launch.
     */
    fun endCommand(session: SessionModel): Op {
        val launch = session.summary.launchId
            ?: launches.values.find { it.session == session.id && (it.active || it.id in stopFailures) }?.id
        return Op.sessionEnd(session.id, launch)
    }

    /**
     * Goes on in a copy of [session]'s conversation, which another Codex has open, with what the
     * composer has as its first instruction. That stays there until the copy is.
     */
    fun continueInCopy(session: SessionModel) {
        val copy = session.copy
        if (copy.starting || session.elsewhere == null) return
        copy.starting = true
        main.launch(start = CoroutineStart.UNDISPATCHED) {
            try {
                val draft = session.draft
                val agent = session.summary.agent
                // A skill goes as the agent takes it, as in an instruction.
                val named = SlashPalette.named(draft, session.paletteCommands, agent)
                    ?.takeIf { (command, _) -> command.run == SlashCommand.Run.AGENT }
                    ?.let { (command, args) -> PromptCommand(command.name, args).text(agent) }
                val uploaded = if (session.images.isEmpty) null else session.images.upload(this@HostConnection)
                val request = session.resumeRequest(session.summary.settings, copy = true)
                    ?.copy(prompt = named ?: draft.trim(), attachments = uploaded?.ids.orEmpty())
                    ?: throw CommandFailed("not_found")
                if (!fits(request)) throw CommandFailed("too_large")
                val command = copy.attempts.commandId(request)
                val sent = CopyInProgress.Sent(command, draft, uploaded)
                val launch = launch(request, command, handedOff = { copy.sent = sent })
                copy.sent = null
                launching.waitForCopy(session, launch, sent)
            } catch (e: Trouble) {
                // With its answer lost, the Mac may have taken it: a launch that names it says so.
                if (copy.launch != null) return@launch
                copy.starting = false
                copy.attempts.failed(e)
                if (e is CommandFailed) {
                    copy.sent = null
                    if (e.code == "bad_attachment") session.images.forgetUploads()
                }
                // An image that can't be sent says why itself.
                if (e !is NotUploaded) copy.error = LaunchRefusal.text(e, LaunchRefusal.Kind.RESUME)
            }
        }
    }

    // The side chat

    fun ask(question: String, session: SessionModel) {
        val exchange = session.side.begin(question)
        main.launch {
            try {
                send(Op.sideAsk(session.id, exchange.side, question), exchange.id)
            } catch (e: Trouble) {
                session.side.failed(exchange.id, e.userText)
            }
        }
    }

    /** `/btw`'s question: asked at once, or left in the sheet's draft while an answer is on its way. */
    fun askOrKeep(question: String, session: SessionModel) =
        if (session.side.asking == null) ask(question, session) else session.side.addToDraft(question)

    suspend fun stopAsking(session: SessionModel) {
        val asking = session.side.asking ?: return
        send(Op.sideCancel(session.id, asking.side, asking.id))
    }

    /** Ends the side chat, once the Mac has. Throws, with it as it was, when the Mac didn't get it. */
    suspend fun clearSideChat(session: SessionModel) {
        val side = session.side.clear() ?: return
        try {
            send(Op.sideClear(session.id, side))
            session.side.forget(side)
        } catch (e: Trouble) {
            if (session.side.notCleared(side)) throw e
        }
    }

    companion object {
        private const val RESULT_TIMEOUT = 30_000L

        /** The most a channel message holds. */
        const val MAX_MESSAGE = 256 * 1024

        fun launchId(result: CommandResult): String? = result.data?.str("launch")
    }
}
