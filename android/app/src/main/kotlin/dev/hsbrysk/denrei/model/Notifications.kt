package dev.hsbrysk.denrei.model

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.hsbrysk.denrei.tr
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject

/** One in the notification shade. [tag]: another with the same one takes its place. */
data class Notice(
    val tag: String,
    val host: String,
    /** The session it opens; null when it isn't known. */
    val session: String?,
    /** `answer` or `done`: the kind the user turns on and off. */
    val group: String,
    val title: String,
    val text: String?,
    val silent: Boolean,
)

/** Android's part of notifications, as a test stands in for it. */
interface NotifySystem {
    /** Whether Android shows the app's notifications. */
    val shows: Boolean

    /** Whether the user is asked first. */
    val asks: Boolean

    /** Registers with FCM, or takes that back. [done]: whether it worked, on the main thread. The token comes to [Notifications.registered]. */
    fun register(on: Boolean, done: (Boolean) -> Unit)

    fun show(notice: Notice)

    /** The tags of those shown, of [host], and of its [session] if one is given. */
    fun shown(host: String, session: String?): List<String>

    fun remove(tag: String)
}

/**
 * Notifications from the paired Macs (docs/spec/10-android-app.md#notifications). The core tells
 * the Macs what the user wants and opens what arrives; this has the permission, the registration
 * with FCM, and what is shown. On the main thread.
 */
class Notifications(private val core: Core, private val kept: Kept, private val preferences: Preferences, private val system: NotifySystem?) {
    enum class Permission { NOT_ASKED, DENIED, ALLOWED }

    /** Whether this build has notifications. */
    val available get() = system != null
    var permission by mutableStateOf(look())
        private set

    /** FCM couldn't be reached: the app tries again when it comes to the front. */
    var failed by mutableStateOf(false)
        private set

    /** The Macs that never answered what they were told last. */
    private var unsure by mutableStateOf(setOf<String>())
    private var token = kept[TOKEN]

    /** Registered since the app was started: the token may have changed before. */
    private var fresh = false
    private var registering = false

    /** The session on the screen, unlocked and in front, with its Mac. */
    private var inSight: Pair<String, String>? = null
    private var hosts: () -> List<HostConnection> = { emptyList() }

    /** [hosts]: the paired Macs. */
    fun start(hosts: () -> List<HostConnection>) {
        this.hosts = hosts
        changed()
    }

    // What the user wants

    /**
     * The groups on, for every Mac: all, until the user turns one off. Where they were chosen for
     * each Mac, one that is on for any.
     */
    val on: List<String>
        get() {
            preferences.notifyOn?.let { chosen -> return GROUPS.filter { it in chosen.split(",") } }
            val macs = hosts()
            return if (macs.isEmpty()) GROUPS else GROUPS.filter { group -> macs.any { group in of(it) } }
        }

    /** What the core has for one. */
    private fun of(host: HostConnection): List<String> =
        if (host.record["notify_on"] is JsonArray) host.record.strings("notify_on").filter { it in GROUPS } else GROUPS

    fun set(group: String, now: Boolean) {
        preferences.notifyOn = GROUPS.filter { if (it == group) now else it in on }.joinToString(",")
        changed()
    }

    /** Each Mac has what is on, one just paired too. */
    private fun share() {
        val macs = hosts()
        if (macs.isEmpty()) return
        val on = on
        if (preferences.notifyOn == null) preferences.notifyOn = on.joinToString(",")
        for (host in macs) if (of(host) != on) core.call("notify", "host" to host.id, "on" to on)
    }

    /** Whether to show Android's question: a Mac is there that can notify this device. */
    val toAsk get() = available && permission == Permission.NOT_ASKED && on.isNotEmpty() && hosts().any { it.notifies == true }

    /** The user answered Android's question, or closed it. */
    fun asked() {
        kept[ASKED] = "true"
        changed()
    }

    /** The Mac doesn't know yet what the user wants of it now. */
    fun waits(host: HostConnection): Boolean {
        if (!available || permission == Permission.NOT_ASKED || host.notifies == false) return false
        val wanted = if (permission == Permission.ALLOWED) on else emptyList()
        return host.id in unsure || wanted.toSet() != host.record.strings("notify_told").toSet()
    }

    fun unsure(host: String, now: Boolean) {
        unsure = if (now) unsure + host else unsure - host
    }

    /** The hubs that pass on a Mac's notifications. */
    fun hubs(host: HostConnection): List<HostConnection> {
        val ids = (core.call("notify_hubs", "host" to host.id) as? JsonArray).orEmpty().map { it.text }
        return hosts().filter { it.id in ids }
    }

    // The registration

    /** The app came to the front, or the Macs or what the user wants of them changed. */
    fun changed() {
        if (!available) return
        permission = look()
        share()
        tell()
        register()
    }

    private fun look() = when {
        system == null || system.shows -> Permission.ALLOWED
        system.asks && kept[ASKED] == null -> Permission.NOT_ASKED
        else -> Permission.DENIED
    }

    /** The core tells the Macs. */
    private fun tell() {
        core.call("notifies", "shows" to (permission == Permission.ALLOWED).takeIf { permission != Permission.NOT_ASKED }, "token" to token)
    }

    private val wanted get() = permission == Permission.ALLOWED && on.isNotEmpty() && hosts().any { it.notifies == true }

    /** Registered with FCM only while the user wants notifications: one step at a time. */
    private fun register() {
        val on = wanted
        if (registering || (if (on) fresh else token == null)) return
        registering = true
        // Taken back or not, once it is tried: it registers again when that is wanted.
        if (!on) fresh = false
        system?.register(on) { worked ->
            registering = false
            failed = on && !worked && token == null
            if (worked && on) fresh = true
            if (worked && !on) keep(null)
            if (on != wanted) register()
        }
    }

    /** FCM's token for this device. */
    fun registered(token: String) {
        failed = false
        keep(token)
        // Not wanted any more meanwhile.
        register()
    }

    private fun keep(new: String?) {
        if (new == token) return
        token = new
        kept[TOKEN] = new
        tell()
    }

    // Those that arrive

    /** One came for [host]: [replaces] names the one it takes the place of. */
    fun arrived(host: String, message: String, replaces: String, now: Long = System.currentTimeMillis() / 1000) {
        // Of a Mac that was forgotten.
        val mac = hosts().find { it.id == host } ?: return
        val says = core.call("read_notification", "host" to host, "message" to message) as? JsonObject
        val session = says?.str("s")
        val event = says?.str("event")
        val seen = event != null && when (seen(event, replaces, says.long("t") ?: 0, now)) {
            Seen.NEW -> false
            Seen.AGAIN -> true
            // FCM delivers in no order: the newer one stays.
            Seen.OLD -> return
        }
        // Counted as shown: the user sees it.
        if (session != null && inSight == host to session) return
        val text = says?.str("reason")?.let(::words)
        val title = says?.str("title")?.takeIf { !preferences.appLock } ?: mac.name
        system?.show(
            Notice(
                "$host/$replaces", host, session, says?.str("group") ?: ANSWER, if (text == null) tr("Something needs you in Denrei") else title,
                text, seen || says?.isOn("quiet") == true,
            ),
        )
    }

    private enum class Seen { NEW, AGAIN, OLD }

    /** Whether an event was shown before, or a later one of the same session was. It counts as shown from now on. */
    private fun seen(event: String, replaces: String, t: Long, now: Long): Seen {
        val all = kept.json(SEEN)?.objects("list").orEmpty().filter { now - (it.long("at") ?: 0) < OLDEST }
        if (all.any { it.str("replaces") == replaces && (it.long("t") ?: 0) > t }) return Seen.OLD
        if (all.any { it.str("event") == event }) return Seen.AGAIN
        val new = jsonOf("event" to event, "replaces" to replaces, "t" to t, "at" to now)
        kept[SEEN] = jsonOf("list" to (all + new).takeLast(MOST)).toString()
        return Seen.NEW
    }

    private fun words(reason: String) = when (reason) {
        "approval" -> tr("Waiting for your approval")
        "question" -> tr("Has a question for you")
        "failed" -> tr("Stopped by an error")
        "undelivered" -> tr("An instruction wasn't delivered")
        "done" -> tr("Work finished")
        else -> null
    }

    /** A session is on the screen, or left it: while the user sees it, it has no notifications. */
    fun sees(host: String, session: String, now: Boolean) {
        if (now) {
            inSight = host to session
            system?.shown(host, session)?.forEach(system::remove)
        } else if (inSight == host to session) {
            inSight = null
        }
    }

    /** The Mac isn't paired any more. */
    fun forgot(host: String) {
        unsure = unsure - host
        system?.shown(host, null)?.forEach(system::remove)
        changed()
    }

    companion object {
        const val ANSWER = "answer"
        const val DONE = "done"
        val GROUPS = listOf(ANSWER, DONE)
        private const val ASKED = "notify.asked"
        private const val TOKEN = "notify.token"
        private const val SEEN = "notify.seen"

        /** What was shown is kept two days, in seconds, and the latest 256. */
        private const val OLDEST = 2 * 86_400
        private const val MOST = 256
    }
}
