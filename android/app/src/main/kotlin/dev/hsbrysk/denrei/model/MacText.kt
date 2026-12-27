package dev.hsbrysk.denrei.model

import dev.hsbrysk.denrei.core.SessionCore
import dev.hsbrysk.denrei.tr
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject

/**
 * What denrei on the Mac writes for the user: its English, and what that says by code, with its
 * values (docs/spec/05-protocol.md#text-codes). A code this version knows is shown in the app's
 * language; any other text as it came, like what an agent or a tool wrote.
 */
data class MacText(val english: String, val detail: JsonObject? = null) {
    val code: String? get() = detail?.str("code")

    /** In the app's language, if this version knows its code. */
    val localized: String? get() = detail?.let(SessionCore::text).saidIfAny()

    val userText: String get() = localized ?: english

    companion object {
        /** The text in the field [key], with what the message's `detail` says of it. */
        fun of(o: JsonObject, key: String): MacText? = o.str(key)?.let { MacText(it, o.obj("detail")) }

        /** A diff, or in its place what [detail] says stands for one the Mac can't show. */
        fun diff(diff: String, detail: JsonObject?): String = MacText(diff, detail).userText
    }
}

/**
 * A text the core gives: as it is, or one of the app's own by its key, with what fills it. It is in
 * the language the app has then, which can change while the app runs: what is kept is the text as
 * the core gave it, and this is asked when it is shown.
 */
fun JsonElement?.said(): String = when (this) {
    is JsonObject -> when (val more = this["more"]) {
        null -> tr(str("key").orEmpty(), *list("with").orEmpty().map<_, Any> { it.number ?: it.said() }.toTypedArray())
        // Below it, what says more.
        else -> "${this["text"].said()}\n(${more.said()})"
    }
    is JsonArray -> joinToString(" · ") { it.said() }
    else -> text.orEmpty()
}

/** ...or null when it gives none. */
fun JsonElement?.saidIfAny(): String? = if (this == null || this is JsonNull) null else said()

/** One of the app's own, as the core gives its texts: for what is kept until it is shown. */
fun say(key: String): JsonElement = jsonOf("key" to key)
