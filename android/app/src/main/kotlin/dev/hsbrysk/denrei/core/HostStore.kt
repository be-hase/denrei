package dev.hsbrysk.denrei.core

import dev.hsbrysk.denrei.model.Log
import dev.hsbrysk.denrei.model.jsonOf
import dev.hsbrysk.denrei.model.long
import dev.hsbrysk.denrei.model.obj
import dev.hsbrysk.denrei.model.objects
import dev.hsbrysk.denrei.model.parseObject
import dev.hsbrysk.denrei.model.str
import kotlinx.serialization.json.JsonObject

/** Where the list of Macs is kept: the vault in the app. */
interface Safe {
    fun read(name: String): ByteArray?

    fun write(name: String, data: ByteArray)
}

/**
 * The paired Macs, as the core has them, and those this device unpaired itself from that haven't
 * been told yet. One file, so that forgetting a Mac moves it from one list to the other in one
 * write: a Mac is never in neither. Used from any thread.
 */
class HostStore(private val safe: Safe, private val now: () -> Long = System::currentTimeMillis) {
    /** A Mac this device unpaired itself from. [at]: since when. */
    data class Untold(val record: JsonObject, val at: Long) {
        val id get() = record.str("id")!!
        val name get() = record.str("alias") ?: record.str("name").orEmpty()
    }

    private data class Lists(val hosts: List<JsonObject>, val untold: List<Untold>)

    private var lists: Lists

    /** The Mac being added: any other the core stores is one of the list. */
    private var adding: String? = null

    init {
        val stored = safe.read(FILE)?.decodeToString()?.let { parseObject(it) ?: error("the list of Macs can't be read") }
        val hosts = stored?.objects("hosts").orEmpty().filter { it.str("id") != null }
        val untold = stored?.objects("unpairing").orEmpty().mapNotNull { o ->
            o.obj("record")?.takeIf { it.str("id") != null }?.let { Untold(it, o.long("at") ?: 0) }
        }
        lists = Lists(hosts, untold.filter { now() - it.at < LIFETIME })
    }

    val hosts: List<JsonObject> @Synchronized get() = lists.hosts
    val untold: List<Untold> @Synchronized get() = lists.untold

    private fun save(new: Lists): Boolean {
        val json = jsonOf(
            "hosts" to new.hosts,
            "unpairing" to new.untold.map { jsonOf("record" to it.record, "at" to it.at) },
        )
        return try {
            safe.write(FILE, json.toString().toByteArray())
            lists = new
            true
        } catch (e: Exception) {
            Log.add("cannot store the list of Macs: $e")
            false
        }
    }

    /** Stores what the core changed. One that isn't in the list any more stays out of it. */
    @Synchronized
    fun store(record: JsonObject): Boolean {
        val id = record.str("id")
        val known = lists.hosts.any { it.str("id") == id }
        if (!known && id != adding) return true
        val hosts = if (known) lists.hosts.map { if (it.str("id") == id) record else it } else lists.hosts + record
        // Paired again: not to be told it was unpaired.
        return save(Lists(hosts, if (id == adding) lists.untold.filter { it.id != id } else lists.untold))
    }

    /** The core stores [id], a Mac just paired, in [add]. */
    fun <T> adding(id: String, add: () -> T): T {
        synchronized(this) { adding = id }
        try {
            return add()
        } finally {
            synchronized(this) { adding = null }
        }
    }

    /** Takes a Mac off the list. [tell]: it is to be told. */
    @Synchronized
    fun forget(id: String, tell: Boolean): Boolean {
        val gone = lists.hosts.find { it.str("id") == id } ?: return true
        return save(Lists(lists.hosts - gone, if (tell) others(id) + Untold(gone, now()) else lists.untold))
    }

    /** A Mac that paired this device, which this device didn't keep: it is to be told. */
    @Synchronized
    fun tell(record: JsonObject): Boolean = save(lists.copy(untold = others(record.str("id")) + Untold(record, now())))

    /**
     * It was told of the pairing [enrollment], or of any it had, or isn't to be told any more. One of
     * a later pairing is still to be.
     */
    @Synchronized
    fun told(id: String, enrollment: Long? = Long.MAX_VALUE) {
        val told = lists.untold.find { it.id == id } ?: return
        if ((told.record.long("enrollment") ?: 0) <= (enrollment ?: 0)) save(lists.copy(untold = others(id)))
    }

    private fun others(id: String?) = lists.untold.filter { it.id != id }

    companion object {
        private const val FILE = "hosts"

        /** As long as a Mac that is away can be expected back. */
        const val LIFETIME = 30L * 86_400_000
    }
}
