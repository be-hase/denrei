package dev.hsbrysk.denrei.model

import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.hsbrysk.denrei.tr
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.launch

/**
 * New Session (docs/spec/07-ios-app.md#new-session). It outlives its sheet when the lock closes that,
 * so what was written is there again.
 */
class LaunchForm(private val host: HostConnection, private val preferences: Preferences) {
    var agent by mutableStateOf(preferences.lastAgent)
        private set
    var query by mutableStateOf("")
        private set

    /** The directories listed. */
    var candidates by mutableStateOf(listOf<LaunchCandidate>())
        private set
    private var cursor by mutableStateOf<String?>(null)
    val more get() = cursor != null
    var loading by mutableStateOf(false)
        private set
    var loadError by mutableStateOf<String?>(null)
        private set

    /** The Mac's list changed under the cursor, so it was loaded again from the start. */
    var reloaded by mutableStateOf<String?>(null)
        private set

    /** Counts the lists asked for: a page that comes back for an older one is dropped. */
    var generation by mutableStateOf(0)
        private set
    var selected by mutableStateOf<LaunchCandidate?>(null)
        private set

    /** Worktree as chosen for each agent and directory. */
    private val worktrees = mutableStateMapOf<Pair<String, String>, Boolean>()
    var prompt by mutableStateOf("")
    val images = ImageDraft()
    private val settings = mutableStateMapOf<String, SettingsDraft>()

    /** The conversation picked to go on with; null: a new one. */
    var picked by mutableStateOf<PastConversation?>(null)
        private set
    val past = PastList()

    /** The conversation of a request put back in the form, to pick again with its directory. */
    private class Again(val agent: String, val candidate: LaunchCandidate, val conversation: PastConversation)

    private var again: Again? = null

    /** The unanswered launch is being changed. It stays kept until another request is sent. */
    var editing by mutableStateOf(false)
        private set
    var launching by mutableStateOf(false)
        private set

    /** What the conversation picked does at the Mac, while what becomes of that is asked. */
    var asking by mutableStateOf<AtMac?>(null)
    var error by mutableStateOf<String?>(null)
        private set

    /** The launch the Mac took: its screen opens in place of the form. */
    var launched by mutableStateOf<String?>(null)
        private set

    private val launches get() = host.launching
    private val resending get() = launches.unanswered != null && !editing

    /** Launch sends the unanswered request again: its choices can't change. */
    val locked get() = launching || resending
    val worktree get() = selected?.let { it.git && worktrees[agent to it.path] == true } == true

    /** As it is now, worked out once for all who read it. */
    private val drafted by derivedStateOf {
        val draft = settings[agent] ?: SettingsDraft.of(agent, preferences.launchSettings(agent))
        // The catalog may have come since.
        draft.use(host.models[agent] ?: draft.catalog).use(host, selected?.path)
            // What a past conversation last ran with isn't known here.
            .copy(listedModes = host.modes[agent] ?: draft.listedModes, continues = picked != null)
    }
    var draft: SettingsDraft
        get() = drafted
        set(value) {
            settings[agent] = value
        }

    /** Open, for a conversation the Mac has open: it is only read here. */
    val opens get() = !resending && picked?.mac?.opens == true
    val written get() = prompt.isNotBlank() || !images.isEmpty
    val showsHistory get() = selected != null && (picked != null || agent in host.resumes && !past.unsupported)
    val ready get() = host.online && images.sendable && (resending || selected != null && draft.shown.settings != null)

    fun pick(agent: String) {
        if (agent == this.agent) return
        this.agent = agent
        preferences.lastAgent = agent
        reloaded = null
        restart()
    }

    fun search(text: String) {
        query = text
        reloaded = null
        restart()
    }

    fun pick(candidate: LaunchCandidate?) {
        if (candidate?.path == selected?.path) return
        selected = candidate
        // What was picked in another directory can't be resumed here.
        val kept = again?.takeIf { it.agent == agent && it.candidate.path == candidate?.path }
        if (candidate != null) again = kept
        picked = kept?.conversation
        past.clear()
    }

    fun pick(conversation: PastConversation?) {
        picked = conversation
        again = null
    }

    fun setWorktree(on: Boolean) {
        selected?.let { worktrees[agent to it.path] = on }
    }

    fun change() {
        restore(launches.unanswered?.request ?: return)
        editing = true
    }

    fun sendAsItWas() {
        editing = false
    }

    // The lists

    /** The list from the start. */
    fun restart() {
        generation += 1
        candidates = emptyList()
        cursor = null
        loading = false
        loadError = null
        // Only what is listed can be picked.
        pick(null as LaunchCandidate?)
    }

    suspend fun load(more: Boolean) {
        val asked = generation
        val from = if (more) cursor else null
        if (!host.online) {
            loadError = tr("Not connected to the Mac.")
            return
        }
        loading = true
        loadError = null
        try {
            val page = host.candidates(agent, query.trim(), from)
            if (asked != generation) return
            // A page may repeat one the list has, if the Mac's list changed in between.
            candidates = candidates + page.items.filter { new -> candidates.none { it.path == new.path } }
            cursor = page.cursor
            pickAgain()
        } catch (e: Trouble) {
            if (asked != generation) return
            val text = LaunchRefusal.text(e, LaunchRefusal.Kind.CANDIDATES)
            if ((e as? CommandFailed)?.code == "bad_request" && from != null) {
                restart()
                reloaded = text
            } else {
                loadError = text
            }
        } finally {
            if (asked == generation) loading = false
        }
    }

    /** One not on the pages loaded is listed first: the Mac checks it as any other. */
    private fun pickAgain() {
        val kept = again?.takeIf { it.agent == agent && query.isBlank() && candidates.isNotEmpty() } ?: return
        if (candidates.none { it.path == kept.candidate.path }) candidates = listOf(kept.candidate) + candidates
        pick(candidates.first { it.path == kept.candidate.path })
    }

    suspend fun loadHistory(more: Boolean, shows: (PastConversation) -> Boolean = { true }) {
        val path = selected?.path
        val agent = agent
        if (path == null || agent !in host.resumes) return past.clear()
        past.load(more, shows) { host.history(agent, path, it) }
        // As it is now: what has it at the Mac may have changed.
        picked?.let { p -> past.list.find { it.id == p.id }?.let { picked = it } }
    }

    // Launching

    fun launch() {
        val mac = picked?.mac?.takeIf { !resending && !it.opens }
        val hold = mac?.hold ?: return launch(null)
        // A terminal at the Mac has the conversation: closed there for this, or once it is done.
        if (mac.state == "idle") launch(TakeOver(hold)) else asking = mac
    }

    fun launch(takeOver: TakeOver?) {
        if (launching) return
        // Answered just before the tap, which meant sending it again.
        launches.settled?.takeIf { !editing && launches.unanswered == null && it.launch != null }?.let { return show(it) }
        launches.unanswered?.takeIf { !editing }?.let { return start(it, true) }
        val directory = selected ?: return
        val chosen = draft.shown.settings ?: return
        if (!images.sendable) return
        val mac = picked?.mac
        // Open at the Mac, it is opened to be read, and nothing is sent to the agent.
        val reads = mac?.opens == true
        val text = prompt.trim()
        val request = LaunchRequest(
            agent, directory, worktree && picked == null, if (reads) "" else text, settings = chosen, resume = picked?.id,
            takeOver = takeOver, read = mac?.read == true, resumeTitle = picked?.title, draft = text.takeIf { reads },
        )
        if (!host.fits(request)) {
            error = LaunchRefusal.text(CommandFailed("too_large"), LaunchRefusal.Kind.START)
            return
        }
        if (images.isEmpty || reads) return send(request)
        // The images first: their ids are part of the request.
        launching = true
        main.launch(start = CoroutineStart.UNDISPATCHED) {
            try {
                var ids: List<String>
                do {
                    // Those a launch was refused for, also while these upload, are uploaded anew.
                    images.forgetUploads(launches.refusedAttachments.toList())
                    ids = images.upload(host).ids
                } while (ids.any { it in launches.refusedAttachments })
                launching = false
                send(request.copy(attachments = ids))
            } catch (e: Trouble) {
                launching = false
                // The chip says why.
                if (e !is NotUploaded) error = e.userText
            }
        }
    }

    /** A new request; the unanswered one again if it is the same, given up for this one otherwise. */
    private fun send(request: LaunchRequest) {
        val same = launches.unanswered?.takeIf { it.request.same(request) }
        // Only what stays on this device may have changed.
        if (same != null) start(same.copy(request = same.request.copy(draft = request.draft)), true) else start(UnansweredLaunch(request), false)
    }

    private fun start(attempt: UnansweredLaunch, resent: Boolean) {
        val wasEditing = editing
        val previous = launches.unanswered
        val request = attempt.request
        val command = attempt.commandId
        val kind = if (request.resume == null) LaunchRefusal.Kind.START else LaunchRefusal.Kind.RESUME
        editing = false
        if (!resent) launches.sentForm(command)
        // Kept until the Mac answers, also if the sheet closes or the app ends meanwhile.
        launches.keepUnanswered(attempt)
        preferences.remember(host.own(request.settings, request.agent, request.candidate.path), request.agent)
        launching = true
        main.launch(start = CoroutineStart.UNDISPATCHED) {
            var handed = false
            try {
                val id = host.launch(request, command, attempt.sentAt, resent, images) { handed = true }
                if (launches.settled?.commandId == command) launches.settle(null)
                if (launches.unanswered?.commandId == command) launches.keepUnanswered(null)
                over(id, command)
            } catch (e: CommandFailed) {
                refused(e, attempt, LaunchRefusal.text(e, kind))
            } catch (e: Trouble) {
                // Never given to the channel: a request it replaced is still the one the Mac may have.
                if (!handed && previous?.commandId != command && launches.unanswered?.commandId == command) {
                    launches.keepUnanswered(previous)
                    editing = wasEditing
                }
                // An earlier send's answer may have come meanwhile: it is this one's.
                val settled = launches.settled?.takeIf { it.commandId == command }
                if (settled != null) show(settled) else error = LaunchRefusal.text(e, kind)
            } finally {
                launching = false
            }
        }
    }

    private suspend fun refused(e: CommandFailed, attempt: UnansweredLaunch, text: String) {
        val request = attempt.request
        // The Mac keeps that answer for this command, so a new try is a new one.
        if (launches.unanswered?.commandId == attempt.commandId) {
            launches.keepUnanswered(null)
            restore(request)
        }
        val attachments = e.code == "bad_attachment"
        launches.settle(SettledLaunch(attempt.commandId, refusal = text, request = request, attachmentsRefused = attachments))
        if (attachments) {
            launches.refused(request.attachments)
            images.forgetUploads()
        }
        if (request.takeOver != null || e.answer?.code == "codex_open_in_app") loadHistory(false) { it.id == request.resume }
        if (e.code == "not_found") {
            // No longer a candidate, or no such conversation: the list as it is now.
            again = null
            restart()
        }
    }

    /** The answer to a launch whose wait was given up, maybe while this was closed. */
    fun show(settled: SettledLaunch) {
        if (launching) return
        val id = settled.launch
        if (id != null) {
            // One not known yet waits until it can be opened.
            if (id !in launches.launches && host.sessions.values.none { it.summary.launchId == id }) return
            launches.settle(null)
            if (editing) {
                // Not to lose what is being written: the launch is listed meanwhile.
                editing = false
                error = tr("The Mac took the earlier request after all; it is listed with the sessions.")
                return
            }
            // Opened to be read: the images written with it go along.
            if (launches.wasRead(id) && launches.isForm(settled.commandId)) launches.giveDraft("", id, images)
            over(id, settled.commandId)
        } else {
            // What is being written stays as it is.
            if (!editing) settled.request?.let(::restore)
            if (settled.attachmentsRefused) settled.request?.attachments?.let(images::forgetUploads)
            editing = false
            // One put back only to be changed: its reason was shown already.
            if (settled.refusal == null) launches.settle(null)
        }
    }

    /** The refusal, or what went wrong, was read. */
    fun acknowledge() {
        if (launches.settled?.refusal != null) launches.settle(null) else error = null
    }

    private fun over(launch: String, commandId: String) {
        // Used by the launch: the Mac keeps them, and this device its copies.
        images.handOver()
        launches.changed(launches.isForm(commandId))
        host.form = null
        launched = launch
    }

    /** Given up, not only closed by the lock. */
    fun cancel() {
        host.form = null
        launches.changed(false)
        images.clear(launches.unanswered?.request?.attachments.orEmpty().toSet())
    }

    /** Puts a request given up back in the form, to change and send anew. */
    private fun restore(request: LaunchRequest) {
        worktrees[request.agent to request.candidate.path] = request.worktree
        settings[request.agent] = SettingsDraft.of(request.agent, request.settings, null, host.models[request.agent].orEmpty(), host.modes[request.agent])
        if (prompt.isBlank()) prompt = request.draft ?: request.prompt
        // As uploaded: sent unchanged, the request is still the same one.
        images.keep(request.attachments, host)
        images.take(launches.changedImages, host)
        again = request.past?.let { Again(request.agent, request.candidate, it) }
        if (agent != request.agent) pick(request.agent) else pickAgain()
    }
}
