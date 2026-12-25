package dev.hsbrysk.denrei.model

import kotlinx.serialization.json.JsonObject

/**
 * How many sessions need the user, as the app last saw each Mac: kept for the widget, which shows it
 * also while the app doesn't run (docs/spec/10-android-app.md#widget).
 */
class Attention(private val kept: Kept) {
    data class First(val host: String, val session: String, val name: String)

    /** Null [seen] when the app has seen no Mac yet. */
    data class Shown(val count: Int, val first: First?, val seen: Long?)

    private val hosts get() = kept.json(KEY).orEmpty()

    /** What a connected Mac has. Whether that is news to the widget. */
    fun saw(host: HostConnection, at: Long): Boolean {
        val waiting = host.sessions(Section.NEEDS_YOU)
        return saw(host.id, waiting.size, waiting.firstOrNull()?.let { First(host.id, it.id, it.title) }, at)
    }

    internal fun saw(host: String, count: Int, first: First?, at: Long): Boolean {
        val before = shown()
        val now = jsonOf("count" to count, "session" to first?.session, "name" to first?.name, "at" to at)
        kept[KEY] = JsonObject(hosts + (host to now)).toString()
        return shown().copy(seen = null) != before.copy(seen = null) || before.seen == null
    }

    /** Only the paired Macs count. */
    fun keepOnly(paired: Set<String>): Boolean {
        val all = hosts
        if (all.keys.all { it in paired }) return false
        kept[KEY] = JsonObject(all.filterKeys { it in paired }).toString()
        return true
    }

    fun shown(): Shown {
        val all = hosts.mapNotNull { (id, value) -> (value as? JsonObject)?.let { id to it } }
        val first = all.firstOrNull { (it.second.int("count") ?: 0) > 0 }?.let { (id, o) ->
            First(id, o.str("session") ?: return@let null, o.str("name").orEmpty())
        }
        return Shown(all.sumOf { it.second.int("count") ?: 0 }, first, all.mapNotNull { it.second.long("at") }.maxOrNull())
    }

    private companion object {
        const val KEY = "needsYou"
    }
}
