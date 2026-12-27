package dev.hsbrysk.denrei.model

import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject

/** What a device may do with a session, and what the user is told of that, as the core says. */
data class May(
    /** The id of the agent's conversation, which `resume` takes. */
    val conversation: String? = null,
    /** Something at the Mac has it: the Mac queues instructions meanwhile. */
    val openAtMac: Boolean = false,
    /** Another Codex at the Mac has its thread: this device can go on in a copy. */
    val copy: Boolean = false,
    /** Its Codex thread is archived: nothing goes on in it until it is taken out. */
    val archived: Boolean = false,
    /** It ended here, and something at the Mac may still have it. */
    val maybeOpenAtMac: Boolean = false,

    /** It is launched and still runs. */
    val end: Boolean = false,
    /** The launch that ends then. Null when this device doesn't know it: the session is ended. */
    val launch: String? = null,
    /** What its launch started couldn't be stopped, and no stop since was told. */
    val stopFailed: Boolean = false,
    /** Ending it stops nothing at the Mac: something else there has the conversation. */
    val staysAtMac: Boolean = false,
    /** Ending it stops or loses something, or it goes on at the Mac: it asks first. */
    val endAsks: Boolean = false,
    val endSays: String = "",
    /** It is attached at the Mac (denrei for Mac 0.1.4 and older): a device disconnects it instead. */
    val disconnect: Boolean = false,
    val disconnectSays: String = "",
    /** It is in Ended, and End doesn't apply to it. */
    val resume: Boolean = false,
    /** For one in Ended, in place of what it does. */
    val endedSays: String? = null,

    /** It has settings to change. */
    val settings: Boolean = false,
    /** It takes them in place, during a turn too: Claude Code that the Mac's denrei runs. */
    val settingsAnytime: Boolean = false,
    /** Why they can't be changed now. */
    val settingsBlocked: String? = null,

    /** The command that opens its conversation in a terminal at the Mac. */
    val command: String? = null,
    val opening: Opening = Opening.THERE,
    /** Where `/clear` and `/new` start the new session: the directory, and whether in a new worktree. */
    val freshPath: String = "",
    val freshWorktree: Boolean = false,
) {
    /** How [command] opens the conversation at the Mac. */
    enum class Opening {
        /** It goes on there. */
        THERE,

        /** There too, at the same time: a Codex thread on the app-server the terminal uses. */
        BESIDES,

        /** There once it has been ended here: denrei for Mac 0.1.4 and older. */
        ONCE_ENDED,
    }

    companion object {
        fun of(o: JsonObject): May {
            fun said(key: String) = o[key]?.takeIf { it !is JsonNull }?.said()
            val fresh = o.obj("fresh")
            return May(
                conversation = o.str("conversation"),
                openAtMac = o.isOn("open_at_mac"),
                copy = o.isOn("copy"),
                archived = o.isOn("archived"),
                maybeOpenAtMac = o.isOn("maybe_open_at_mac"),
                end = o.isOn("end"),
                launch = o.str("launch"),
                stopFailed = o.isOn("stop_failed"),
                staysAtMac = o.isOn("stays_at_mac"),
                endAsks = o.isOn("end_asks"),
                endSays = o.list("end_says").orEmpty().joinToString("\n") { it.said() },
                disconnect = o.isOn("disconnect"),
                disconnectSays = o["disconnect_says"].said(),
                resume = o.isOn("resume"),
                endedSays = said("ended_says"),
                settings = o.isOn("settings"),
                settingsAnytime = o.isOn("settings_anytime"),
                settingsBlocked = said("settings_blocked"),
                command = o.str("command"),
                opening = Opening.valueOf(o.str("opening")!!.uppercase()),
                freshPath = fresh?.str("path").orEmpty(),
                freshWorktree = fresh?.isOn("worktree") == true,
            )
        }
    }
}
