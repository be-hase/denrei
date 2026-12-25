package dev.hsbrysk.denrei.model

import dev.hsbrysk.denrei.tr
import kotlinx.serialization.json.JsonObject

/** An error with words for the user. Its message is for the log. */
abstract class Trouble(message: String) : Exception(message) {
    abstract val said: String
}

val Throwable.userText: String get() = (this as? Trouble)?.said ?: localizedMessage ?: toString()

/** One of the app's own, with what it says. */
class Said(override val said: String) : Trouble(said)

/** Why something with a Mac didn't work, as the core says it (`denrei-device/src/fail.rs`). */
class ConnectionFailed(val error: JsonObject) : Trouble(error.toString()) {
    constructor(code: String) : this(jsonOf("code" to code))

    val code = error.str("code").orEmpty()
    private val why get() = error.str("why").orEmpty()

    /** `app` or `mac`: the side that is too old for the other. */
    val outdated: String?
        get() = when (code) {
            "outdated" -> error.str("side")
            "aborted" -> outdatedBy(why)
            else -> null
        }

    /** Cleartext, which anyone on the network could have sent: shown, never acted on. */
    val refusal: String? get() = why.takeIf { code == "aborted" }

    override val said: String
        get() = when (code) {
            "not_found" -> tr("The Mac wasn't found on the local network.")
            "not_connected" -> tr("Not connected to the Mac.")
            "disconnected" -> tr("The Mac closed the connection.")
            "timeout" -> tr("The Mac didn't answer in time.")
            "network" -> tr("Network error: %@", reason(why))
            "aborted" -> known(why)?.let { tr("The Mac refused: %@", it) } ?: tr("The connection was refused.")
            "channel" -> if (why == "too large") tr("Too large to send.") else tr("The secure connection to the Mac failed.")
            "unexpected" -> tr("Something went wrong: %@", reason(why))
            "pairing_refused" -> tr("Not paired: %@", refused())
            "code_spent" -> tr("Not paired: %@", tr("this pairing code was already sent to the Mac; start pairing again on the Mac and scan the new code"))
            "pairing_interrupted" -> tr("Not paired: %@", tr("pairing was interrupted; start pairing again on the Mac and scan the new code"))
            "bad_link" -> when (why) {
                "not_a_link" -> tr("This is not a denrei pairing link.")
                "version" -> tr("This pairing link is for a newer version of denrei. Update the app.")
                else -> tr("This pairing link is damaged. Copy it again, or scan the QR code.")
            }
            "unpaired" -> tr("This Mac removed this device.")
            "closed" -> tr("The connection was closed.")
            "no_answer" -> tr("The Mac didn't answer over the internet.")
            "no_direct_path" -> tr("This network can't connect directly to the Mac.")
            "relay_offline" -> tr("The Mac isn't reachable over the internet. Check that denrei for Mac is running and the Mac is awake.")
            "relay_limited" -> tr("The gateway asks to wait %@ before trying again.", Activity.elapsed(error.long("retry_after") ?: 0))
            "relay" -> tr("The gateway can't be reached.")
            "outdated" -> if (outdated == "app") tr("Update denrei on this iPhone.") else tr("Update denrei for Mac.")
            "mac_refused" -> tr("The Mac refused: %@", MacText.of(error, "message")?.userText.orEmpty())
            "hub_unreachable" -> tr("The Mac isn't reachable over the internet. Is it awake, with denrei for Mac running?")
            "hub_busy", "mac_busy" -> tr("The Mac refused: %@", tr("the Mac is busy with other connections"))
            "hub_removed" -> tr("Something went wrong: %@", tr("the Mac it's reached through removed this device"))
            "hub_unlinked" -> tr("This Mac is no longer reached through another Mac.")
            "pair_again" -> tr("Pair this Mac again to find it on the local network.")
            "unstored" -> tr("Something went wrong: %@", tr("this device couldn't store the Mac's details"))
            else -> tr("The secure connection to the Mac failed.")
        }

    private fun refused(): String {
        val message = MacText.of(error, "message") ?: return tr("the Mac said no")
        return message.localized ?: when (message.english) {
            "" -> tr("the Mac said no")
            else -> reason(message.english)
        }
    }

    companion object {
        private fun outdatedBy(abort: String): String? = when {
            !abort.startsWith("handshake version ") -> null
            abort.endsWith(" is newer than this Mac's denrei; update denrei for Mac") -> "mac"
            abort.endsWith(" is too old for this Mac; update denrei on the device") -> "app"
            else -> null
        }

        /**
         * The reason of an abort, if it is one that denrei on the Mac gives. An abort is
         * unauthenticated: any other text is never shown.
         */
        fun known(why: String): String? = when (outdatedBy(why)) {
            "app" -> tr("this iPhone's denrei is too old")
            "mac" -> tr("denrei for Mac is too old")
            else -> reason(why).takeIf {
                why in setOf(
                    "this device was removed at the Mac", "this device is not paired",
                    "no pairing is waiting; run denrei pair", "another device is pairing",
                )
            }
        }

        private fun reason(why: String): String = when (why) {
            "this device was removed at the Mac" -> tr("this device was removed at the Mac")
            "this device is not paired" -> tr("this device is not paired")
            "no pairing is waiting; run denrei pair" -> tr("no pairing is waiting")
            "another device is pairing" -> tr("another device is pairing")
            else -> why
        }
    }
}

/** The Mac refused a command. */
class CommandFailed(val code: String?, val answer: MacText? = null, val data: JsonObject? = null) :
    Trouble(answer?.english ?: code ?: "refused") {
    override val said: String
        get() {
            // Words that say all there is, in the Mac's own terms.
            if (answer != null && answer.code in standalone) return answer.userText
            val known = known()
                ?: return answer?.let { tr("The Mac refused: %@", it.userText) }
                    ?: code?.let { tr("The Mac refused (%@).", it) } ?: tr("The Mac refused.")
            return detail?.let { "$known\n($it)" } ?: known
        }

    /** The Mac's words, unless they say what the code says already. */
    val detail: String?
        get() = answer?.takeIf { it.english.isNotEmpty() && (it.code == null || it.code !in stock[code].orEmpty()) }?.userText

    private fun known(): String? = when (code) {
        "no_session" -> tr("The Mac doesn't know this session any more.")
        "rc_off" -> tr("This session has ended.")
        "unsynced" -> tr("The Mac is still checking this session. Try again in a moment.")
        "stale" -> tr("It took too long to reach the Mac. Try again.")
        "old_epoch" -> tr("This session was resumed since. Try again.")
        "newer_turn" -> tr("A newer turn started at the Mac after the message you answered.")
        "old_turn" -> tr("That turn has already ended.")
        "stopped" -> tr("The turn was stopped from this device after this was sent.")
        "queue_full" -> tr("Too many instructions wait in this session already.")
        "not_latest" -> tr("A newer approval request has taken this one's place.")
        "closed" -> tr("This request is no longer open.")
        "handed_back" -> tr("This request went back to the Mac. Answer it at the Mac.")
        "at_mac" -> tr("This conversation is open at the Mac. Close it there to continue here.")
        "too_large" -> tr("Too long to send.")
        // This app's own: the Mac took a launch, and its answer names none.
        "bad_response" -> tr("The Mac didn't say which launch it started.")
        "not_paired", "not_allowed" -> tr("The Mac doesn't allow that from this device.")
        "unsupported" -> tr("Update denrei for Mac to do this from this device.")
        "outdated" -> if (answer?.code == "app_too_old") tr("Update denrei on this iPhone.") else tr("Update denrei for Mac.")
        else -> null
    }

    private companion object {
        /** The texts (by their codes) the Mac gives that say no more than [known] does. */
        val stock = mapOf(
            "no_session" to setOf("unknown_session", "unknown_launch"),
            "rc_off" to setOf("session_rc_off"),
            "unsynced" to setOf("unsynced"),
            "stale" to setOf("stale"),
            "old_epoch" to setOf("reconnected_since_sent", "reconnected_since_answered"),
            "newer_turn" to setOf("newer_turn"),
            "old_turn" to setOf("old_turn"),
            "stopped" to setOf("stopped_since_sent"),
            "not_latest" to setOf("newer_approval"),
            "closed" to setOf("request_closed"),
            "handed_back" to setOf("answer_at_pc", "wait_ended", "request_gone"),
            "unsupported" to setOf("unknown_command"),
            "outdated" to setOf("app_too_old", "mac_too_old"),
            "at_mac" to setOf("open_at_mac"),
        )

        /** Shown as they are, whatever the code: they say why and what to do. */
        val standalone = setOf(
            "busy_releasing", "mac_working", "mac_changed", "mac_not_closable", "mac_suspended",
            "take_over_too_late", "codex_open_in_app",
        )
    }
}

/** What the user is told when the Mac refuses a launch command: a code reads differently for each. */
object LaunchRefusal {
    enum class Kind { CANDIDATES, START, END, SETTINGS, RESUME }

    fun text(error: Throwable, kind: Kind): String {
        val failed = error as? CommandFailed ?: return error.userText
        // The Mac says how many: that says it all.
        failed.answer?.detail?.int("running")?.takeIf { failed.code == "limit" }?.let {
            return tr("denrei keeps %lld sessions at most. End one first.", it)
        }
        if (kind == Kind.RESUME) return resume(failed)
        if (failed.code == "not_launched" && kind == Kind.SETTINGS) {
            return tr("Only sessions started from the app have settings to change here.")
        }
        val base = when (failed.code) {
            "bad_setting" -> tr("The Mac didn't take these settings.")
            "busy" -> if (kind == Kind.SETTINGS) tr("The settings can't be changed right now.") else null
            "not_found" -> if (kind == Kind.START) {
                tr("That directory is no longer one this agent was used in. Pick another from the list.")
            } else {
                tr("The Mac doesn't know that agent.")
            }
            "bad_request" -> when (kind) {
                Kind.START -> tr("Worktree needs a directory in a Git repository.")
                Kind.CANDIDATES -> tr("The Mac's list of directories changed meanwhile. It is loaded again from the start.")
                Kind.END -> tr("The Mac couldn't read which session to end.")
                else -> null
            }
            "unsupported" -> tr("This Mac can't take images with a new session yet. Send them once it has started.")
            "stale" -> tr("The request took too long to reach the Mac. Try again.")
            "limit" -> tr("The list of sessions is full. End one first.")
            "not_launched" -> tr("Only sessions started from the app can be ended here. End this one at the Mac.")
            "no_session" -> tr("The Mac doesn't know that session or launch any more.")
            "not_allowed" -> tr("Launches can only be sent while connected to the Mac.")
            "bad_attachment" -> tr("The Mac couldn't use the images as uploaded. Try again to upload them anew.")
            "too_large" -> tr("The first prompt is too long to send. Shorten it and launch again.")
            else -> null
        } ?: return failed.said
        return failed.detail?.let { "$base\n($it)" } ?: base
    }

    private fun resume(failed: CommandFailed): String = when {
        failed.code == "unsupported" -> tr("Update denrei for Mac to resume conversations from this device.")
        // The Mac's own words say why.
        failed.answer != null && failed.code in setOf("busy", "not_found", "bad_request", "unavailable") -> failed.said
        failed.code == "busy" -> tr("This conversation is open on the Mac. Close it there to resume it here.")
        failed.code == "not_found" -> tr("The Mac no longer has this conversation.")
        else -> text(failed, Kind.START)
    }

    /** What to do about a failed launch, beside its reason, which are Claude Code's own words. */
    fun advice(agent: String, reason: MacText?): String? =
        if (agent == Agent.CLAUDE && reason?.english?.contains("workspace not trusted", ignoreCase = true) == true) {
            tr("On the Mac, open Claude Code in this folder once and accept the trust prompt. Then launch again from here.")
        } else {
            null
        }
}
