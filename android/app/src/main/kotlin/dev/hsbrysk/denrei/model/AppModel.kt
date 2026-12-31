package dev.hsbrysk.denrei.model

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.hsbrysk.denrei.core.CoreEvents
import dev.hsbrysk.denrei.core.HostStore
import dev.hsbrysk.denrei.core.NetworkState
import dev.hsbrysk.denrei.core.Service
import dev.hsbrysk.denrei.tr
import java.text.Normalizer
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

/** The app's tabs. */
enum class Tab { SESSIONS, MACS, SETTINGS }

/** The app's state: the paired Macs with their connections. On the main thread. */
class AppModel(
    private val core: Core,
    private val store: HostStore,
    private val kept: Kept,
    private val cache: ImageCache,
    val preferences: Preferences,
    private val attention: Attention,
    /** The device's model, for the Mac's list. */
    private val device: String,
    val notifications: Notifications = Notifications(core, kept, preferences, null),
) : CoreEvents {
    var hosts by mutableStateOf(store.hosts.map(::connection))
        private set

    /** The Macs to be told that this device unpaired itself, until they are. */
    var untold by mutableStateOf(store.untold)
        private set

    /** Something to tell the user, above the sessions and the Macs, until dismissed. */
    var notice by mutableStateOf<String?>(null)

    /** A pairing link opened from outside the app. */
    var pendingLink by mutableStateOf<String?>(null)

    /** The tab in front. */
    var tab by mutableStateOf(Tab.SESSIONS)

    /** The Mac whose sessions alone are listed; null: those of all. */
    var onlyHost by mutableStateOf<String?>(null)

    /** A session to show once it is listed, with its Mac. */
    var openSession by mutableStateOf<Pair<String, String>?>(null)
        private set

    /** The hub each local-only Mac that has one is reached through. */
    private var hubs by mutableStateOf(mapOf<String, String>())
    private var active = false

    /** Something shared from another app, until a session for it is chosen. */
    var shared by mutableStateOf<Shared?>(null)

    /** Another one before that comes with it. */
    fun share(more: Shared) {
        shared = shared?.plus(more) ?: more
    }

    /** How many sessions need the user changed. */
    var attentionChanged: () -> Unit = {}

    init {
        untold.forEach { core.call("unpair", "record" to it.record) }
        findHubs()
        notifications.start { hosts }
    }

    fun host(id: String?) = hosts.find { it.id == id }

    private fun connection(record: JsonObject) = HostConnection(record, core, kept, cache).also {
        val saw = { if (attention.saw(it, System.currentTimeMillis())) attentionChanged() }
        it.needsYouChanged = saw
        // Also when nothing is new, for the time it was seen.
        it.ready = {
            attention.saw(it, System.currentTimeMillis())
            attentionChanged()
        }
    }

    // The app and the network

    fun foreground() {
        active = true
        core.call("foreground", "on" to true)
        notifications.changed()
        hosts.forEach { start(it.id) }
    }

    /** Each channel lets its transport go, kept to be resumed when the app comes back. */
    fun background() {
        active = false
        core.call("foreground", "on" to false)
        hosts.forEach { stop(it.id, keep = true) }
        lastNetwork = null
    }

    private var lastNetwork: NetworkState? = null

    fun network(state: NetworkState) {
        // The first report is how the network is now, not a change.
        val changed = lastNetwork != null && lastNetwork?.interfaces != state.interfaces
        val first = lastNetwork == null
        lastNetwork = state
        core.call("network", "interfaces" to state.interfaces.takeIf { changed || first }, "no_local" to state.cellularOnly)
    }

    /** Nobody looks for services until the app is back: those seen may be gone by then. */
    fun servicesStopped() {
        core.call("services_stopped")
    }

    fun services(found: List<Service>) {
        core.call("services", "services" to found.map { jsonOf("name" to it.name, "addrs" to it.addrs) })
    }

    // Connecting: to every Mac, while the app is in front

    private fun start(id: String) {
        if (active) core.call("connect", "host" to id)
    }

    private fun stop(id: String, keep: Boolean) = core.call("disconnect", "host" to id, "keep" to keep)

    /** The user asked to try a Mac again: one that waits to, or gave up, tries now. */
    fun connect(id: String) {
        val host = host(id) ?: return
        host.triesAgain()
        start(id)
    }

    // The one list

    /** The Macs whose sessions are listed. */
    val listed: List<HostConnection> get() = host(onlyHost)?.let(::listOf) ?: hosts

    /** Those in [section], of all the Macs listed: most recent first, then by id, then as the Macs are. */
    fun sessions(section: Section): List<SessionModel> = listed.flatMap { it.sessions(section) }.sortedWith(HostConnection.RECENT_FIRST)

    /**
     * Those that haven't ended, by project: the project with the latest activity first, and in
     * each the latest session.
     */
    fun projects(): List<Pair<Project, List<SessionModel>>> {
        val all = Section.entries.filter { it != Section.ENDED }.flatMap(::sessions)
            .sortedWith(HostConnection.RECENT_FIRST)
        return Project.of(all).zip(all).groupBy({ it.first.key }).values.map { rows -> rows.first().first to rows.map { it.second } }
    }

    /**
     * The Mac New Session begins with: one whose last launch still has something to tell, or else the
     * one used last. Null when none takes one.
     */
    val hostForNewSession: HostConnection?
        get() = listed.firstOrNull { it.hasLaunchToTell } ?: listed.filter { it.online }.maxByOrNull { it.lastActivity }

    /** A session named from elsewhere, to show once it is there: until then, its Mac's sessions are listed. */
    fun openSession(host: String, session: String) {
        val mac = host(host) ?: return
        openSession = host to session
        tab = Tab.SESSIONS
        onlyHost = host
        if (!mac.online) connect(host)
    }

    /** The session to show, once it is listed. */
    val opens: SessionModel? get() = openSession?.let { (host, session) -> host(host)?.sessions?.get(session) }

    /** It is shown: the list has every Mac's again. */
    fun opened() {
        openSession = null
        onlyHost = null
    }

    // Hubs

    private fun findHubs() {
        hubs = (core.call("hubs") as? JsonObject).orEmpty().mapNotNull { (id, hub) -> hub.text?.let { id to it } }.toMap()
    }

    /** The Mac [host] is reached through, or would be if the user hadn't turned that off. */
    fun hub(host: HostConnection): HostConnection? = host(hubs[host.id])

    /** The user's name for a Mac, on this device only; an empty one brings its own back. */
    fun rename(host: HostConnection, name: String) {
        core.call("rename", "host" to host.id, "name" to name)
    }

    fun setHubLink(host: HostConnection, on: Boolean) {
        core.call("hub_link", "host" to host.id, "on" to on)
    }

    // What the core says

    override fun stored(record: JsonObject) {
        // One said before the Mac was paired again is about the earlier pairing.
        host(record.str("id"))?.takeIf { it.record.long("enrollment") == record.long("enrollment") }?.let { host ->
            val before = host.name
            host.stored(record)
            if (host.name != before) (hosts - host).forEach { it.renamed(host.id, host.name) }
        }
        findHubs()
        notifications.changed()
    }

    override fun message(link: Long, host: String, message: ServerMessage, json: String) {
        host(host)?.takeIf { it.hears(link) }?.message(message, json)
    }

    override fun event(link: Long, host: String, kind: String, json: String) {
        if (host.isEmpty()) {
            val o = parseObject(json) ?: return
            if (pairing?.event(kind, o) == true) return
            // The Mac confirmed as this device gave it up.
            o.obj("host")?.takeIf { host(it.str("id")) == null }?.let(::unpairStray)
            return
        }
        when (kind) {
            "removed" -> host(host)?.let { connection ->
                // Paired again meanwhile: it was about the earlier pairing.
                if (parseObject(json)?.long("enrollment") == connection.record.long("enrollment")) removedByMac(connection)
            }
            "untold" -> {
                store.told(host, parseObject(json)?.long("enrollment"))
                untold = store.untold
            }
            "notify" -> host(host)?.takeIf { it.hears(link) }?.let { notifications.unsure(host, parseObject(json)?.isOn("unsure") == true) }
            else -> host(host)?.takeIf { it.hears(link) }?.event(kind, json)
        }
    }

    // Pairing

    var pairing by mutableStateOf<Pairing?>(null)
        private set

    fun pair(link: String): Pairing {
        val name = preferences.deviceName.trim().ifEmpty { tr("My iPhone") }
        pairing?.let { if (it.busy) it.giveUp() }
        val number = core.call("pair", "link" to link.trim(), "name" to name, "model" to device).toString().toLong()
        return Pairing(number, hostOf(link), core, ::add).also { pairing = it }
    }

    /**
     * Adds a Mac both sides confirmed, or the one it was paired again as, and connects to it. What
     * went wrong, if it couldn't be stored: then the Mac is told to drop this device.
     */
    private fun add(record: JsonObject): String? {
        val id = record.str("id") ?: return tr("Couldn't save the paired Mac.")
        val added = store.adding(id) { core.call("add", "record" to record) } as? JsonObject
        if (added == null) {
            // One paired before holds: the Mac has this device either way.
            if (host(id) == null) unpairStray(record)
            return tr("Couldn't save the paired Mac.")
        }
        untold = store.untold
        val new = connection(added)
        new.earlierLinks = core.call("last_link").number ?: 0
        hosts = hosts.filter { it.id != id } + new
        notifications.changed()
        findHubs()
        connect(id)
        return null
    }

    private fun unpairStray(record: JsonObject) {
        Log.add("unpairing a Mac paired but not kept")
        store.tell(record)
        untold = store.untold
        core.call("unpair", "record" to record)
    }

    /**
     * Another paired Mac than [id] whose name, its own or the user's for it, reads the same. The name
     * is the Mac's to choose, so a stranger's may take one already in the list: pairing warns before
     * adding it.
     */
    fun namesake(id: String?, name: String): HostConnection? =
        hosts.find { host -> host.id != id && listOf(host.name, host.ownName).any { comparable(it) == comparable(name) } }

    /** The Mac a link is for; null when it can't be read. */
    fun hostOf(link: String): String? = (core.call("check_link", "link" to link.trim()) as? JsonObject)?.str("host")

    // Forgetting

    /** Forgets a Mac: it goes from the list at once, and is told, so it drops this device too. */
    fun forget(host: HostConnection) {
        if (!store.forget(host.id, tell = true)) {
            notice = tr("%@ wasn't forgotten: the list of Macs couldn't be saved. Try again.", host.name)
            return
        }
        untold = store.untold
        core.call("remove", "host" to host.id, "tell" to true)
        drop(host)
    }

    /** The user stops trying to tell a Mac this device unpaired itself from. */
    fun stopTelling(mac: HostStore.Untold) {
        core.call("stop_unpairing", "host" to mac.id)
        store.told(mac.id)
        untold = store.untold
        notice = tr("%@ wasn't told. To remove this device there too, choose Paired Devices… in the Denrei menu on the Mac, and revoke it.", mac.name)
    }

    private fun removedByMac(host: HostConnection) {
        store.forget(host.id, tell = false)
        core.call("remove", "host" to host.id, "tell" to false)
        drop(host)
        notice = tr("%@ removed this device. To use it from here again, pair it again.", host.name)
    }

    private fun drop(host: HostConnection) {
        hosts = hosts - host
        host.event("state", """{"state":"offline"}""")
        host.launching.forget()
        cache.forget(host.id)
        notifications.forgot(host.id)
        if (onlyHost == host.id) onlyHost = null
        if (openSession?.first == host.id) openSession = null
        findHubs()
        if (attention.keepOnly(hosts.map { it.id }.toSet())) attentionChanged()
    }

    private companion object {
        /** Without case, accents, width and spaces. */
        fun comparable(name: String): String = Normalizer.normalize(name, Normalizer.Form.NFKD)
            .filter { !it.isWhitespace() && Character.getType(it) != Character.NON_SPACING_MARK.toInt() }.lowercase()
    }
}

/** One pairing, from its link until it is done, or failed (docs/spec/06-security.md#pairing). */
class Pairing(
    private val number: Long,
    /** The Mac's id, as its link says. */
    val host: String?,
    private val core: Core,
    private val add: (JsonObject) -> String?,
) {
    sealed interface Step {
        data object Connecting : Step

        /** The Mac shows the words too. [matched]: the user said they match here. */
        data class Compare(val words: List<String>, val mac: String, val matched: Boolean) : Step

        data class Done(val mac: String) : Step

        class Failed(private val say: () -> String) : Step {
            val why: String get() = say()
        }
    }

    var step by mutableStateOf<Step>(Step.Connecting)
        private set

    /** The link can't be used again. */
    var spent = false
        private set
    private var givenUp = false
    val busy get() = !givenUp && (step == Step.Connecting || step is Step.Compare)

    /** False when it isn't about this pairing, or that is given up. */
    fun event(kind: String, o: JsonObject): Boolean {
        if (o.long("pairing") != number || givenUp) return false
        when (kind) {
            "pair.words" -> step = Step.Compare(o.strings("words"), o.str("name").orEmpty(), false)
            "pair.done" -> o.obj("host")?.let { step = add(it)?.let { why -> Step.Failed { why } } ?: Step.Done(it.str("name").orEmpty()) }
            "pair.failed" -> {
                spent = o.isOn("spent")
                o.obj("error")?.let { error -> step = Step.Failed { ConnectionFailed(error).words(JsonPrimitive("pair")).said() } }
            }
        }
        return true
    }

    fun wordsMatch() {
        val shown = step as? Step.Compare ?: return
        step = shown.copy(matched = true)
        core.call("answer_pairing", "pairing" to number, "matches" to true)
    }

    /** The Mac is told. One its confirmation paired meanwhile is unpaired again, by the core. */
    fun giveUp() {
        givenUp = true
        core.call("answer_pairing", "pairing" to number, "matches" to false)
    }
}
