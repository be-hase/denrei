package dev.hsbrysk.denrei.model

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject

/**
 * The launches of one Mac: what the Mac says of them, and what this device sent for them, kept until
 * it is known how each went (docs/spec/07-ios-app.md#new-session). The core in Rust has the rules
 * (`daemon/crates/denrei-app`); this is what it answered, for the screens, and what it has kept.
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
    var unseen by mutableStateOf(setOf<String>())
        private set

    /** The launch New Session sent last, while its answer is unknown: a new try reuses its command. */
    var unanswered by mutableStateOf<UnansweredLaunch?>(null)
        private set

    /** Its late result, until New Session shows it. */
    var settled by mutableStateOf<SettledLaunch?>(null)
        private set

    /** A launch started from a session's screen (`/clear`): the Mac's screen opens it in its place. */
    var open by mutableStateOf<String?>(null)

    /** A launch that failed is asked for again: New Session opens with what was asked. */
    var changeRequest by mutableStateOf(false)
        private set

    /** The images the core has by their ids, for a session that isn't here yet or for New Session. */
    private val chips = mutableMapOf<String, ImageChip>()
    private var held = setOf<String>()

    init {
        val was = KEPT.mapNotNull { name -> kept.json(key(name))?.let { name to it } }
        host.tell("kept", JsonObject(was.toMap()))?.obj("launches")?.let(::take)
    }

    private fun key(name: String) = "$name.${host.id}"

    private fun did(what: String, vararg fields: Pair<String, Any?>): JsonElement? = host.launchesDid(what, *fields)

    /** What was kept, when the Mac is forgotten. */
    fun forget() {
        did("forget")
    }

    fun dismiss(notice: Long) {
        did("dismiss", "notice" to notice)
    }

    /** The reason of a failed launch was shown, or dismissed. */
    fun sawFailure(id: String) {
        did("saw_failure", "launch" to id)
    }

    // What this device sends

    /** A command goes out: which attempt it is matters for a launch, whose answer may come late. */
    fun sending(op: Op, attempt: String, commandId: String) {
        if (op.name == "launch.start") did("sending", "attempt" to attempt, "command" to commandId)
    }

    /** A launch the Mac took, until its first update arrives, which may already have. [resent]: asked for before. */
    fun accepted(launch: Launch, resent: Boolean) {
        did(
            "accepted", "launch" to launch.id, "agent" to launch.agent, "path" to launch.path, "worktree" to launch.worktree,
            "resent" to resent,
        )
    }

    /** A result no one waits for any more: the unanswered launch's, maybe. */
    fun late(r: CommandResult) {
        if (unanswered == null) return
        val launch = if (r.ok) HostConnection.launchId(r) else null
        val why = if (r.ok) CommandFailed("bad_response") else CommandFailed(r.code, r.message)
        did(
            "late", "id" to r.id.orEmpty(), "command" to r.commandId, "launch" to launch,
            "refusal" to LaunchRefusal.words(why, LaunchRefusal.Kind.START), "attachments_refused" to (r.code == "bad_attachment"),
        )
    }

    // What was written for a launch

    fun keep(request: LaunchRequest, id: String?, commandId: String) {
        did("keep", "request" to request.json, "launch" to id, "command" to commandId)
    }

    /**
     * The Mac opened the conversation: what was written goes to its composer, the text once. Of
     * [images], only those of [only] if that is given.
     */
    fun giveDraft(text: String?, id: String, images: ImageDraft? = null, only: Set<String>? = null) {
        if (text == null) return
        val given = images?.handOver(only).orEmpty()
        given.associateByTo(chips) { it.id }
        did("give_draft", "text" to text, "launch" to id, "images" to given.map { it.id })
    }

    /** New Session's images, which may go to a session's composer. */
    internal fun lend(images: List<ImageChip>) {
        images.associateByTo(chips) { it.id }
    }

    /** Of [ids], for a session's composer or New Session. */
    fun written(ids: List<String>): List<ImageChip> = ids.mapNotNull(chips::get)

    /** Puts what was asked for with launch [id], which failed, in New Session. */
    fun change(id: String) {
        did("change", "launch" to id)
    }

    fun changeSeen() {
        did("change_seen")
    }

    // What the core says

    /** Takes what changed, and keeps what is to be kept. */
    internal fun take(change: JsonObject) {
        change.obj("launches")?.forEach { (id, launch) ->
            val now = (launch as? JsonObject)?.let(Launch::of)
            if (now == null) launches.remove(id) else launches[id] = now
        }
        change.obj("set")?.forEach { (field, value) -> set(field, value) }
        change.obj("kept")?.forEach { (name, value) -> kept[key(name)] = if (value is JsonNull) null else value.toString() }
    }

    /** Keeps what is written and not sent in place of what there is. */
    internal fun keep(drafts: JsonObject) {
        kept[key("drafts")] = if (drafts.isEmpty()) null else drafts.toString()
    }

    /** What changed was shown: the images the core doesn't have any more go. */
    internal fun letGo() {
        chips.keys.retainAll(held)
    }

    private fun set(field: String, value: JsonElement) {
        fun texts() = (value as? JsonArray).orEmpty().mapNotNull { it.text }
        when (field) {
            "stop_failures" -> stopFailures = texts().toSet()
            "notices" -> notices = (value as? JsonArray).orEmpty().filterIsInstance<JsonObject>().map(HostNotice::of)
            "unseen" -> unseen = texts().toSet()
            "unanswered" -> unanswered = UnansweredLaunch.of(value as? JsonObject)
            "settled" -> settled = SettledLaunch.of(value as? JsonObject)
            "change_request" -> changeRequest = value.isTrue
            "held_images" -> held = texts().toSet()
        }
    }

    private companion object {
        val KEPT = listOf(
            "launch.unanswered", "launch.settled", "launches.unseen", "notices.dismissed", "launches.started", "launches.seen",
            "launches.commands", "drafts",
        )
    }
}
