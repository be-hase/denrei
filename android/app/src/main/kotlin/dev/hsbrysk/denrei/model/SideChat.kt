package dev.hsbrysk.denrei.model

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject

/**
 * A session's side chat (docs/spec/07-ios-app.md#side-chat): what was asked beside the
 * conversation, and answered. The Mac's log has it all, so it comes again with the replay. [ask]
 * has the core do something in the session.
 */
class SideChat(private val ask: (String, Array<out Pair<String, Any?>>) -> JsonElement?) {
    data class Exchange(
        /** The command that asked it. */
        val id: String,
        val side: String,
        val question: String,
        val state: State,
    ) {
        companion object {
            fun of(o: JsonObject) =
                Exchange(o.str("id").orEmpty(), o.str("side").orEmpty(), o.str("question").orEmpty(), State.of(o["state"]))
        }
    }

    sealed interface State {
        data object Sending : State

        /** The answer so far, when the agent shows it as it writes. */
        data class Asking(val text: String?) : State

        data class Answered(val markdown: String) : State

        data class Failed(private val said: JsonElement?) : State {
            val why: String get() = said.said()
        }

        data object Stopped : State

        /** Nothing more comes. */
        val over get() = this !is Sending && this !is Asking

        companion object {
            /** As the core says it. */
            fun of(said: JsonElement?): State {
                val o = said as? JsonObject ?: return if (said.text == "stopped") Stopped else Sending
                return when {
                    "asking" in o -> Asking(o.str("asking"))
                    "answered" in o -> Answered(o.str("answered").orEmpty())
                    else -> Failed(o["failed"])
                }
            }
        }
    }

    /** The Mac answers side questions. */
    var offered by mutableStateOf(false)
        private set

    /** The sheet's draft, kept while it is closed. */
    var draft by mutableStateOf("")

    /** The sheet is on screen: what comes in the side chat it shows is seen. */
    var shown = false
        set(value) {
            field = value
            did("side_shown", "on" to value)
        }
    var unread by mutableStateOf(false)
        private set

    /** The side chat the Mac is asked to forget, until it has. */
    var clearing by mutableStateOf<String?>(null)
        private set

    /** How many questions were asked here: the chat goes to each. */
    var asked by mutableIntStateOf(0)
        private set

    /** Those of the side chat the sheet shows. */
    var exchanges by mutableStateOf(listOf<Exchange>())
        private set
    val asking get() = exchanges.lastOrNull { !it.state.over }

    /** Shows the side chat that was answered last and hasn't been seen, if there is one. */
    fun openUnread() {
        did("side_unread")
    }

    fun addToDraft(question: String) {
        draft = listOf(draft.trim(), question).filter { it.isNotEmpty() }.joinToString("\n\n")
    }

    /** One asked while the side chat is being cleared begins another. */
    fun begin(question: String): Exchange = Exchange.of(did("side_begin", "question" to question) as JsonObject)

    /** One the Mac says it has (its answer was lost, not the question) goes on. */
    fun failed(id: String, why: JsonElement) {
        did("side_failed", "id" to id, "why" to why)
    }

    /** Takes a question away that failed or was stopped, to ask it again. */
    fun remove(id: String) {
        did("side_remove", "id" to id)
    }

    /** The side chat is to be over: its id, for the Mac to forget. It stays until the Mac has. */
    fun clear(): String? = did("side_clear").text

    /** The Mac didn't say that it forgot it. Whether it is still here. */
    fun notCleared(side: String): Boolean = did("side_not_cleared", "side" to side).isTrue

    fun forget(side: String) {
        did("side_forget", "side" to side)
    }

    /** What the core says of it. */
    internal fun set(field: String, value: JsonElement) {
        when (field) {
            "side" -> exchanges = (value as? JsonArray).orEmpty().filterIsInstance<JsonObject>().map(Exchange::of)
            "side_offered" -> offered = value.isTrue
            "side_unread" -> unread = value.isTrue
            "side_clearing" -> clearing = value.text
            "side_asked" -> asked = value.number?.toInt() ?: 0
        }
    }

    private fun did(what: String, vararg fields: Pair<String, Any?>): JsonElement? = ask(what, fields)

    companion object {
        /** An answer as a quote, for the session's composer. */
        fun quote(answer: String): String =
            answer.trim().lines().joinToString("\n") { if (it.isEmpty()) ">" else "> $it" } + "\n\n"
    }
}
