package dev.hsbrysk.denrei.model

import dev.hsbrysk.denrei.core.SessionCore
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonObject

/** How much of a Mac is in use, as its page shows it (`Question::Usage` in the core). */
data class MacUsage(
    /** Null in the first answer after a while. */
    val cpu: Int?,
    val memory: Int,
    /** `10.9 / 16 GB`. */
    val memoryOf: String,
    val disk: Disk?,
    /** Null on a Mac without one. */
    val battery: Battery?,
    /** After how many milliseconds to ask again. */
    val again: Long,
) {
    /** [free]: `95 GB`. */
    data class Disk(val percent: Int, val free: String, val room: Room)

    data class Battery(val percent: Int, val power: Power, val room: Room)

    /** What a Mac with a battery runs on. */
    enum class Power { CHARGING, PLUGGED_IN, BATTERY }

    /** How much is left, on the disk or in the battery. */
    enum class Room { ENOUGH, LOW, VERY_LOW }

    companion object {
        fun of(data: JsonObject?): MacUsage? {
            val shown = SessionCore.ask("usage", data ?: return null) as? JsonObject ?: return null
            val memory = shown.obj("memory") ?: return null
            return MacUsage(
                shown.int("cpu"), memory.int("percent") ?: return null, memory.str("of").orEmpty(),
                shown.obj("disk")?.let { Disk(it.int("percent") ?: 0, it.str("free").orEmpty(), it.room()) },
                shown.obj("battery")?.let { Battery(it.int("percent") ?: 0, Power.entries.find { power -> power.name.lowercase() == it.str("power") } ?: Power.BATTERY, it.room()) },
                shown.long("again") ?: EVERY,
            )
        }

        private fun JsonObject.room() = Room.entries.find { it.name.lowercase() == str("room") } ?: Room.ENOUGH
    }
}

/** What a Mac said of its use while its page was open. */
data class UsageHistory(val latest: MacUsage? = null, val cpu: List<Point> = emptyList(), val memory: List<Point> = emptyList()) {
    data class Point(val at: Long, val percent: Int)

    /** Without what is no longer how it is. */
    fun still(now: Long): UsageHistory = if (memory.isEmpty() || now - memory.last().at > GAP) UsageHistory() else this

    fun and(usage: MacUsage, now: Long): UsageHistory {
        val kept = still(now)
        fun List<Point>.with(percent: Int?): List<Point> {
            val all = if (percent == null) this else this + Point(now, percent)
            // One point before the start stays, for the line to reach the edge.
            return all.drop(all.indexOfLast { now - it.at >= SPAN }.coerceAtLeast(0))
        }
        return UsageHistory(usage, kept.cpu.with(usage.cpu), kept.memory.with(usage.memory))
    }

    companion object {
        /** How far back the graphs go. */
        const val SPAN = 120_000L

        /** After this long without an answer, nothing is shown until the next, and the graphs start over. */
        private const val GAP = 10_000L
    }
}

private const val EVERY = 2000L

/**
 * Asks the Mac how much of it is in use, again and again until it is cancelled. A Mac that doesn't
 * know the question isn't asked again.
 */
suspend fun HostConnection.followUsage() = coroutineScope {
    // While an answer is waited for, too.
    val watch = launch {
        while (true) {
            usage = usage.still(System.currentTimeMillis())
            delay(1000)
        }
    }
    var wait: Long? = 0
    while (wait != null) {
        delay(wait)
        wait = askUsage()
    }
    watch.cancel()
}

/** Asks once: after how many milliseconds to ask again, or null for not at all. */
private suspend fun HostConnection.askUsage(): Long? {
    try {
        val now = MacUsage.of(send(Op.hostUsage()).data) ?: return EVERY
        usage = usage.and(now, System.currentTimeMillis())
        return now.again
    } catch (e: Trouble) {
        if ((e as? CommandFailed)?.code != "unsupported") return EVERY
        usage = UsageHistory()
        return null
    }
}
