package dev.hsbrysk.denrei.model

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject

/**
 * New Session (docs/spec/07-ios-app.md#new-session). It outlives its sheet when the lock closes that,
 * so what was written is there again. The rules are the core's (`daemon/crates/denrei-app/src/form.rs`):
 * this has what is shown, asks the Mac what the core wants asked, and has the images.
 */
class LaunchForm internal constructor(private val host: HostConnection, private val preferences: Preferences) {
    /** Which form it is to the core. */
    private var n = 0L

    var agent by mutableStateOf(preferences.lastAgent)
        private set
    var query by mutableStateOf("")
        private set

    /** The directories listed. */
    var candidates by mutableStateOf(listOf<LaunchCandidate>())
        private set
    var more by mutableStateOf(false)
        private set
    var loading by mutableStateOf(false)
        private set
    private var notLoaded by mutableStateOf<JsonElement?>(null)
    val loadError: String? get() = notLoaded.saidIfAny()
    private var loadedAgain by mutableStateOf<JsonElement?>(null)

    /** The Mac's list changed under the cursor, so it was loaded again from the start. */
    val reloaded: String? get() = loadedAgain.saidIfAny()

    /** Another list is to be loaded whenever this is another. */
    var generation by mutableStateOf(0L)
        private set
    var selected by mutableStateOf<LaunchCandidate?>(null)
        private set

    /** The directory picked, while the list doesn't have it. */
    private var apart by mutableStateOf<LaunchCandidate?>(null)

    /** The directories to pick from as they show: the one picked stays in sight, also when a search doesn't find it. */
    val directories get() = listOfNotNull(apart) + candidates

    /** Those in the form itself: the latest, and the one picked. */
    var few by mutableStateOf(listOf<LaunchCandidate>())
        private set

    /** There are others, in the list. */
    var further by mutableStateOf(false)
        private set

    /** The Mac listed the agent's directories. */
    var known by mutableStateOf(false)
        private set

    /** The list of all of them is shown. */
    var choosing by mutableStateOf(false)
        private set

    fun showDirectories(shown: Boolean) {
        choosing = shown
        if (query.isNotEmpty()) search("")
    }

    var worktree by mutableStateOf(false)
        private set
    private var written by mutableStateOf("")
    var prompt: String
        get() = written
        set(value) = tell("write", value)
    val images = ImageDraft()
    private var settings by mutableStateOf(SettingsDraft(agent))
    var draft: SettingsDraft
        get() = settings
        set(value) = tell("settings", value.json)

    /** The conversation picked to go on with; null: a new one. */
    var picked by mutableStateOf<PastConversation?>(null)
        private set

    /** The conversations to pick from are shown, and what they are searched for. */
    var picking by mutableStateOf(false)
        private set
    var searched by mutableStateOf("")

    fun showConversations(shown: Boolean) {
        picking = shown
        searched = ""
    }

    /** Those of the directory picked. */
    var past by mutableStateOf(PastList())
        private set
    var showsHistory by mutableStateOf(false)
        private set

    /** Open, for a conversation the Mac has open: it is only read here. */
    var opens by mutableStateOf(false)
        private set
    private var able by mutableStateOf(false)

    /** Launch sends the unanswered request again, or is under way: the choices can't change. */
    var locked by mutableStateOf(false)
        private set

    /** The unanswered launch is being changed. It stays kept until another request is sent. */
    var editing by mutableStateOf(false)
        private set
    var launching by mutableStateOf(false)
        private set

    /** The unanswered request is shown, with what can be done about it: not while one is sent for the first time. */
    var tellsUnanswered by mutableStateOf(false)
        private set

    /** What the conversation picked does at the Mac, while what becomes of that is asked. */
    var asking by mutableStateOf<AtMac?>(null)
        private set
    private var failure by mutableStateOf<JsonElement?>(null)
    val error: String? get() = failure.saidIfAny()

    /** The launch the Mac took: its screen opens in place of the form. */
    var launched by mutableStateOf<String?>(null)
        private set

    val hasWritten get() = prompt.isNotBlank() || !images.isEmpty
    val ready get() = able && images.sendable

    /** Has the core do [what], and shows what changed. Its answer. */
    private fun did(what: String, with: Any? = jsonOf()): JsonElement? =
        host.formDid(n, if (with == null) JsonObject(mapOf(what to JsonNull)) else jsonOf(what to with), images.chips)

    private fun tell(what: String, with: Any? = jsonOf()) {
        did(what, with)
    }

    internal fun open() {
        val remembered = Agent.all.associateWith { preferences.launchSettings(it).json }
        tell("open", jsonOf("agent" to agent, "remembered" to JsonObject(remembered)))
    }

    /** What is written goes to the composer of [session], which is opened in place of this form. */
    fun give(session: SessionModel) {
        val given = images.handOver()
        host.launching.lend(given)
        session.given(prompt, given.map { it.id })
    }

    /** Given up, not only closed by the lock. */
    fun cancel() {
        val keeps = (did("cancel") as? JsonArray).orEmpty().mapNotNull { it.text }
        host.form = null
        images.clear(keeps.toSet())
    }

    /**
     * New Session of another Mac, in place of this one: what is written goes along. If the other one
     * can't take it, having something of its own, each keeps what it has.
     */
    fun move(to: HostConnection): LaunchForm {
        val other = to.newSession(preferences)
        if (other === this) return this
        val takes = !locked && !other.locked
        if (takes && !other.hasWritten && other.agent != agent) other.pick(agent)
        if (!locked && hasWritten && (other.locked || other.hasWritten)) return other
        if (takes && hasWritten) {
            other.prompt = prompt
            other.images.take(images.handOverToAnotherMac(), to)
        }
        cancel()
        return other
    }

    // Picking

    fun pick(agent: String) {
        preferences.lastAgent = agent
        tell("agent", agent)
    }

    fun search(text: String) = tell("search", text)

    fun pick(candidate: LaunchCandidate) = tell("directory", candidate.path)

    /** One picked before the form was opened, with its agent. */
    fun place(recent: RecentDirectory) {
        if (!locked) tell("place", recent.json)
    }

    fun pick(conversation: PastConversation?) = tell("conversation", conversation?.id)

    fun chooseWorktree(on: Boolean) = tell("worktree", on)

    fun change() = tell("change")

    fun sendAsItWas() = tell("as_it_was")

    // The lists

    /** The list from the start. */
    fun reload() = tell("reload")

    fun connected() = tell("connected")

    suspend fun load(more: Boolean) {
        val wanted = did("load", jsonOf("more" to more)) as? JsonObject ?: return
        val asked = wanted.long("asked")
        try {
            val data = host.send(Op.launchCandidates(wanted.str("agent").orEmpty(), wanted.str("query"), wanted.str("cursor"))).data
            tell("listed", jsonOf("asked" to asked, "data" to data))
        } catch (e: Trouble) {
            val why = LaunchRefusal.words(e, LaunchRefusal.Kind.CANDIDATES)
            tell("not_listed", jsonOf("asked" to asked, "more" to more, "code" to codeOf(e), "why" to why))
        } finally {
            tell("load_over", jsonOf("asked" to asked))
        }
    }

    /** While a page brings nothing new that [shows], the one after it is asked for too, up to a few of them. */
    suspend fun loadHistory(more: Boolean, shows: (PastConversation) -> Boolean = { true }) {
        val wanted = did("history", jsonOf("more" to more)) as? JsonObject ?: return
        val (agent, path) = wanted.str("agent").orEmpty() to wanted.str("path").orEmpty()
        var page = wanted.obj("page")
        val asked = page?.long("asked")
        try {
            while (page != null) {
                page = try {
                    val data = host.send(Op.launchHistory(agent, path, page.str("cursor"))).data
                    val said = did("history_listed", jsonOf("asked" to asked, "agent" to agent, "data" to data)) as? JsonObject
                    val new = said?.strings("new").orEmpty().toSet()
                    if (past.list.any { it.id in new && shows(it) }) return
                    said?.obj("next")
                } catch (e: Trouble) {
                    did("history_not_listed", jsonOf("asked" to asked, "code" to codeOf(e), "why" to e.words())) as? JsonObject
                }
            }
        } finally {
            tell("history_over", jsonOf("asked" to asked))
        }
    }

    private fun codeOf(e: Trouble) = (e as? CommandFailed)?.code.orEmpty()

    // Launching

    /** [takeOver]: chosen for what [asking] says. */
    fun launch(takeOver: TakeOver? = null) {
        val said = did("launch", jsonOf("take_over" to takeOver?.json)) as? JsonObject ?: return
        if (said.obj("send") != null) return go(said)
        val request = LaunchRequest.of(said.obj("request")) ?: return
        if (!images.sendable) return
        if (!host.fits(request)) {
            return tell("unsendable", jsonOf("why" to LaunchRefusal.words(CommandFailed("too_large"), LaunchRefusal.Kind.START)))
        }
        // One opened to be read has a draft: nothing is sent to the agent.
        if (images.isEmpty || request.draft != null) return send(request)
        // The images first: their ids are part of the request.
        tell("upload")
        main.launch(start = CoroutineStart.UNDISPATCHED) {
            try {
                var ids: List<String>
                do {
                    ids = images.upload(host).ids
                } while (did("uploaded", jsonOf("ids" to ids)).isTrue)
                send(request.copy(attachments = ids))
            } catch (e: Trouble) {
                // The chip says why.
                tell("not_uploaded", jsonOf("why" to e.words().takeIf { _ -> e !is NotUploaded }))
            }
        }
    }

    fun notTaken() = tell("not_taken")

    private fun send(request: LaunchRequest) {
        (did("send", jsonOf("request" to request.json)) as? JsonObject)?.let(::go)
    }

    private fun go(said: JsonObject) {
        val o = said.obj("send")
        val attempt = UnansweredLaunch.of(o) ?: return
        val request = attempt.request
        val command = attempt.commandId
        val kind = if (request.resume == null) LaunchRefusal.Kind.START else LaunchRefusal.Kind.RESUME
        preferences.remember(LaunchSettings.of(o?.obj("own")), request.agent)
        main.launch(start = CoroutineStart.UNDISPATCHED) {
            var handed = false
            try {
                val launch = host.launch(request, command, attempt.sentAt, o?.isOn("resent") == true, images) { handed = true }
                tell("taken", jsonOf("command" to command, "launch" to launch))
            } catch (e: CommandFailed) {
                val inApp = e.answer?.code == "codex_open_in_app"
                val why = LaunchRefusal.words(e, kind)
                val again = did("refused", jsonOf("command" to command, "code" to codeOf(e), "why" to why, "in_app" to inApp)).text
                if (again != null) loadHistory(false) { it.id == again }
                tell("over", jsonOf("gone" to (e.code == "not_found")))
            } catch (e: Trouble) {
                tell("lost", jsonOf("command" to command, "handed" to handed, "why" to LaunchRefusal.words(e, kind)))
            }
        }
    }

    /** The answer to a launch whose wait was given up, maybe while this was closed. */
    fun showSettled() = tell("settled")

    /** The refusal, or what went wrong, was read. */
    fun acknowledge() = tell("read")

    // What the core says

    internal fun take(o: JsonObject) {
        if (n == 0L) n = o.long("n") ?: 0
        if (o.long("n") != n) return
        o.obj("set")?.forEach { (field, value) -> set(field, value) }
        for (done in o.list("images").orEmpty()) {
            fun ids(what: String) = (done as? JsonObject)?.takeIf { what in it }?.strings(what)
            ids("keep")?.let { images.keep(it, host) }
            ids("take")?.let { images.take(host.launching.written(it), host) }
            ids("forget")?.let(images::forgetUploads)
            when (done.text) {
                "forget_all" -> images.forgetUploads()
                "hand_over" -> images.handOver()
            }
        }
        if (launched != null && host.form === this) host.form = null
    }

    private fun directories(value: JsonElement) = (value as? JsonArray).orEmpty().mapNotNull { (it as? JsonObject)?.let(LaunchCandidate::of) }

    private fun set(field: String, value: JsonElement) {
        val o = value as? JsonObject
        when (field) {
            "agent" -> agent = value.text.orEmpty()
            "query" -> query = value.text.orEmpty()
            "candidates" -> candidates = directories(value)
            "more" -> more = value.isTrue
            "loading" -> loading = value.isTrue
            "load_error" -> notLoaded = value
            "reloaded" -> loadedAgain = value
            "generation" -> generation = value.number ?: 0
            "selected" -> selected = o?.let(LaunchCandidate::of)
            "few" -> few = directories(value)
            "further" -> further = value.isTrue
            "known" -> known = value.isTrue
            "apart" -> apart = o?.let(LaunchCandidate::of)
            "worktree" -> worktree = value.isTrue
            "prompt" -> written = value.text.orEmpty()
            "draft" -> settings = SettingsDraft.of(o ?: return)
            "picked" -> picked = o?.let(PastConversation::of)
            "past" -> past = PastList.of(o ?: return)
            "shows_history" -> showsHistory = value.isTrue
            "opens" -> opens = value.isTrue
            "ready" -> able = value.isTrue
            "locked" -> locked = value.isTrue
            "editing" -> editing = value.isTrue
            "launching" -> launching = value.isTrue
            "tells_unanswered" -> tellsUnanswered = value.isTrue
            "asking" -> asking = AtMac.of(o)
            "error" -> failure = value
            "launched" -> launched = value.text
        }
    }
}
