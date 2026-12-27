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
) : CoreEvents {
    var hosts by mutableStateOf(store.hosts.map(::connection))
        private set

    /** The Macs to be told that this device unpaired itself, until they are. */
    var untold by mutableStateOf(store.untold)
        private set

    /** Something to tell the user in the list until dismissed. */
    var notice by mutableStateOf<String?>(null)

    /** A pairing link opened from outside the app. */
    var pendingLink by mutableStateOf<String?>(null)

    /** A Mac to show, such as one just paired. */
    var openHost by mutableStateOf<String?>(null)

    /** A session to show once it is listed, with its Mac. */
    var openSession by mutableStateOf<Pair<String, String>?>(null)

    /** The hub each local-only Mac that has one is reached through. */
    private var hubs by mutableStateOf(mapOf<String, String>())
    private var active = false

    /** The Macs the user opened or connected to: connected in the foreground until they close it. */
    private var opened by mutableStateOf(setOf<String>())

    /** Those whose connection the user closed, until they open or connect to one again. */
    private var closed by mutableStateOf(setOf<String>())

    /** Something shared from another app, until a session for it is chosen. */
    var shared by mutableStateOf<Shared?>(null)

    /** How many sessions need the user changed. */
    var attentionChanged: () -> Unit = {}

    init {
        untold.forEach { core.call("unpair", "record" to it.record) }
        findHubs()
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
        hosts.filter(::connects).forEach { start(it.id) }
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

    fun services(found: List<Service>) {
        core.call("services", "services" to found.map { jsonOf("name" to it.name, "addrs" to it.addrs) })
    }

    // Which Macs to connect to

    /**
     * Whether the app connects to [host]: it is the only Mac, or the user opened or connected to it,
     * and they haven't closed its connection since. The other Macs wait until they are opened.
     */
    fun connects(host: HostConnection) = (hosts.size == 1 || host.id in opened) && host.id !in closed

    fun closedByUser(host: HostConnection) = host.id in closed

    private fun start(id: String) {
        if (active) core.call("connect", "host" to id)
    }

    private fun stop(id: String, keep: Boolean) = core.call("disconnect", "host" to id, "keep" to keep)

    /** The user opened a Mac, or asked to connect to it: one waiting to try again tries now. */
    fun connect(id: String) {
        if (host(id) == null) return
        closed = closed - id
        opened = opened + id
        start(id)
    }

    fun closeConnection(id: String) {
        closed = closed + id
        opened = opened - id
        stop(id, keep = false)
    }

    // Hubs

    private fun findHubs() {
        hubs = (core.call("hubs") as? JsonObject).orEmpty().mapNotNull { (id, hub) -> hub.text?.let { id to it } }.toMap()
    }

    /** The Mac [host] is reached through, or would be if the user hadn't turned that off. */
    fun hub(host: HostConnection): HostConnection? = host(hubs[host.id])

    fun setHubLink(host: HostConnection, on: Boolean) {
        core.call("hub_link", "host" to host.id, "on" to on)
    }

    // What the core says

    override fun stored(record: JsonObject) {
        // One said before the Mac was paired again is about the earlier pairing.
        host(record.str("id"))?.takeIf { it.record.long("enrollment") == record.long("enrollment") }?.stored(record)
        findHubs()
    }

    override fun message(link: Long, host: String, message: ServerMessage, json: String) {
        host(host)?.takeIf { it.hears(link) }?.message(message, json)
    }

    override fun event(link: Long, host: String, kind: String, json: String) {
        if (host.isEmpty()) {
            val o = parseObject(json) ?: return
            if (pairing?.event(kind, o) == true || kind != "pair.done") return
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
                store.told(host)
                untold = store.untold
            }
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
        findHubs()
        openHost = id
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
     * Another paired Mac than [id] whose name reads the same. The name is the Mac's to choose, so
     * a stranger's may take one already in the list: pairing warns before adding it.
     */
    fun namesake(id: String?, name: String): HostConnection? =
        hosts.find { it.id != id && comparable(it.name) == comparable(name) }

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
        opened = opened - host.id
        closed = closed - host.id
        findHubs()
        if (attention.keepOnly(hosts.map { it.id }.toSet())) attentionChanged()
        // The one left is the only Mac.
        hosts.filter(::connects).forEach { start(it.id) }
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
                o.obj("error")?.let { error -> step = Step.Failed { explain(ConnectionFailed(error)) } }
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

    private companion object {
        fun explain(error: ConnectionFailed): String = when (error.code) {
            "not_found" -> tr("The Mac wasn't found on this network. Is it still showing the QR code, on the same Wi-Fi or Personal Hotspot as this device?")
            "aborted" -> ConnectionFailed.known(error.refusal.orEmpty())
                ?.let { tr("The Mac refused (%@). The link may have expired: start pairing again on the Mac.", it) }
                ?: tr("The connection was refused. The link may have expired: start pairing again on the Mac.")
            "no_answer" -> tr("The Mac didn't answer over the internet. Is it still showing the QR code, with Denrei for Mac running?")
            "no_direct_path" ->
                tr("This network can't connect directly to the Mac. Try the iPhone's Personal Hotspot, or the same Wi-Fi as the Mac.")
            else -> error.said
        }
    }
}
