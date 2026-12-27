package dev.hsbrysk.denrei.model

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.hsbrysk.denrei.tr
import kotlinx.serialization.json.JsonObject

/**
 * The launches of one Mac: what the Mac says of them, and what this device sent for them, kept until
 * it is known how each went (docs/spec/07-ios-app.md#new-session).
 */
class Launching(private val host: HostConnection, private val kept: Kept) {
    /** Those the welcome listed, starting or bound, and every one updated since. */
    val launches = mutableStateMapOf<String, Launch>()

    /** Launches whose stop failed, until one is told to have worked: End tries again. */
    var stopFailures by mutableStateOf(setOf<String>())
        private set

    /** Host-wide notices of the last day, until dismissed. */
    var notices by mutableStateOf(listOf<HostNotice>())
        private set

    /** Launches this device started that failed, until their reason was seen, across restarts of the app. */
    var unseen by mutableStateOf(mapOf<String, Launch>())
        private set

    /** The active launches the last welcome listed, and those this device started since. */
    private var listed = setOf<String>()
    private val startedSince = mutableSetOf<String>()

    /** Shown ended or failed only because nothing said otherwise: the Mac's word replaces it. */
    private val inferred = mutableSetOf<String>()

    /** Replayed bindings of launches this device knows of: they started, whatever came next. */
    private val replayedBound = mutableMapOf<String, Launch>()

    /** The launches seen ended, the one seen so last at the end. */
    private val ended = linkedSetOf<String>()

    // Across restarts of the app, the latest of each
    private var dismissed by KeptList("notices.dismissed", 100)
    private var startedHere by KeptList("launches.started", 100)
    private var seen by KeptList("launches.seen", 100)

    /** The commands of the launches sent: one that names one is this device's, even without its answer. */
    private var commands by KeptList("launches.commands", 20)

    private inner class KeptList(name: String, private val most: Int) {
        private val key = "$name.${host.id}"
        private var list = kept.texts(key)

        operator fun getValue(owner: Any?, property: Any?) = list

        operator fun setValue(owner: Any?, property: Any?, value: List<String>) {
            list = value.distinct().takeLast(most)
            kept.setTexts(key, list)
        }
    }

    /** The launch New Session sent last, while its answer is unknown: a new try reuses its command. */
    var unanswered: UnansweredLaunch? by mutableStateOf(UnansweredLaunch.of(kept.json(key("launch.unanswered"))))
        private set

    /** Its late result, until New Session shows it. */
    var settled: SettledLaunch? by mutableStateOf(SettledLaunch.of(kept.json(key("launch.settled"))))
        private set

    /** Each attempt of the unanswered launch: a late result may name only that. */
    private val attempts = mutableSetOf<String>()

    /** Uploads a launch was refused for: a form sending them again uploads them anew. */
    val refusedAttachments = mutableSetOf<String>()

    /** A launch started from a session's screen (`/clear`): the Mac's screen opens it in its place. */
    var open by mutableStateOf<String?>(null)

    /** A launch that failed is asked for again: New Session opens with what was asked. */
    var changeRequest by mutableStateOf(false)

    init {
        for (o in kept.json(key("launches.unseen"))?.objects("list").orEmpty()) {
            val launch = Launch.of(o) ?: continue
            unseen = unseen + (launch.id to launch)
            launches[launch.id] = launch
            if (o.isOn("inferred")) inferred += launch.id
        }
    }

    private fun key(name: String) = "$name.${host.id}"

    fun keepUnanswered(launch: UnansweredLaunch?) {
        if (launch?.commandId != unanswered?.commandId) attempts.clear()
        unanswered = launch
        kept[key("launch.unanswered")] = launch?.json?.toString()
    }

    fun settle(launch: SettledLaunch?) {
        settled = launch
        kept[key("launch.settled")] = launch?.json?.toString()
    }

    private fun keepUnseen(launches: Map<String, Launch>) {
        unseen = launches.entries.toList().takeLast(20).associate { it.toPair() }
        val list = unseen.values.map {
            jsonOf(
                "launch" to it.id, "agent" to it.agent, "path" to it.path, "worktree" to it.worktree, "state" to it.state,
                "reason" to it.reason?.english, "detail" to it.reason?.detail, "inferred" to (it.id in inferred),
            )
        }
        kept[key("launches.unseen")] = if (list.isEmpty()) null else jsonOf("list" to list).toString()
    }

    /** What was kept, when the Mac is forgotten. */
    fun forget() {
        keepUnanswered(null)
        settle(null)
        keepUnseen(emptyMap())
        dismissed = emptyList()
        startedHere = emptyList()
        seen = emptyList()
        commands = emptyList()
    }

    // What the Mac says

    fun welcomed(w: Welcome) {
        // A bound launch whose session is open but not used from devices isn't listed, yet still runs.
        val open = w.sessions.filter { !it.closed }
        listed = w.launches.map { it.id }.toSet() + open.mapNotNull { it.launchId }
        startedSince.clear()
        for (launch in w.launches) {
            claim(launch)
            overrule(launch.id)
            launches[launch.id] = launch
        }
        // Bound while this device was away: its open session names it.
        for (s in open) {
            val launch = s.launchId?.let { launches[it] } ?: continue
            if (launch.state != Launch.STARTING && launch.id !in inferred) continue
            overrule(launch.id)
            launches[launch.id] = launch.copy(state = Launch.BOUND, session = s.id, attachHint = s.attachHint, reason = null)
        }
    }

    fun caughtUp() {
        // One whose binding was replayed, and that isn't listed, started and has ended since, unless
        // the replay said how it ended.
        for ((id, bound) in replayedBound.toSortedMap()) {
            if (id in listed) {
                if (id !in launches) launches[id] = bound
            } else if (id !in startedSince && launches[id]?.active != false) {
                overrule(id)
                inferred += id
                launches[id] = bound.copy(state = Launch.ENDED)
                sawEnded(id)
            }
        }
        replayedBound.clear()
        // Active when last seen, but not any more, and the replay didn't say how it ended.
        for (launch in launches.values.filter { it.active && it.id !in listed && it.id !in startedSince }.sortedBy { it.id }) {
            inferred += launch.id
            sawEnded(launch.id)
            launches[launch.id] = if (launch.state == Launch.STARTING) {
                launch.copy(state = Launch.FAILED, reason = MacText(tr("It ended while this device wasn't connected.")))
                    .also { if (unseenHere(it.id)) keepUnseen(unseen + (it.id to it)) }
            } else {
                launch.copy(state = Launch.ENDED)
            }
        }
        settleCopies()
        trim()
    }

    fun updated(launch: Launch) {
        claim(launch)
        // Replayed history can't make a launch active: the welcome is newer for one it lists, and one
        // it doesn't list has ended since.
        if (host.replaying && launch.active && launch.id !in startedSince) {
            val known = launch.id in launches || launch.id in listed || launch.id in startedHere || settled?.launch == launch.id
            if (launch.state == Launch.BOUND && known) replayedBound[launch.id] = launch
            return
        }
        replayedBound.remove(launch.id)
        val news = launches[launch.id]?.state != Launch.FAILED || launch.id in inferred
        overrule(launch.id)
        if (launch.state == Launch.FAILED && unseenHere(launch.id) && news) keepUnseen(unseen + (launch.id to launch))
        launches[launch.id] = launch
        if (!launch.active) {
            sawEnded(launch.id)
            if (!host.replaying) trim()
        }
        settleCopies()
    }

    /** A notice with no session: about a launch that couldn't be stopped, say. Replayed too, when recent. */
    fun notice(notice: Event.Notice, seq: Long, at: Long) {
        notice(notice.code, notice.launch)
        val recent = System.currentTimeMillis() - at < 24 * 3600 * 1000
        // One that says a stop succeeded only takes the failure's notice away.
        if (notice.code != "launch.stopped" && recent && seq.toString() !in dismissed && notices.none { it.id == seq }) {
            notices = notices + HostNotice(seq, notice.level, notice.text.userText, notice.launch)
        }
    }

    fun notice(code: String, launch: String?) {
        if (launch == null) return
        if (code == "launch.stop_failed") stopFailures = stopFailures + launch
        if (code == "launch.stopped") {
            stopFailures = stopFailures - launch
            notices.filter { it.launch == launch }.forEach { dismiss(it.id) }
        }
    }

    fun dismiss(notice: Long) {
        notices = notices.filter { it.id != notice }
        dismissed = dismissed + notice.toString()
    }

    /**
     * One this device sent is its own, also when the answer never came; for the unanswered one, the
     * update is the Mac's answer.
     */
    private fun claim(launch: Launch) {
        val command = launch.commandId ?: return
        val waiting = unanswered?.takeIf { it.commandId == command }
        if (command !in commands && waiting == null) return
        startedHere = startedHere + launch.id
        if (waiting != null) {
            keepUnanswered(null)
            settle(SettledLaunch(command, launch.id))
            giveDraft(waiting.request.draft, launch.id)
        }
    }

    private fun unseenHere(id: String) = id in startedHere && id !in seen

    /** What the Mac says of a launch overrules what was inferred of it. */
    private fun overrule(id: String) {
        if (inferred.remove(id) && id in unseen) keepUnseen(unseen - id)
    }

    /** The reason of a failed launch was shown, or dismissed. */
    fun sawFailure(id: String) {
        if (id in unseen) keepUnseen(unseen - id)
        // One only inferred isn't the Mac's reason: that may still come, and is shown.
        if (id !in inferred) seen = seen + id
    }

    /** A conversation resumed has one for each time: the one that runs, else the last seen ended. */
    fun of(session: String): Launch? = launches.values.filter { it.session == session }
        .maxWithOrNull(compareBy({ it.active }, { ended.indexOf(it.id) }, { it.id }))

    private fun sawEnded(id: String) {
        ended -= id
        ended += id
    }

    /** Keeps the latest launches that have ended, beside those still in use. */
    private fun trim() {
        ended.retainAll { launches[it]?.active == false }
        val open = host.sessions.values.filter { !it.summary.closed }
        val used = open.mapNotNull { it.summary.launchId } + unseen.keys + stopFailures + listOfNotNull(settled?.launch) +
            launches.values.filter { l -> open.any { it.id == l.session } }.map { it.id }
        for (id in (ended - used.toSet()).toList().dropLast(50)) {
            launches.remove(id)
            ended -= id
            inferred -= id
        }
    }

    // What this device sends

    /** A command goes out: which attempt it is matters for a launch, whose answer may come late. */
    fun sending(op: Op, attempt: String, commandId: String) {
        if (op.name != "launch.start") return
        if (commandId == unanswered?.commandId) attempts += attempt
        commands = commands + commandId
    }

    /**
     * A launch the Mac took, until its first update arrives, which may already have. For one [resent],
     * unknown here and not in the welcome, the answer is likely a stored one, for a launch that isn't
     * active now: it shows as ended until an event says otherwise.
     */
    fun accepted(launch: Launch, resent: Boolean) {
        val id = launch.id
        startedSince += id
        startedHere = startedHere + id
        launches[id]?.let { known ->
            // Its failure came first.
            if (known.state == Launch.FAILED && unseenHere(id)) keepUnseen(unseen + (id to known))
            return
        }
        val session = host.sessions.values.find { it.summary.launchId == id && !it.summary.closed }
        launches[id] = when {
            session != null -> launch.copy(state = Launch.BOUND, session = session.id, attachHint = session.summary.attachHint)
            resent && !host.replaying && id !in listed -> {
                inferred += id
                sawEnded(id)
                launch.copy(state = Launch.ENDED, reason = MacText(notRunning))
            }
            else -> launch
        }
    }

    private val notRunning get() = tr("It isn't running on the Mac any more.")

    /** A result no one waits for any more: the unanswered launch's, maybe. */
    fun late(r: CommandResult) {
        val waiting = unanswered ?: return
        if (if (r.commandId.isNotEmpty()) r.commandId != waiting.commandId else r.id !in attempts) return
        keepUnanswered(null)
        val refused = r.code == "bad_attachment"
        if (refused) refusedAttachments += waiting.request.attachments
        val launch = HostConnection.launchId(r)
        if (r.ok && launch != null) {
            val q = waiting.request
            accepted(Launch(launch, q.agent, q.candidate.path, q.worktree, Launch.STARTING), true)
            settle(SettledLaunch(waiting.commandId, launch))
            giveDraft(q.draft, launch)
        } else {
            val why = if (r.ok) CommandFailed("bad_response") else CommandFailed(r.code, r.message)
            val text = LaunchRefusal.text(why, LaunchRefusal.Kind.START)
            settle(SettledLaunch(waiting.commandId, refusal = text, request = waiting.request, attachmentsRefused = refused))
        }
    }

    // What was written for a launch

    private class SentLaunch(val id: String?, val commandId: String, val request: LaunchRequest)

    /** Launches sent in this run of the app: what was written for each (the latest). */
    private var sent = listOf<SentLaunch>()

    private class Written(val text: String, val images: List<ImageChip>)

    /** Written before a conversation was opened to be read, by its launch, until its session is here. */
    private val drafts = mutableMapOf<String, Written>()

    /** The launches whose text was taken, by whichever answer came first. */
    private val taken = mutableSetOf<String>()

    fun keep(request: LaunchRequest, id: String?, commandId: String) {
        sent = (sent.filter { it.commandId != commandId } + SentLaunch(id, commandId, request)).takeLast(8)
        // The images of a launch that failed, and can't be asked for again any more, go too.
        drafts.keys.removeAll { launches[it]?.state == Launch.FAILED && sentWith(it) == null }
    }

    private fun sentWith(id: String): SentLaunch? {
        val command = launches[id]?.commandId
        return sent.find { it.id == id || command != null && it.commandId == command }
    }

    /** The Mac opened the conversation: what was written goes to its composer, the text once. */
    fun giveDraft(text: String?, id: String, images: ImageDraft? = null) {
        if (text == null) return
        val first = taken.add(id)
        val chips = images?.handOver().orEmpty()
        val waiting = drafts[id]
        val written = Written(waiting?.text ?: if (first) text else "", waiting?.images.orEmpty() + chips)
        if (written.text.isEmpty() && written.images.isEmpty()) return
        drafts[id] = written
        giveDrafts()
    }

    /** Launch [id] opened a conversation to be read: what was written with it was taken here. */
    fun wasRead(id: String) = id in taken

    fun giveDrafts() {
        for ((id, written) in drafts.toMap()) {
            val session = launches[id]?.session?.let { host.sessions[it] } ?: continue
            drafts -= id
            if (written.text.isNotEmpty() && session.draft.trim() != written.text) session.draft = session.draft.appending(written.text)
            session.images.take(written.images, host)
        }
    }

    /** What a launch was sent with wasn't delivered: its session's row says so, with the words. */
    fun undelivered(session: SessionModel, commandId: String) {
        val request = sent.find { it.commandId == commandId }?.request ?: return
        session.handedOver(commandId, request.prompt, request.attachments)
    }

    /** What was asked for with launch [id], which failed. Null when nothing was written with it, but for a copy. */
    fun failedRequest(id: String): LaunchRequest? {
        if (launches[id]?.state != Launch.FAILED) return null
        val request = sentWith(id)?.request ?: return null
        val written = request.prompt.isNotEmpty() || request.attachments.isNotEmpty() || !request.draft.isNullOrEmpty() ||
            drafts[id]?.images?.isNotEmpty() == true
        return request.takeIf { written || it.copy }
    }

    /** The failed launch whose request New Session has, to change, and the launch last sent for it. */
    private var changing: Pair<String, String?>? = null

    /** The images written for it, which weren't sent: the form has them as they are. */
    var changedImages: List<ImageChip> = emptyList()
        private set

    /** Puts what was asked for with launch [id], which failed, in New Session. */
    fun change(id: String) {
        val request = failedRequest(id) ?: return
        val command = sentWith(id)?.commandId ?: return
        changedImages = drafts[id]?.images.orEmpty()
        if (changing?.first != id) changing = id to null
        // Its images went with the launch: they are uploaded anew.
        settle(SettledLaunch(command, request = request, attachmentsRefused = true))
        changeRequest = true
    }

    /** New Session sent what it has. */
    fun sentForm(commandId: String) {
        changing = changing?.copy(second = commandId)
    }

    /** Whether launch [commandId] is what New Session has, not an earlier one unanswered until now. */
    fun isForm(commandId: String) = changing.let { it == null || it.second == commandId }

    /** New Session is done with the request it had to change. [taken]: the Mac took it. */
    fun changed(taken: Boolean) {
        if (taken) changing?.let { drafts -= it.first }
        changing = null
        changedImages = emptyList()
    }

    // Copies

    fun waitForCopy(session: SessionModel, launch: String, sent: CopyInProgress.Sent) {
        session.copy.sent = sent
        session.copy.launch = launch
        session.copy.starting = true
        // It may be there already.
        settleCopies()
    }

    /** Settles the copies sessions wait for, as their launches went. */
    private fun settleCopies() {
        giveDrafts()
        for (session in host.sessions.values.toList()) {
            val copy = session.copy
            val sent = copy.sent ?: continue
            // The Mac may have taken it, though its answer was lost.
            val id = copy.launch ?: launches.values.find { it.commandId == sent.commandId }?.id ?: continue
            copy.launch = id
            val launch = launches[id] ?: continue
            when {
                launch.state == Launch.STARTING -> copy.starting = true
                // Also one that has ended since: it had started, with its instruction.
                launch.state == Launch.BOUND || launch.state == Launch.ENDED && launch.session != null -> {
                    if (session.draft == sent.draft) session.draft = ""
                    sent.images?.let(session.images::clear)
                    copy.opened = id
                    copy.over()
                }
                else -> {
                    // What was written stays. Its images were taken by the launch.
                    session.images.forgetUploads()
                    copy.error = launch.reason?.userText ?: notRunning
                    copy.over()
                    // Said by the session that waited.
                    sawFailure(id)
                }
            }
        }
    }
}
