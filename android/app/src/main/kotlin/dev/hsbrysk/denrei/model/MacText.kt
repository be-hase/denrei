package dev.hsbrysk.denrei.model

import dev.hsbrysk.denrei.tr
import java.util.Locale
import kotlinx.serialization.json.JsonObject

/**
 * What denrei on the Mac writes for the user: its English, and what that says by code, with its
 * values (docs/spec/05-protocol.md#text-codes). A code this version knows is shown in the app's
 * language; any other text as it came, like what an agent or a tool wrote.
 */
data class MacText(val english: String, val detail: JsonObject? = null) {
    val code: String? get() = detail?.str("code")

    /** In the app's language, if this version knows its code. */
    val localized: String? get() = detail?.let(::localize)

    val userText: String get() = localized ?: english

    companion object {
        /** The text in the field [key], with what the message's `detail` says of it. */
        fun of(o: JsonObject, key: String): MacText? = o.str(key)?.let { MacText(it, o.obj("detail")) }

        /** A diff, or in its place what [detail] says stands for one the Mac can't show. */
        fun diff(diff: String, detail: JsonObject?): String = MacText(diff, detail).userText
    }
}

/** What a code with values says. Null without the values it takes. */
private fun localize(d: JsonObject): String? {
    val code = d.str("code") ?: return null
    fixed[code]?.let { return tr(it) }
    // A reason inside: a text of its own, or a code.
    fun reason(): String? = d.str("reason") ?: d.obj("reason")?.let(::localize)
    fun say(key: String, vararg values: Any?): String? =
        if (null in values) null else tr(key, *values.filterNotNull().toTypedArray())
    return when (code) {
        "queued_behind" -> say("queued; will be delivered when the current turn ends (%lld in queue)", d.int("position"))
        "queue_full" -> say("%lld instructions are already waiting", d.int("waiting"))
        "queue_full_waking" -> say("%lld instructions are already waiting; resuming the Codex session to deliver them", d.int("waiting"))
        "background_done" -> say("A background task finished: %@", d.str("what"))
        "background_stopped_for_mac" -> say("The conversation was opened at the Mac, which stopped what ran in the background here: %@", d.str("what"))
        "background_stopped_by_restart" -> say("Denrei on the Mac restarted, which stopped what ran in the background: %@", d.str("what"))
        "launches_full" -> say("Denrei keeps %lld sessions at most; end one first", d.int("running"))
        "command_not_found" -> say("the %@ command wasn't found", d.str("agent")?.takeIf { it in Agent.all })
        "session_unsafe" -> say("the session %@", unsafeMode(d.str("mode")))
        "ended_from" -> say("ended from %@", d.str("device"))
        "launch_ended_from" -> say("the launch was ended from %@", d.str("device"))
        "rc_turned_off" -> say("rc was turned off (%@)", reason())
        "claude_stop_failed" -> say("claude stop: %@", reason())
        "app_server_failed" -> say("Codex's local app-server didn't start: %@", reason())
        "name_taken" -> say("a device named \"%@\" is already paired", d.str("name"))
        "unsafe_mode_off" -> say("The session %@, so rc was turned off.", unsafeMode(d.str("mode")))
        "launch_stopped" -> say("Denrei stopped %@ this launch started.", started(d.str("agent")))
        "launch_stop_failed" -> say("Denrei couldn't stop %@ this launch started (%@). End tries again; it can also be ended at the Mac.", started(d.str("agent")), reason())
        "claude_settings_kept" -> say("Claude Code couldn't restart with the new settings (%@). It keeps running with its previous settings.", reason())
        "let_go" -> say("Denrei let go of the conversation; you can continue it at the Mac")
        "released" -> say("Denrei let go of the conversation; continue it at the Mac with %@", d.str("hint"))
        "claude_too_old" -> say("Claude Code %@ is older than %@, the oldest Denrei runs; update Claude Code", d.str("version"), d.str("minimum"))
        "dir_changed" -> say("the conversation's directory isn't the one it ran in any more (%@); resume it from a new session", d.str("path"))
        "leftover_running" -> say("a Claude Code process Denrei ran before it restarted may still run this conversation (pid %@), and Denrei couldn't end it; end it at the Mac, then send again", d.str("pid"))
        "records_unreadable" -> say("Claude Code's session records couldn't be read, so it isn't known whether the conversation is open at the Mac")
        "claude_settings_refused" -> say("Claude Code didn't take the new settings (%@). It keeps running with its previous settings.", reason())
        "interrupt_failed" -> say("Claude Code didn't stop the turn (%@); it goes on", reason())
        "claude_not_started" -> say("Claude Code didn't start (%@); send the instruction again to try once more", reason())
        "claude_exited" -> say("Claude Code ended (%@). The next instruction starts it again.", reason())
        "claude_settings_stopped" -> say("Claude Code couldn't restart with the new settings (%@). The session was stopped and rc is off; continue it at the Mac with %@.", reason(), d.str("hint"))
        "codex_too_old" -> say("Codex %@ is older than %@, the oldest Denrei runs; update Codex", d.str("version"), d.str("minimum"))
        "codex_not_started" -> say("Denrei couldn't open the Codex thread (%@); send the instruction again to try once more", reason())
        "codex_exited" -> say("Denrei lost the Codex thread (%@). The next instruction opens it again.", reason())
        "codex_turn_refused" -> say("Codex didn't start the turn (%@)", reason())
        "codex_interrupt_failed" -> say("Codex didn't stop the turn (%@); it goes on", reason())
        "codex_unsure_work" -> say("Still running, and maybe started at the Mac, so Denrei left it: %@. End again to end it too.", d.str("what"))
        "codex_work_left" -> say("Codex stopped the turn, but Denrei couldn't end the command it was waiting for (%@). Background Tasks shows what still runs.", reason())
        "codex_unshown_request" -> say("Codex asked for something Denrei can't show (%@); answer it at the Mac", d.str("method"))
        "codex_unshown_declined" -> say("Codex asked for something Denrei can't show in full (%@), so Denrei declined it", d.str("method"))
        "codex_left_to_mac" -> say("Codex asked for something (%@) in a turn that may be the Mac's, so Denrei left it to the Mac; answer it there", d.str("method"))
        "codex_settings_kept" -> say("Codex couldn't switch to the new settings (%@). It runs with the settings it had.", reason())
        "claude_not_resumed" -> say("Denrei didn't resume Claude Code (%@). The next instruction tries again; it can also be continued at the Mac with %@.", reason(), d.str("hint"))
        "claude_resume_stopped" -> say("Claude Code couldn't be resumed (%@). The session was stopped and rc is off; continue it at the Mac with %@.", reason(), d.str("hint"))
        "wake_failed" -> say("Codex didn't resume this session (%@). Queued instructions stay queued; the next one tries again.", reason())
        "compacted" -> say("Compacted the conversation: %@ → %@ tokens.", d.int("before")?.let(::tokens), d.int("after")?.let(::tokens))
        "turns_left_out" -> say("Earlier turns at the Mac aren't shown here (%lld left out).", d.int("count"))
        "copied" -> say("This is a copy of “%@”. The original stays as it is.", d.str("title"))
        "continued_in_copy" -> say("it goes on in “%@”", d.str("title"))
        "command_failed" -> say("/%@ failed (%@).", d.str("name"), reason())
        "diff_too_large" -> say("%@: +%lld -%lld (diff too large to show)", d.str("path"), d.int("added"), d.int("removed"))
        "diff_unread" -> say("%@: changes a file (diff too large to show)", d.str("path"))
        "diff_unavailable" -> say("%@: (diff not available)", d.str("path"))
        "approval_at_pc" -> say("Approval needed at the Mac (%@): %@", unshown(d.str("why")), d.str("summary"))
        "approval_unshown" -> say("Denied a request devices can't show (%@): %@", unshown(d.str("why")), d.str("summary"))
        "approval_unshown_at_mac" ->
            say("A request devices can't show waits at the Mac (%@): %@", unshown(d.str("why")), d.str("summary"))
        else -> null
    }
}

private fun tokens(n: Int): String = if (n < 1000) "$n" else String.format(Locale.ROOT, "%.1fk", n / 1000.0)

private fun started(agent: String?): String? = when (agent) {
    Agent.CLAUDE -> tr("the Claude session")
    Agent.CODEX -> tr("the Codex turn")
    else -> null
}

/** Why a session isn't safe to control from a device: what follows "The session". */
private fun unsafeMode(mode: String?): String? = when (mode) {
    "switched_to_bypass" -> tr("switched to bypassPermissions")
    "switched_to_never_ask" -> tr("switched to never asking for approval")
    "unverifiable" -> tr("can no longer be verified to run in a sandbox")
    "danger_full_access" -> tr("runs without a sandbox (danger-full-access)")
    "profile_disabled" -> tr("runs with its permission profile disabled")
    "unrestricted_files" -> tr("has unrestricted file-system access")
    "writes_anywhere" -> tr("can write anywhere on the disk")
    "unclassified_rule" -> tr("has a writable file-system rule Denrei can't classify")
    else -> null
}

/** Why devices can't show a request. */
private fun unshown(why: String?): String? = when (why) {
    "too_many_waiting" -> tr("too many requests waiting on devices")
    "too_large" -> tr("too large to show on a device")
    else -> null
}

/** The codes that take no values, with their English, which is the key of their text. */
internal val fixed: Map<String, String> = mapOf(
    "nothing_running" to "nothing is running",
    "already_stopping" to "already stopping",
    "stop_after_approval" to "an approval is waiting at the PC; the turn stops after it is answered",
    "stopping" to "stopping",
    "rc_off" to "rc off",
    "allowed_once" to "no session-wide rule is available for this request; allowed once",
    "cancelled" to "cancelled",
    "ended" to "ended",
    "already_ended" to "already ended",
    "starting" to "starting",
    "discarded" to "discarded",
    "delivering" to "delivering",
    "queued_waking" to "queued; resuming the Codex session to deliver it",
    "queued_starting" to "queued; starting Claude Code to deliver it",
    "queued_opening" to "queued; opening the Codex thread to deliver it",
    "busy_releasing" to "Denrei lets go of this conversation when its turn ends; send it again once the conversation is free",
    "open_at_mac" to "the conversation is open at the Mac; close it there, then send again",
    "conversation_cleared" to "the conversation was cleared, and goes on as a new session",
    "ran_in_background" to "it ran as a background session, which Denrei doesn't drive; resume the conversation to go on",
    "ran_with_exec" to "it ran with codex exec, which Denrei doesn't drive; resume the conversation to go on",
    "started_at_mac" to "it was started at the Mac, where Denrei doesn't drive it; close it there if it is still open, then resume the conversation to go on",
    "ended_at_mac" to "ended at the Mac with denrei end",
    "codex_open_in_app" to "the conversation is open in another app at the Mac; quit that app there, or continue in a copy",
    "codex_archived" to "the conversation is archived in Codex; unarchive it at the Mac first",
    "codex_not_unarchived" to "Codex couldn't unarchive the conversation; try it at the Mac",
    "copy_nothing_yet" to "the conversation is still in its first turn, so there is nothing to copy yet; try again once that is done",
    "copied_before_turn" to "A turn is still running in the original. This copy goes on from before it.",
    "codex_no_answer" to "Codex didn't answer",
    "codex_connection_lost" to "the connection to Codex's app-server was lost",
    "codex_still_runs" to "Codex still runs what the session started",
    "session_ending" to "Denrei is ending this session",
    "codex_unsure_turn" to "A turn runs in this conversation that may have been started at the Mac, so Denrei left it. End again to end it too.",
    "task_unknown" to "the Mac doesn't know this task any more",
    "task_over" to "it had already ended",
    "task_runs_on" to "it hasn't stopped yet; try again in a moment",
    "task_of_mac" to "it was started at the Mac, or may have been",
    "task_unread" to "its output can't be read now",
    "schedule_gone" to "it isn't scheduled any more",
    "not_queued" to "this instruction isn't waiting any more",
    "schedule_cancelling" to "cancelling it",
    "schedule_not_cancelled" to "Claude Code didn't cancel what it scheduled",
    "schedule_after_turn" to "it is cancelled when this turn ends",
    "codex_left_at_mac" to "What was started at the Mac in this conversation goes on there.",
    "queued_not_waiting" to "queued, but the agent is not waiting for remote instructions; it will be delivered when its next turn ends",
    "restarting" to "restarting",
    "next_turn" to "applies from the next turn",
    "unchanged" to "unchanged",
    "closed" to "closed",
    "already_closed" to "already closed",
    "command_running" to "running; what it says follows in the session",
    "side_asking" to "asking beside the conversation",
    "compacting" to "compacting",
    "queued_restarting" to "queued; it will be delivered once the session has restarted",
    "queued_compacting" to "queued; it will be delivered once the conversation is compacted",
    "queued_at_mac" to "queued; it will be delivered once the conversation is closed at the Mac",
    "queued_for_claude_app" to "queued; it will be delivered once the Claude app at the Mac is done",
    "queued_resuming_claude" to "queued; resuming the Claude session to deliver it if it is idle",
    "bg_copied" to "claude --bg started a copy of the session instead of resuming it",
    "bg_resume_unnamed" to "claude --bg didn't name the session it resumed",
    "restart_timeout" to "the session didn't come back within 2 minutes",
    "session_moved" to "the session's directory changed",
    "bad_model" to "not a model name Denrei accepts",
    "bad_effort" to "not an effort level this agent takes",
    "bad_mode" to "not a permission mode Denrei offers",
    "codex_no_mode" to "Codex sessions have no permission mode here",
    "unsafe_mode_refused" to "Denrei doesn't run sessions that bypass permission prompts",
    "codex_no_default" to "Codex can't take a running session back to its default model, effort or permission mode; choose one",
    "busy_turn" to "a turn is running; change the settings when it is idle",
    "busy_delivery" to "an instruction is being delivered; try again in a moment",
    "busy_restart" to "the session is already changing its settings",
    "busy_wake" to "Codex is resuming this session; try again in a moment",
    "busy_stop" to "the session is being stopped",
    "busy_compacting" to "the session is being compacted; try again when it has finished",
    "busy_resuming" to "the session is being resumed; try again in a moment",
    "busy_running" to "a turn is running; try again when it is idle",
    "busy_background" to "a background task is running; try again when it has finished",
    "commands_unavailable" to "the agent's commands couldn't be read",
    "not_an_agent_command" to "the agent can't run this command from a device",
    "command_launched_only" to "only sessions launched from a device can run this command",
    "command_not_offered" to "this session doesn't offer this command",
    "command_needs_args" to "say what to ask after the command",
    "side_busy" to "an earlier side question is still being answered",
    "side_length" to "a side question has 1 to 8,000 characters",
    "side_not_limited" to "this Codex can't be kept to reading files in a side chat, so it wasn't asked",
    "bad_command_args" to "a command's arguments are at most 2,000 characters, without control characters",
    "settings_not_launched" to "only sessions launched from a device have settings to change",
    "old_exec_running" to "the exec from before the restart couldn't be ended",
    "bg_failed" to "claude --bg failed",
    "queue_failed" to "codex queue failed",
    "unknown_session" to "unknown session",
    "unknown_launch" to "unknown launch",
    "session_rc_off" to "this session is not connected (rc is off)",
    "unsynced" to "checking session state, try again in a moment",
    "waking" to "resuming the Codex session; try again in a moment",
    "resuming_claude" to "resuming the Claude session if it is idle; try again in a moment",
    "stale" to "this command was sent too long ago",
    "reconnected_since_sent" to "the session was reconnected after this command was sent",
    "reconnected_since_answered" to "the session was reconnected after the message you answered",
    "newer_turn" to "a newer turn started at the PC after the message you answered",
    "stopped_since_sent" to "the turn was stopped from this device after this was sent",
    "empty_instruction" to "the instruction is empty",
    "newer_approval" to "a newer approval request exists",
    "request_closed" to "this request is no longer open",
    "answer_at_pc" to "this request can now only be answered at the PC",
    "wait_ended" to "the wait for this request ended; answer it at the PC",
    "unsandboxed_now" to "the session now runs without a sandbox, so rc was turned off; answer it at the PC",
    "request_gone" to "the request is no longer waiting; answer it at the PC",
    "not_the_request" to "this request isn't the one you answered; look at it again",
    "file_changed" to "the file changed since this request was shown; answer it at the PC",
    "mode_not_allowed" to "this session's permission mode isn't allowed on this Mac any more (attach.allow_unsafe_modes is off); choose another in Settings, then send again",
    "releasing" to "Denrei is letting go of the conversation; continue it at the Mac once it says it has",
    "release_after_turn" to "Denrei lets go of the conversation when this turn ends; continue it at the Mac once it says it has",
    "unsafe_start" to "Claude Code ran in a permission mode Denrei doesn't allow (bypassPermissions), so Denrei ended it",
    "no_answer" to "Claude Code didn't answer",
    "file_changed_denied" to "the file changed since this request was shown, so it was denied",
    "wait_ended_denied" to "the wait for this request ended, so it was denied",
    "old_turn" to "the turn this stop was meant for has ended",
    "end_not_launched" to "only sessions launched from a device can be ended",
    "close_rc_on" to "the session is connected; turn it off first",
    "close_launch_active" to "it runs as launched from a device; end it instead",
    "close_busy" to "the session is being stopped; try again once it has stopped",
    "bad_cursor" to "not a cursor this command returned",
    "not_a_candidate" to "not a directory this agent was used in",
    "worktree_needs_git" to "a worktree needs a Git directory",
    "history_slow" to "reading the agent's history took too long",
    "history_unreadable" to "the agent's conversations couldn't be read",
    "resume_bad_id" to "not a conversation id",
    "resume_not_found" to "the agent has no such conversation",
    "resume_other_dir" to "the conversation ran in another directory, or its directory is gone",
    "resume_running" to "the conversation is open elsewhere; close it there first",
    "resume_recent" to "the conversation was written to in the last 2 minutes, so it may be open elsewhere; close it there, or try again later",
    "resume_no_worktree" to "a resumed conversation goes on where it ran; leave the worktree off",
    "device_uploads_full" to "too many images are waiting to be sent from this device",
    "host_images_full" to "the Mac keeps too many images; send more once older ones are gone",
    "session_images_full" to "this session keeps too many images; start a new one to send more",
    "too_many_images" to "at most 6 images go with an instruction",
    "image_twice" to "an image is named twice",
    "image_used" to "the image was sent already",
    "image_not_usable" to "an image isn't an upload of this device that it can send here",
    "image_too_large" to "an image is at most 10 MiB",
    "image_type" to "only JPEG and PNG images are taken",
    "unknown_attachment" to "unknown attachment",
    "upload_slow" to "the upload took too long; try again",
    "upload_writing" to "the upload is being written; try again",
    "images_busy" to "the Mac is busy with other images; try again",
    "db_unwritable" to "the Denrei daemon can't write its database",
    "db_unreadable" to "the Denrei daemon can't read its database",
    "daemon_stopping" to "the Denrei daemon is stopping",
    "command_unfinished" to "the Denrei daemon couldn't finish the command",
    "attachments_unwritable" to "the Denrei daemon can't store attachments",
    "upload_unwritten" to "the Denrei daemon couldn't write the upload",
    "upload_unread" to "the Denrei daemon couldn't read the upload",
    "result_too_large" to "the result is too large to send",
    "reconnected" to "the session was reconnected",
    "turn_stopped" to "the turn was stopped",
    "daemon_restarted" to "the Denrei daemon restarted",
    "not_continued" to "Codex ended the turn without going on with it (another hook may have stopped it); send it again if needed",
    "sender_revoked" to "the device that sent it was revoked",
    "may_not_have_arrived" to "this instruction may not have arrived; resend it if needed",
    "bound_elsewhere" to "bound to a session it didn't start",
    "not_confirmed" to "not confirmed in time",
    "launch_bypasses" to "the session bypasses permission prompts (bypassPermissions)",
    "launch_never_asks" to "the session never asks for approval; choose a permission mode to go on",
    "launch_sandbox_unverified" to "the session's sandbox can't be verified",
    "launch_approval_unknown" to "the session's approval policy isn't one Denrei knows; choose a permission mode to go on",
    "launch_writes_outside" to "the session's sandbox lets it write outside its directory; choose a permission mode to go on",
    "launch_profile_outside" to "your Codex permission profile lets a session write outside its directory, which Denrei doesn't run",
    "launch_permissions_unkept" to "the conversation was given permissions at the Mac that Denrei can't keep; choose your usual ones for it there",
    "compact_settings_changed" to "the thread's settings changed before /compact",
    "compact_settings_unverified" to "Codex didn't report the thread's settings before /compact",
    "codex_thread_never_ran" to "the Codex thread had no turn yet, and Codex can't open it again; launch a new session",
    "directory_moved" to "the directory changed before the agent started",
    "bg_start_unnamed" to "claude --bg didn't name the session it started",
    "exec_ended" to "codex exec ended",
    "exec_ended_early" to "codex exec ended before the launch was confirmed",
    "session_closed" to "its session was closed",
    "bad_pid" to "its process id isn't valid",
    "exec_replaced" to "its codex exec now runs another program",
    "exec_unrecognized" to "its codex exec couldn't be recognized",
    "no_process_list" to "processes couldn't be listed",
    "exec_orphans" to "what its codex exec started still runs without it",
    "exec_still_running" to "its codex exec didn't end",
    "turn_not_run" to "its turn didn't run",
    "wake_timeout" to "it didn't start a turn within 2 minutes",
    "wake_withdrawn" to "the wake was withdrawn",
    "thread_not_uuid" to "the thread id isn't a UUID",
    "restart_withdrawn" to "the restart was withdrawn",
    "session_not_uuid" to "the session id isn't a UUID",
    "claude_turn_running" to "a turn is running in it",
    "claude_open_at_mac" to "it is open in a terminal at the Mac",
    "claude_state_unknown" to "Denrei couldn't tell whether it is idle",
    "claude_may_be_asking" to "it may be waiting at the Mac for a permission or an answer",
    "pair_gone" to "denrei pair is no longer waiting",
    "pair_stopped" to "denrei pair was stopped",
    "pair_replaced" to "another pairing started meanwhile",
    "revoked_meanwhile" to "the device was revoked meanwhile",
    "bad_device_name" to "a device name has 1 to 64 characters and no control characters",
    "attachment_gone" to "an image of it is no longer kept",
    "upload_mismatch" to "the upload doesn't match its sha256; send it again",
    "not_an_image" to "not a JPEG or PNG image of the declared type, at most 8192 pixels a side and 256 MiB decoded",
    "turned_off_at_pc" to "turned off at the Mac",
    "turned_off_from_device" to "turned off from a device",
    "turned_off_daemon_off" to "turned off with denrei off",
    "launch_unconfirmed" to "the launch couldn't be confirmed",
    "session_ended" to "the session ended",
    "unsafe_mode" to "unsafe permission mode",
    "not_launch_session" to "not the session the launch started",
    "restart_failed" to "the restart with new settings failed",
    "resume_failed" to "the session couldn't be resumed",
    "it_failed" to "it failed",
    "claude_background_running" to "a background task it started is still running",
    "claude_stopped_elsewhere" to "it was stopped outside Denrei",
    "command_slow" to "it didn't finish in time",
    "nothing_said" to "it said nothing",
    "not_confirmed_at_mac" to "not confirmed at the Mac",
    "cancelled_on_device" to "cancelled on the device",
    "pairing_timed_out" to "the pairing timed out",
    "bad_confirmation" to "the device sent something other than its confirmation",
    "app_too_old" to "Denrei on this device is too old for this Mac; update it",
    "mac_too_old" to "Denrei for Mac on this Mac is too old for Denrei on this device; update Denrei for Mac",
    "unknown_command" to "Denrei for Mac on this Mac doesn't know this command; update Denrei for Mac",
    "stopped" to "Stopped.",
    "event_withheld" to "An event was withheld because masking changed its structure.",
    "claude_settings_changed" to "Claude Code restarted with the new settings.",
    "claude_settings_taken" to "Claude Code runs with the new settings.",
    "claude_settings_later" to "The new settings apply once the conversation goes on here.",
    "schedule_waits" to "Denrei on the Mac restarted. What is scheduled in this conversation runs again once you send something.",
    "opened_at_mac_waits" to "The conversation was opened at the Mac during a turn. To go on there, open it again once the turn has ended.",
    "taking_over" to "closing the session at the Mac to continue here",
    "take_over_when_idle" to "it continues here once the Mac is done",
    "take_over_too_late" to "it is being closed at the Mac already, to continue here",
    "taken_over" to "nothing at the Mac has this conversation open any more",
    "mac_working" to "the session at the Mac is working",
    "mac_changed" to "another session at the Mac has this conversation open now",
    "mac_not_closable" to "Denrei can't close this session at the Mac; close it there",
    "mac_suspended" to "the session at the Mac is suspended (Ctrl-Z); bring it back with fg and close it there",
    "mac_not_ended" to "the session at the Mac didn't close; close it there",
    "mac_reopened" to "It was opened at the Mac again.",
    "claude_app_answers" to "The Claude app at the Mac works in this conversation too. What you send waits until it is done.",
    "answered_twice" to "This conversation was answered here and at the Mac at the same time. Claude goes on from the answer that came last, and doesn't remember the other one.",
    "opened_at_mac" to "The conversation was opened at the Mac. Denrei lets go of it when this turn ends, and refuses instructions from devices until it is closed there.",
    "turn_interrupted" to "The turn was interrupted: the Denrei daemon restarted.",
    "codex_settings_changed" to "The new settings apply from Codex's next turn.",
    "compacted_plain" to "Compacted the conversation.",
    "earlier_turns_left_out" to "Earlier turns at the Mac aren't shown here.",
)
