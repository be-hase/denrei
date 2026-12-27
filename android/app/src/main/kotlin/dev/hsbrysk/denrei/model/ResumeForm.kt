package dev.hsbrysk.denrei.model

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject

/**
 * The Resume sheet as it is filled in (docs/spec/07-ios-app.md#resuming), as the core says it: an ended
 * session's conversation, started again from this device as a launch in its directory.
 */
class ResumeForm internal constructor(private val host: HostConnection, private val preferences: Preferences, private val opens: (String) -> Unit) {
    internal var n = 0L
    private var settings by mutableStateOf(SettingsDraft(Agent.CLAUDE))
    var draft: SettingsDraft
        get() = settings
        set(value) {
            did("settings", value.json)
        }

    /** It goes on as it last ran: no settings are offered. */
    var keepsSettings by mutableStateOf(false)
        private set
    private var openAtMac = false

    /** The Mac has it open, and it can be opened here to be read. */
    var opened by mutableStateOf<AtMac?>(null)
        private set
    private var note by mutableStateOf<JsonElement?>(null)

    /** What is to know of the conversation at the Mac before it goes on here. */
    val says: String? get() = note.saidIfAny()
    var ready by mutableStateOf(false)
        private set
    var sending by mutableStateOf(false)
        private set

    /** It works at the Mac: what becomes of that is asked. */
    var asking by mutableStateOf<AtMac?>(null)
        private set
    private var failure by mutableStateOf<JsonElement?>(null)
    val error: String? get() = failure.saidIfAny()

    private fun did(what: String, with: Any? = jsonOf()): JsonElement? = host.resumeDid(n, jsonOf(what to with))

    internal fun open(session: String) {
        did("open", jsonOf("s" to session))
    }

    fun close() {
        did("close")
        host.closed(this)
    }

    /** Looks what has the conversation at the Mac, and again while something does: it may be done, or closed. */
    suspend fun follow() {
        while (look() && openAtMac) delay(5000)
    }

    /** Nothing changes when the Mac can't tell. False when it can't be asked. */
    suspend fun look(): Boolean {
        val at = did("look") as? JsonObject ?: return false
        val agent = at.str("agent").orEmpty()
        var cursor: String? = null
        var page = 1
        while (true) {
            val data = try {
                host.send(Op.launchHistory(agent, at.str("path").orEmpty(), cursor)).data
            } catch (_: Trouble) {
                return true
            }
            cursor = did("listed", jsonOf("agent" to agent, "page" to page, "cursor" to cursor, "data" to data)).text ?: return true
            page++
        }
    }

    /** [takeOver]: chosen for what [asking] says. */
    fun start(takeOver: TakeOver? = null) {
        val said = did("start", jsonOf("take_over" to takeOver?.json)) as? JsonObject ?: return
        val request = LaunchRequest.of(said.obj("request")) ?: return
        said.obj("own")?.let { preferences.remember(LaunchSettings.of(it), request.agent) }
        main.launch(start = CoroutineStart.UNDISPATCHED) {
            try {
                val launch = host.launch(request, said.str("command").orEmpty())
                did("taken")
                // Closed meanwhile, and another one opened: that one stays.
                if (host.resume.let { it == null || it === this@ResumeForm }) opens(launch)
            } catch (e: Trouble) {
                // What has it at the Mac may have changed.
                look()
                did("failed", jsonOf("refused" to (e is CommandFailed), "why" to LaunchRefusal.words(e, LaunchRefusal.Kind.RESUME)))
            }
        }
    }

    fun notTaken() {
        did("not_taken")
    }

    /** What went wrong was read. */
    fun acknowledge() {
        did("read")
    }

    internal fun take(o: JsonObject) {
        if (n == 0L) n = o.long("n") ?: 0
        if (o.long("n") != n) return
        o.obj("set")?.forEach { (field, value) -> set(field, value) }
    }

    private fun set(field: String, value: JsonElement) {
        val o = value as? JsonObject
        when (field) {
            "draft" -> settings = SettingsDraft.of(o ?: return)
            "keeps_settings" -> keepsSettings = value.isTrue
            "open_at_mac" -> openAtMac = value.isTrue
            "opened" -> opened = AtMac.of(o)
            "says" -> note = value.takeIf { it !is JsonNull }
            "ready" -> ready = value.isTrue
            "sending" -> sending = value.isTrue
            "asking" -> asking = AtMac.of(o)
            "error" -> failure = value
        }
    }
}
