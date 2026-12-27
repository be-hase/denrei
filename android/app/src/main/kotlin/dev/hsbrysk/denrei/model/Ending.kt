package dev.hsbrysk.denrei.model

import dev.hsbrysk.denrei.Strings
import dev.hsbrysk.denrei.core.SessionCore
import java.text.Collator
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject

/** One End Sessions lists, as the core says: by its launch, or by session for one whose launch this device doesn't know. */
data class EndItem(
    val key: String,
    val op: Op,
    val title: String,
    /** Something is lost by ending it, or it is still starting. */
    val asks: Boolean,
    private val says: JsonElement?,
    /** What ending it does, for [endMessage]. */
    internal val ending: JsonObject,
) {
    /** The agent, the directory, and what else is to know. */
    val detail: String get() = says.said()

    companion object {
        internal fun of(o: JsonObject) = EndItem(
            o.str("key").orEmpty(), Op.sessionEnd(o.str("s"), o.str("launch")), SessionModel.title(o.obj("title")), o.isOn("asks"), o["detail"],
            o.obj("ending") ?: JsonObject(emptyMap()),
        )
    }
}

/** By their titles, as the app's language sorts them. */
fun List<EndItem>.byTitle(): List<EndItem> =
    sortedWith(compareBy<EndItem, String>(Collator.getInstance(Strings.locale)) { it.title }.thenBy { it.detail })

/** What ending [items] does. */
fun endMessage(items: List<EndItem>): String =
    (SessionCore.ask("ends_say", jsonOf("ending" to items.map { it.ending })) as? JsonArray).orEmpty().joinToString("\n") { it.said() }
