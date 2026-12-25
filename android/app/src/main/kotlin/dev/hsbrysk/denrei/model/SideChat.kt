package dev.hsbrysk.denrei.model

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue

/**
 * A session's side chat (docs/spec/07-ios-app.md#side-chat): what was asked beside the
 * conversation, and answered. The Mac's log has it all, so it comes again with the replay.
 */
class SideChat {
    data class Exchange(
        /** The command that asked it. */
        val id: String,
        val side: String,
        val question: String,
        val state: State,
    )

    sealed interface State {
        data object Sending : State

        /** The answer so far, when the agent shows it as it writes. */
        data class Asking(val text: String?) : State

        data class Answered(val markdown: String) : State

        data class Failed(val why: String) : State

        data object Stopped : State

        /** Nothing more comes. */
        val over get() = this !is Sending && this !is Asking
    }

    /** The Mac answers side questions. */
    var offered by mutableStateOf(false)

    /** The sheet's draft, kept while it is closed. */
    var draft by mutableStateOf("")

    /** The sheet is on screen: what comes in the side chat it shows is seen. */
    var shown = false
        set(value) {
            field = value
            if (value) return seen()
            // One opened for its answer was a visit: next time the latest shows again.
            if (visiting) current = all.lastOrNull()?.side
            visiting = false
        }

    /** The sheet shows a side chat for its answer, not the latest one. */
    private var visiting = false
    private var unseen by mutableStateOf(listOf<String>())
    val unread get() = unseen.isNotEmpty()
    private var all by mutableStateOf(listOf<Exchange>())
    private var current by mutableStateOf<String?>(null)

    /** The side chat the Mac is asked to forget, until it has. */
    var clearing by mutableStateOf<String?>(null)
        private set
    private val cleared = mutableSetOf<String>()

    /**
     * The questions whose answer is news also when the replay brings it: those asked here since the
     * app started, and those on their way as the connection was lost.
     */
    private val awaited = mutableSetOf<String>()

    /** How many questions were asked here: the chat goes to each. */
    var asked by mutableIntStateOf(0)
        private set

    val exchanges get() = all.filter { it.side == current }
    val asking get() = all.lastOrNull { it.side == current && !it.state.over }

    /** Shows the side chat that was answered last and hasn't been seen, if there is one. */
    fun openUnread() {
        val side = unseen.lastOrNull() ?: return
        visiting = side != all.lastOrNull()?.side
        current = side
        if (shown) seen()
    }

    private fun seen() {
        unseen = unseen - listOfNotNull(current).toSet()
    }

    fun addToDraft(question: String) {
        draft = listOf(draft.trim(), question).filter { it.isNotEmpty() }.joinToString("\n\n")
    }

    /** One asked while the side chat is being cleared begins another. */
    fun begin(question: String): Exchange {
        asked += 1
        val side = current?.takeIf { it != clearing } ?: UuidV7.make()
        current = side
        val exchange = Exchange(UuidV7.make(), side, question, State.Sending)
        all = all + exchange
        awaited += exchange.id
        return exchange
    }

    /** One the Mac says it has (its answer was lost, not the question) goes on. */
    fun failed(id: String, why: String) = update(id) { if (it == State.Sending) State.Failed(why) else it }

    /** Takes a question away that failed or was stopped, to ask it again. */
    fun remove(id: String) {
        all = all.filterNot { it.id == id && it.state.over }
    }

    /** The side chat is to be over: its id, for the Mac to forget. It stays until the Mac has. */
    fun clear(): String? {
        if (clearing != null) return null
        clearing = current
        return clearing
    }

    /** The Mac didn't say that it forgot it. Whether it is still here. */
    fun notCleared(side: String): Boolean {
        if (clearing != side) return false
        clearing = null
        return true
    }

    fun forget(side: String) {
        if (clearing == side) clearing = null
        cleared += side
        all = all.filter { it.side != side }
        if (current == side) current = null
        unseen = unseen - side
    }

    /** A replay begins: what is on its way now may have been answered meanwhile. */
    fun catchingUp() {
        awaited += all.filter { !it.state.over }.map { it.id }
    }

    /** Another history. */
    fun reset() {
        all = emptyList()
        current = null
        clearing = null
        unseen = emptyList()
    }

    /** [live]: not from the replay. */
    fun apply(update: SideUpdate, live: Boolean) {
        if (update.side in cleared) return
        when (update.state) {
            SideUpdate.CLEARED -> forget(update.side)
            SideUpdate.ASKING -> {
                if (all.any { it.id == update.commandId }) return update(update.commandId) { State.Asking(null) }
                all = all + Exchange(update.commandId, update.side, update.question.orEmpty(), State.Asking(null))
                // The latest side chat, whichever device began it, unless this one is in another.
                if (!shown || current == null) current = update.side
            }
            SideUpdate.ANSWERED -> {
                update(update.commandId) { State.Answered(update.answer.orEmpty()) }
                val news = live || update.commandId in awaited
                if (news && !(shown && update.side == current) && all.any { it.id == update.commandId }) {
                    unseen = unseen - update.side + update.side
                }
            }
            SideUpdate.FAILED -> update(update.commandId) { State.Failed(update.reason?.userText.orEmpty()) }
            SideUpdate.CANCELLED -> update(update.commandId) { State.Stopped }
        }
    }

    /** The answer so far. */
    fun apply(partial: ServerMessage.SidePartial) =
        update(partial.commandId) { if (it is State.Asking) State.Asking(partial.text) else it }

    private fun update(id: String, change: (State) -> State) {
        all = all.map { if (it.id == id) it.copy(state = change(it.state)) else it }
    }

    companion object {
        /** An answer as a quote, for the session's composer. */
        fun quote(answer: String): String =
            answer.trim().lines().joinToString("\n") { if (it.isEmpty()) ">" else "> $it" } + "\n\n"
    }
}
