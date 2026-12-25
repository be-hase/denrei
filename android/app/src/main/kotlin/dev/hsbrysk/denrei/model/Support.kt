package dev.hsbrysk.denrei.model

import java.util.Date
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject

/** What the models start outlives the screen that asked for it. */
val main = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)

/** What happened lately, in English, for the log screen. In memory only. */
object Log {
    data class Line(val at: Date, val text: String)

    private const val KEPT = 500
    private val kept = ArrayDeque<Line>()

    val lines: List<Line> get() = synchronized(kept) { kept.toList() }

    fun add(text: String) {
        synchronized(kept) {
            kept.addLast(Line(Date(), text))
            if (kept.size > KEPT) kept.removeFirst()
        }
    }
}

/** Small things kept across restarts of the app: texts by key. */
interface Kept {
    operator fun get(key: String): String?

    /** Null removes it. */
    operator fun set(key: String, value: String?)
}

fun Kept.json(key: String): JsonObject? = get(key)?.let(::parseObject)

fun Kept.texts(key: String): List<String> = json(key)?.strings("list").orEmpty()

fun Kept.setTexts(key: String, list: List<String>) {
    set(key, if (list.isEmpty()) null else jsonOf("list" to list).toString())
}

/** An object of texts, numbers, booleans, lists and elements; what is null is left out. */
fun jsonOf(vararg fields: Pair<String, Any?>): JsonObject =
    JsonObject(fields.mapNotNull { (key, value) -> value?.let { key to element(it) } }.toMap())

private fun element(value: Any): JsonElement = when (value) {
    is JsonElement -> value
    is String -> kotlinx.serialization.json.JsonPrimitive(value)
    is Number -> kotlinx.serialization.json.JsonPrimitive(value)
    is Boolean -> kotlinx.serialization.json.JsonPrimitive(value)
    is Iterable<*> -> kotlinx.serialization.json.JsonArray(value.map { element(it!!) })
    else -> error("not for JSON: ${value::class}")
}

/** The core, which has the connections (`daemon/crates/denrei-device`). */
interface Core {
    /** Runs a command; its answer. */
    fun call(what: String, vararg fields: Pair<String, Any?>): JsonElement
}

/** What was dictated, or put back, after what is written already. */
fun String.appending(more: String): String = trim().let { if (it.isEmpty()) more else "$it $more" }
