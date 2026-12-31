package dev.hsbrysk.denrei.model

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.hsbrysk.denrei.core.SessionCore
import dev.hsbrysk.denrei.tr
import java.io.File
import java.nio.ByteBuffer
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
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

        /** Waiting to try again, or to be asked to ([gaveUp]), with the reason. */
        class Failed(private val say: () -> String) : State {
            val why: String get() = say()
        }
    }

    val id: String = record.str("id")!!

    /** The Mac as the core stored it last. */
    var record by mutableStateOf(record)
        private set
    /** The most bytes of a video the Mac takes with an instruction; null: it takes none. */
    var videoBytes by mutableStateOf<Int?>(null)
        private set
    /** The Mac's own name. */
    var ownName by mutableStateOf(record.str("name").orEmpty())
        private set

    /** Its name as the user sees it: theirs for it, or its own. */
    val name get() = record.str("alias") ?: ownName

    /** The name being written for it when the lock took Rename away. */
    private var nameWritten: String? = null

    /** Rename opens with this: its name, or what the lock took away. */
    fun nameToEdit(): String = (nameWritten ?: name).also { nameWritten = null }

    fun keepName(name: String) {
        nameWritten = name
    }

    /** The Mac uses no internet path. */
    val localOnly get() = record.isOn("local_only")

    /** Whether the Mac takes addresses for notifications; null until it said. */
    val notifies get() = record.bool("notify")
    val hubLinkOn get() = !record.isOn("hub_link_off")
    var state by mutableStateOf<State>(State.Offline)
        private set
    val online get() = state == State.Online

    /** As many tries in a row failed as the core makes: it waits until the user asks, or the network changes. */
    var gaveUp by mutableStateOf(false)
        private set

    /** How a try failed since the Mac was last online, or since the user asked to try. */
    private var missed by mutableStateOf<State?>(null)

    /**
     * The state as it is shown: once a try failed, that it did and why, also while the Mac is tried
     * again by itself, so that a Mac that is off doesn't change to connecting and back with each try.
     */
    val shown get() = if (state == State.Connecting) missed ?: state else state

    /** Not connected, as shown. */
    val away get() = shown != State.Online && shown != State.Connecting

    /** Denrei for Mac's version, once it said so in this run of the app. */
    var version by mutableStateOf<String?>(null)
        private set

    /** When the try under way began, while connecting. */
    var connectingSince by mutableStateOf<Long?>(null)
        private set

    /** Over the internet, while online. */
    var overInternet by mutableStateOf(false)
        private set

    /** The hub the channel, or the try under way, goes through. */
    val hub get() = through?.name
    private var through by mutableStateOf<Hub?>(null)

    /** ...and the last try that failed. */
    private var failedThrough: Hub? = null
    private var failure: ConnectionFailed? = null

    /** The way to the Mac: the one the channel goes, or the one the last try failed on. Null before either. */
    val route: Route? get() = when (shown) {
        State.Online -> Route(hub.takeIf { overInternet }, if (overInternet) "internet" else "local", true, null)
        is State.Failed -> {
            // Which side to update stands through later failures, as in the reason below the drawing.
            // It has nothing to do with a hub that a later try went through.
            val earlier = outdated?.takeIf { failure?.outdated != it }
            val through = failedThrough?.name.takeIf { earlier == null }
            val error = earlier?.let { ConnectionFailed(jsonOf("code" to "outdated", "side" to it)) } ?: failure
            error?.broke(through != null)?.let { Route(through, it.str("over"), false, it.str("at")) }
        }
        else -> null
    }

    private class Hub(val id: String?, name: String) {
        var name by mutableStateOf(name)
    }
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
    private val sessionCore = SessionCore()

    val sessions = mutableStateMapOf<String, SessionModel>()

    /** The models of each agent's catalog, and the permission modes it takes; none until asked. */
    val models = mutableStateMapOf<String, List<AgentModel>>()
    val modes = mutableStateMapOf<String, List<String>>()

    /** What each agent runs with in a directory, or wherever (null), as the Mac last said; null when it couldn't. */
    private val launchDefaults = mutableStateMapOf<Pair<String, String?>, LaunchSettings?>()

    /** The agents whose conversations the Mac resumes. */
    var resumes by mutableStateOf(setOf<String>())
        private set

    /** What End Sessions lists: the sessions whose agents still run, and the launches still starting. */
    var ends by mutableStateOf<List<EndItem>>(emptyList())
        private set

    /** New Session, while it is open, or was when the lock closed it. */
    var form: LaunchForm? = null
        internal set

    /** Opens New Session, or again the one the lock closed. */
    fun newSession(preferences: Preferences): LaunchForm = form ?: LaunchForm(this, preferences).also {
        form = it
        it.open()
    }

    /** The Resume sheet that is open. */
    internal var resume: ResumeForm? = null
        private set

    /** Opens the Resume sheet for [session]. [opens]: the launch the Mac took. */
    fun resuming(session: SessionModel, preferences: Preferences, opens: (String) -> Unit): ResumeForm =
        ResumeForm(this, preferences, opens).also {
            resume = it
            it.open(session.id)
        }

    internal fun closed(form: ResumeForm) {
        if (resume === form) resume = null
    }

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
    fun sessions(section: Section): List<SessionModel> = sessions.values.filter { it.section == section }.sortedWith(RECENT_FIRST)

    val needsAttention get() = sessions.values.count { it.section == Section.NEEDS_YOU }

    /** When any of its sessions was last active. */
    val lastActivity get() = sessions.values.maxOfOrNull { it.lastActivity } ?: 0

    /** A launch has no answer yet, or was refused and that wasn't read: New Session tells, also offline. */
    val hasLaunchToTell get() = launching.unanswered != null || launching.settled?.refusal != null

    /** Has the core do [what] in [session], and shows what changed. Its answer. */
    fun did(session: String, what: String, vararg fields: Pair<String, Any?>): JsonElement? = take(sessionCore.did(session, what, *fields))

    /** Tells the core what it goes by beside the Mac's messages. */
    private fun knows() {
        val catalogs = models.mapValues { (agent, models) -> jsonOf("models" to models.json, "modes" to modes[agent].orEmpty()) }
        val defaults = launchDefaults.map { (of, runs) -> jsonOf("agent" to of.first, "path" to of.second, "runs" to runs?.json) }
        take(sessionCore.knows(online, resumes, JsonObject(catalogs), JsonArray(defaults)))
    }

    /** ...or do it in New Session, which has [images]. */
    internal fun formDid(form: Long, what: JsonObject, images: List<ImageChip>): JsonElement? {
        launching.lend(images)
        return take(sessionCore.form(form, what, images.map { it.id }))
    }

    /** ...or in the Resume sheet. */
    internal fun resumeDid(form: Long, what: JsonObject): JsonElement? = take(sessionCore.resume(form, what))

    /** ...or do it about the Mac's launches. */
    fun launchesDid(what: String, vararg fields: Pair<String, Any?>): JsonElement? = take(tell(what, jsonOf(*fields)))

    /** Only asks the core, for [Launching] to begin with. */
    fun tell(what: String, fields: JsonObject): JsonObject? = sessionCore.did(what, fields)

    /** Shows what changed, of a session new here too; the answer that came with it. */
    private fun take(said: JsonObject?): JsonElement? {
        said?.obj("launches")?.let(launching::take)
        for (change in said?.objects("changes").orEmpty()) {
            val id = change.str("s") ?: continue
            val session = sessions[id] ?: SessionModel(change.obj("set")?.obj("summary")?.let(SessionSummary::of) ?: continue, this).also { sessions[id] = it }
            val open = !session.summary.closed
            session.take(change)
            if (open && session.summary.closed) closed(session)
        }
        said?.obj("form")?.let { form?.take(it) }
        said?.obj("resume")?.let { resume?.take(it) }
        said?.obj("drafts")?.let(launching::keep)
        said?.list("ends")?.let { ends = it.filterIsInstance<JsonObject>().map(EndItem::of) }
        launching.letGo()
        return said?.get("answer")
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
        ownName = record.str("name") ?: ownName
    }

    /** The Mac [id] is called [name] now: it may be the hub this one is reached through. */
    fun renamed(id: String, name: String) {
        listOfNotNull(through, failedThrough).filter { it.id == id }.forEach { it.name = name }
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

    /** [json]: the message as it came, for the core. */
    fun message(message: ServerMessage, json: String) {
        when (message) {
            is ServerMessage.Welcomed -> welcomed(message.welcome, json)
            is ServerMessage.CaughtUp -> nowCaughtUp(json)
            is ServerMessage.Happened -> happened(message.event, json)
            is ServerMessage.Answered -> answered(message.result)
            is ServerMessage.SidePartial -> take(sessionCore.said(json))
        }
    }

    /** The user asked to try again: what failed before doesn't count. */
    internal fun triesAgain() {
        missed = null
    }

    private fun changed(o: JsonObject) {
        val was = state
        val error = o.obj("error")?.let(::ConnectionFailed)
        val hub = o.str("hub")?.let { Hub(o.str("hub_id"), it) }
        through = hub
        if (o.str("state") == "failed") {
            failedThrough = hub
            failure = error
        }
        progress = o.str("progress")
        overInternet = o.str("path") == "internet"
        state = when (o.str("state")) {
            "online" -> State.Online
            "connecting" -> State.Connecting
            "failed" -> State.Failed { error?.connecting(name, hub?.name).orEmpty() }
            else -> State.Offline
        }
        gaveUp = o.isOn("gave_up")
        missed = if (state == State.Connecting) missed else state.takeIf { it is State.Failed }
        knows()
        connectingSince = if (state != State.Connecting) null else connectingSince.takeIf { was == state } ?: System.currentTimeMillis()
        if (error != null) {
            // Not for one that says which side to update: forgetting the Mac wouldn't help.
            refused = error.refused && error.outdated == null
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

    private fun welcomed(w: Welcome, json: String) {
        // A new channel: the results still to come on the last one are lost with it.
        failPending(ConnectionFailed("disconnected"))
        welcomes += 1
        refused = false
        outdated = null
        outdatedByMac = false
        replaying = true
        ownName = w.name
        videoBytes = w.videoBytes
        version = w.version
        take(sessionCore.said(json))
    }

    private fun nowCaughtUp(json: String) {
        replaying = false
        take(sessionCore.said(json))
        goOn()
    }

    /** Uploads cut off by the connection go on, also of drafts not shown now, and so do shares. */
    private fun goOn() {
        sessions.values.forEach { it.images.resume(this) }
        form?.images?.resume(this)
        ready()
    }

    private fun happened(e: Event, json: String) {
        // Before: a session new here that needs you changes that too.
        val before = sessions[e.s]
        val needed = before?.let { it.section == Section.NEEDS_YOU }
        take(sessionCore.said(json, before?.images?.known))
        val session = sessions[e.s] ?: return
        if (!replaying && (session.section == Section.NEEDS_YOU) != needed) needsYouChanged()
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
        return Transfer.download(attachment, ::result).also { cache.store(ByteBuffer.wrap(it), attachment, id, epoch) }
    }

    /** The video [attachment] as a file to play, from the cache or the Mac. [progress]: how much is here, 0 to 1. */
    suspend fun video(attachment: String, progress: (Float) -> Unit): File {
        cache.file(attachment, id)?.let { return it }
        val epoch = cache.epoch(id)
        cache.store(attachment, id, epoch) { file ->
            Transfer.download(attachment, file, ::result) { here, all -> progress(here.toFloat() / all) }
        }
        return cache.file(attachment, id) ?: throw Said(say("This video can't be read."))
    }

    /** A file that [reply] names, from the Mac as it is now; with [asset], one its page needs. */
    suspend fun file(reply: ReplyFiles, path: String, asset: String? = null): FileData =
        FileTransfer.download(reply, path, asset, ::result)

    // What the Mac offers

    /** Asks the Mac for what [agent] takes. What it had stays if the Mac doesn't answer. */
    suspend fun loadModels(agent: String) {
        val data = try {
            send(Op.launchModels(agent)).data
        } catch (_: Trouble) {
            return
        }
        val (models, modes) = AgentModel.catalog(data, agent)
        this.models[agent] = models
        this.modes[agent] = modes
        note(agent, data?.isOn("resume") == true)
    }

    /**
     * Asks the Mac what [agent] runs with in [path] when nothing is chosen; null: wherever. What it said
     * before is dropped first, as it may have changed; a Mac that can't say (an older one) has none.
     */
    suspend fun loadDefaults(agent: String, path: String? = null) {
        if (!online) return
        launchDefaults.remove(agent to path)
        knows()
        launchDefaults[agent to path] = try {
            LaunchSettings.checked(send(Op.launchDefaults(agent, path)).data?.obj("defaults"))
        } catch (_: Trouble) {
            null
        }
        knows()
    }

    /** As the Mac said. Never what it said of another place: a project may be set up to ask about more. */
    fun defaults(agent: String, path: String? = null): LaunchSettings? = launchDefaults[agent to path]

    /** Whether the Mac is still to say what [agent] runs with in [path], and may. */
    fun awaitsDefaults(agent: String, path: String? = null) = online && (agent to path) !in launchDefaults

    /** What of [settings], launched with in [path], isn't the Mac's default there: the next New Session starts from it. */
    fun own(settings: LaunchSettings, agent: String, path: String): LaunchSettings =
        SettingsDraft.of(agent, settings, catalog = models[agent].orEmpty()).use(this, path).shown.own

    private fun note(agent: String, takesResume: Boolean) {
        resumes = if (takesResume) resumes + agent else resumes - agent
        knows()
    }

    /** The Mac said what it takes for [agent], and doesn't resume its conversations. */
    fun cannotResume(agent: String) = agent in models && agent !in resumes

    /** It hasn't said, or it didn't resume conversations, which it does once it is updated. */
    fun asksAgain(agent: String) = agent !in resumes || agent !in models

    /** Asks for the slash commands of [session]. [old]: only if there are none, or they are old. */
    suspend fun loadCommands(session: SessionModel, old: Boolean = false) {
        if (!online || !session.loadsCommands(old)) return
        try {
            session.commandsListed(send(Op.commandsList(session.id)).data)
        } catch (e: Trouble) {
            if ((e as? CommandFailed)?.code == "unsupported") session.commandsUnsupported() else session.commandsFailed(e.words())
        }
    }

    /** The directories its agents were used in last, whichever it was; null when the Mac says none. */
    suspend fun recentDirectories(): List<RecentDirectory>? {
        val lists = Agent.all.mapNotNull { agent ->
            try {
                jsonOf("agent" to agent, "data" to send(Op.launchCandidates(agent, null, null)).data)
            } catch (_: Trouble) {
                null
            }
        }
        if (lists.isEmpty()) return null
        return (SessionCore.ask("recent", JsonArray(lists)) as? JsonArray).orEmpty().mapNotNull { (it as? JsonObject)?.let(RecentDirectory::of) }
    }

    // Launches

    val launching = Launching(this, kept)
    val launches: Map<String, Launch> get() = launching.launches
    val stopFailures: Set<String> get() = launching.stopFailures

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
    fun endCommand(session: SessionModel): Op = Op.sessionEnd(session.id, session.may.launch)

    /**
     * Goes on in a copy of [session]'s conversation, which another Codex has open, with what the
     * composer has as its first instruction. That stays there until the copy is.
     */
    fun continueInCopy(session: SessionModel) {
        val copy = session.copy
        if (copy.starting || !session.may.copy) return
        copy.begin()
        main.launch(start = CoroutineStart.UNDISPATCHED) {
            try {
                val draft = session.draft
                // A skill goes as the agent takes it, as in an instruction.
                val text = session.instruction().text
                val uploaded = if (session.images.isEmpty) null else session.images.upload(this@HostConnection)
                val request = session.resumeRequest(session.summary.settings, copy = true)
                    ?.copy(prompt = text, attachments = uploaded?.ids.orEmpty())
                    ?: throw CommandFailed("not_found")
                if (!fits(request)) throw CommandFailed("too_large")
                val command = copy.command(request)
                val sent = CopyInProgress.Sent(command, draft, uploaded)
                copy.taken(launch(request, command, handedOff = { copy.sent(sent) }), sent)
            } catch (e: Trouble) {
                // An image that can't be sent says why itself.
                copy.failed(e, if (e is NotUploaded) null else LaunchRefusal.words(e, LaunchRefusal.Kind.RESUME))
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
                session.side.failed(exchange.id, e.words())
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

        /** By id too, so that those of the same time keep their places. */
        val RECENT_FIRST = compareByDescending<SessionModel> { it.placedAt }.thenBy { it.id }

        /** The most a channel message holds. */
        const val MAX_MESSAGE = 256 * 1024

        fun launchId(result: CommandResult): String? = result.data?.str("launch")
    }
}

/** The way from this device to a Mac, as it is drawn. */
data class Route(
    /** The Mac it goes through: over the internet to that one, and on over its local network. */
    val hub: String?,
    /** `internet` or `local`: what it goes over up to the first Mac. Null when a failure doesn't say. */
    val over: String?,
    /** The channel is there. */
    val live: Boolean,
    /**
     * Where it failed, null when that isn't known either: `device`, `start` (right after it), `way` (up to the
     * first Mac), `hub`, `onward` (from that one to the other) or `mac`.
     */
    val broke: String?,
)
