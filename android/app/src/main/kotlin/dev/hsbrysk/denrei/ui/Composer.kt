package dev.hsbrysk.denrei.ui

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowUpward
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.ErrorOutline
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material.icons.outlined.Info
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.fragment.app.FragmentActivity
import androidx.lifecycle.Lifecycle
import dev.hsbrysk.denrei.AppLock
import dev.hsbrysk.denrei.core.Dictation
import dev.hsbrysk.denrei.model.Agent
import dev.hsbrysk.denrei.model.AgentModel
import dev.hsbrysk.denrei.model.CommandFailed
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.ImageDraft
import dev.hsbrysk.denrei.model.LaunchSettings
import dev.hsbrysk.denrei.model.Modes
import dev.hsbrysk.denrei.model.NotUploaded
import dev.hsbrysk.denrei.model.Op
import dev.hsbrysk.denrei.model.PromptAttempt
import dev.hsbrysk.denrei.model.PromptCommand
import dev.hsbrysk.denrei.model.Section
import dev.hsbrysk.denrei.model.SessionModel
import dev.hsbrysk.denrei.model.SlashCommand
import dev.hsbrysk.denrei.model.SlashPalette
import dev.hsbrysk.denrei.model.Trouble
import dev.hsbrysk.denrei.model.Turn
import dev.hsbrysk.denrei.model.appending
import dev.hsbrysk.denrei.model.archived
import dev.hsbrysk.denrei.model.effortName
import dev.hsbrysk.denrei.model.elsewhere
import dev.hsbrysk.denrei.model.hasSettings
import dev.hsbrysk.denrei.model.main
import dev.hsbrysk.denrei.model.openAtMac
import dev.hsbrysk.denrei.model.section
import dev.hsbrysk.denrei.model.userText
import dev.hsbrysk.denrei.tr
import kotlinx.coroutines.launch

/** What the composer has, and how it sends it (docs/spec/07-ios-app.md#composer). */
class ComposerState(
    val host: HostConnection,
    val session: SessionModel,
    val voice: Dictation,
    private val activity: FragmentActivity,
    private val lock: AppLock,
) {
    var sending by mutableStateOf(false)
        private set
    private var told by mutableStateOf<String?>(null)

    /** The instruction whose answer [error] says didn't come: once the Mac is seen to have it, that is over. */
    private var lost by mutableStateOf<PromptAttempt?>(null)
    var error: String?
        get() = told.takeIf { lost?.let(session::awaits) != false }
        private set(value) {
            told = value
            lost = null
        }

    /** Why dictation wasn't sent by itself. */
    var note by mutableStateOf<String?>(null)
        private set

    /** The composer was empty as dictation started: only then may it be sent by itself. */
    private var emptyBefore = false

    /** The session is on screen. */
    var shown = false

    /** Runs a command the app or the Mac's denrei runs. */
    lateinit var perform: (SlashCommand, String) -> Unit

    val agent get() = session.summary.agent
    val online get() = host.online && session.summary.rc && session.summary.section != Section.ENDED
    private val text get() = session.draft.trim()
    val pristine get() = text.isEmpty() && session.images.isEmpty

    private val named get() = SlashPalette.named(session.draft, session.paletteCommands, agent)
    private val runsNow get() = named?.first?.runsNow == true

    /** What is sent waits: for the turn to end, or for the conversation to be closed at the Mac. */
    val queues get() = (session.summary.turn != Turn.IDLE || session.openAtMac) && !runsNow

    /** The name being typed after `/`, while the palette is open. */
    val query get() = if (session.summary.closed || sending) null else SlashPalette.query(session.draft, agent)

    /** What the command named takes, while nothing is written after it. */
    val hint: String?
        get() = named?.let { (command, args) -> command.hint?.takeIf { command.run != SlashCommand.Run.NONE && args.isEmpty() && it.isNotEmpty() } }

    /** What is written while another Codex has the conversation goes with a copy of it. */
    val canSend
        get() = online && !sending && !session.copy.starting && !pristine && session.images.sendable &&
            (session.elsewhere == null && !session.archived || runsNow)

    val placeholder: String
        get() = when {
            !host.online -> tr("Not Connected")
            session.summary.section == Section.ENDED -> tr("Ended")
            !online -> tr("Not Connected")
            session.elsewhere != null -> tr("Instruction for the copy")
            queues -> tr("Instruction to queue")
            else -> tr("Type an instruction")
        }

    fun choose(command: SlashCommand) {
        if (command.takesArguments) {
            session.draft = command.written(agent) + " "
        } else {
            session.draft = ""
            perform(command, "")
        }
    }

    /** Send Again on an instruction's row: only into an empty composer, so nothing written is lost. */
    fun resend() {
        val request = session.resendRequest ?: return
        if (!pristine || sending || !online) {
            session.resendRequest = null
            return
        }
        session.resending(request)
        session.draft = request.text
        submit()
    }

    fun dictating() {
        emptyBefore = pristine
        note = null
    }

    /** Dictated: into the composer, and sent at once when that is wanted and nothing else is in it. */
    fun take(said: String, send: Boolean) {
        val alone = emptyBefore && pristine
        session.draft = session.draft.appending(said)
        if (!send) return
        if (alone && inFront) submit() else note = tr("Not sent by itself: look it over, then Send.")
    }

    private val inFront get() = shown && !lock.locked && activity.lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED)

    /** Stops the dictation, and sends what was said with what was written. */
    fun sendDictation() {
        main.launch {
            val said = voice.stop() ?: return@launch
            if (said.isNotEmpty()) session.draft = session.draft.appending(said)
            submit()
        }
    }

    /** After a reply was read aloud: listens, and sends what is said once the speaker pauses. */
    fun listen(language: String) {
        if (!online || sending || voice.active || !pristine) return
        dictating()
        voice.start(language) { take(it, true) }
    }

    /** Sent again unchanged after an unknown outcome, it keeps its command, so the Mac runs it once. */
    fun submit() {
        if (!canSend) return
        val raw = session.draft
        val named = named
        if (named != null && named.first.runsNow) return perform(named.first, named.second)
        // One the agent runs is named in the instruction: the Mac checks it, and builds what the agent gets.
        val command = named?.takeIf { it.first.run == SlashCommand.Run.AGENT }?.let { PromptCommand(it.first.name, it.second) }
        val text = command?.text(agent) ?: text
        sending = true
        error = null
        note = null
        val before = session.unanswered
        main.launch {
            var attempt: PromptAttempt? = null
            var handed = false
            var fresh = true
            val images = session.images
            var uploaded: ImageDraft.Uploaded? = null
            try {
                val began = System.currentTimeMillis()
                uploaded = if (images.isEmpty) null else images.upload(host)
                val ids = uploaded?.ids.orEmpty()
                session.seenSince(before, text, ids, command)?.let { return@launch sent(it, raw, uploaded) }
                val now = session.attempt(text, ids, command).also { attempt = it }
                fresh = now.sentAt >= began
                host.send(Op.promptSend(session.id, text, ids, command), now.commandId, now.sentAt) {
                    handed = true
                    session.handedOver(now, raw)
                }
                session.settled(now)
                sent(now, raw, uploaded)
            } catch (e: CommandFailed) {
                // Answered: a new instruction from now on.
                attempt?.let {
                    session.settled(it)
                    session.refused(it)
                }
                error = if (e.code == "bad_attachment") {
                    // Used elsewhere, or expired.
                    session.images.forgetUploads()
                    tr("The Mac couldn't use the images as uploaded. Send again to upload them anew.")
                } else {
                    e.userText
                }
            } catch (_: NotUploaded) {
                // The image says which, and why.
                error = tr("An image couldn't be sent.")
            } catch (e: Trouble) {
                val tried = attempt
                if (tried != null && handed) {
                    if (session.unanswered(tried, raw, uploaded)) {
                        error = e.userText
                        lost = tried
                    } else {
                        sent(tried, raw, uploaded)
                    }
                } else {
                    if (tried != null && fresh) session.settled(tried)
                    error = e.userText
                }
            } finally {
                sending = false
            }
        }
    }

    /** The Mac has it. It may have dropped it meanwhile, which put its words back. */
    private fun sent(attempt: PromptAttempt, raw: String, uploaded: ImageDraft.Uploaded?) {
        if (session.draft == raw && !session.wasDropped(attempt.commandId)) session.draft = ""
        if (uploaded != null && !session.hasImagesBack(attempt.commandId)) session.images.clear(uploaded)
    }
}

/** One box: the images, the field, and a row with +, the mode, the model, the mic and Send. */
@Composable
fun Composer(state: ComposerState, room: Dp, openSettings: () -> Unit, openModes: () -> Unit, stop: () -> Unit) {
    val (session, host, voice) = Triple(state.session, state.host, state.voice)
    val preferences = LocalShell.current.preferences
    val focus = remember { FocusRequester() }
    val focused = LocalFocusManager.current
    val query = state.query
    LaunchedEffect(query != null, host.online) {
        // Asked for as the palette opens, and again once the Mac's list is old.
        if (query != null && session.commandsStale) host.loadCommands(session)
    }
    LaunchedEffect(state.online) {
        if (state.online && session.hasSettings && state.agent !in host.models) host.loadModels(state.agent)
    }
    LaunchedEffect(session.resendRequest) { state.resend() }
    LaunchedEffect(voice.active) { if (voice.active) state.dictating() }
    LaunchedEffect(state.sending) { if (state.sending) focused.clearFocus() }

    if (query != null) {
        Palette(session, host, query, room) {
            state.choose(it)
            if (it.takesArguments) focus.requestFocus()
        }
    }
    Surface(
        Modifier.fillMaxWidth().padding(horizontal = sideMargin, vertical = 6.dp), RoundedCornerShape(24.dp),
        MaterialTheme.colorScheme.surfaceContainerHigh,
    ) {
        Column(Modifier.tappable { if (!state.sending && !voice.active) focus.requestFocus() }.padding(start = 6.dp, end = 6.dp, top = 6.dp, bottom = 2.dp)) {
            val said = state.error ?: voice.error
            if (said != null) {
                Message(said, true)
            } else {
                state.note?.let { Message(it, false) }
            }
            Box(Modifier.padding(horizontal = 8.dp)) { ImageChips(session.images, state.sending) }
            state.hint?.let { Text(it, Modifier.padding(horizontal = 10.dp), MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodySmall.mono) }
            if (voice.active) {
                LiveDictation(voice, session.draft, Modifier.padding(horizontal = 10.dp, vertical = 8.dp))
            } else {
                Field(session.draft, { session.draft = it }, state.placeholder, !state.sending && !session.copy.starting, focus)
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                if (voice.active) {
                    IconButton({ voice.cancel() }) { Icon(Icons.Default.Close, tr("Discard dictation")) }
                    VoiceWave(voice, Modifier.weight(1f).padding(horizontal = 6.dp))
                } else {
                    val commands = {
                        session.draft = "/"
                        focus.requestFocus()
                        Unit
                    }
                    AddImages(session.images, !state.sending, if (state.pristine) commands else null)
                    val s = session.summary
                    if (session.hasSettings) {
                        if (Modes.offered(state.agent, host.modes[state.agent]).isNotEmpty()) {
                            ModeButton(state.agent, s.settings.mode ?: s.runs.mode, !s.restarting, openModes)
                        }
                        Box(Modifier.weight(1f)) { ModelChip(state, Modifier, openSettings) }
                    } else {
                        Spacer(Modifier.weight(1f))
                    }
                }
                MicButton(
                    voice, !state.sending, { state.take(it, preferences.sendAfterDictation) },
                ) { state.take(it, false) }
                Action(state, stop)
            }
        }
    }
}

@Composable
private fun Message(text: String, wrong: Boolean) = Row(Modifier.padding(horizontal = 8.dp, vertical = 4.dp), Arrangement.spacedBy(6.dp)) {
    val quiet = MaterialTheme.colorScheme.onSurfaceVariant
    Icon(if (wrong) Icons.Default.ErrorOutline else Icons.Outlined.Info, null, Modifier.size(16.dp), if (wrong) signals.bad else quiet)
    Text(text, color = quiet, style = MaterialTheme.typography.bodySmall)
}

/**
 * What is written elsewhere (a command chosen, words put back) puts the cursor at its end. The draft
 * is the session's own, so the field takes its text rather than a state that would have a copy.
 */
@Suppress("DEPRECATION")
@Composable
fun Field(text: String, onChange: (String) -> Unit, placeholder: String, enabled: Boolean, focus: FocusRequester) {
    var value by remember { mutableStateOf(TextFieldValue(text, TextRange(text.length))) }
    if (value.text != text) value = TextFieldValue(text, TextRange(text.length))
    val style = MaterialTheme.typography.bodyLarge
    BasicTextField(
        value,
        {
            value = it
            if (it.text != text) onChange(it.text)
        },
        Modifier.fillMaxWidth().focusRequester(focus).padding(horizontal = 10.dp, vertical = 8.dp), enabled,
        textStyle = style.copy(MaterialTheme.colorScheme.onSurface), maxLines = 8, cursorBrush = SolidColor(MaterialTheme.colorScheme.primary),
    ) { field ->
        Box {
            if (value.text.isEmpty()) Text(placeholder, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1, style = style)
            field()
        }
    }
}

/** Send; Stop while a turn runs and nothing is written; Add to Queue once something is. */
@Composable
private fun Action(state: ComposerState, stop: () -> Unit) {
    val session = state.session
    val voice = state.voice
    when {
        state.sending -> Box(Modifier.size(48.dp).semantics { contentDescription = tr("Sending") }, Alignment.Center) { Spinner(24.dp) }
        voice.active -> {
            val ready = state.online && voice.state == Dictation.State.LISTENING
            IconButton(state::sendDictation, enabled = ready) {
                Round(Icons.Default.ArrowUpward, tr("Stop dictation and send"), ready)
            }
        }
        state.online && state.pristine && session.stoppable -> IconButton(stop) { Round(Icons.Default.Stop, tr("Stop"), true) }
        state.online && state.pristine && session.summary.turn == Turn.STOPPING ->
            Box(Modifier.size(48.dp).semantics { contentDescription = tr("Stopping…") }, Alignment.Center) { Spinner(24.dp) }
        // A word, not a symbol: a plus would read as attaching.
        state.queues -> Button(state::submit, Modifier.heightIn(min = 40.dp), state.canSend) { Text(tr("Add to Queue"), maxLines = 1) }
        else -> IconButton(state::submit, enabled = state.canSend) { Round(Icons.Default.ArrowUpward, tr("Send"), state.canSend) }
    }
}

/** A launched session's model and effort: tapped, its settings open. */
@Composable
private fun ModelChip(state: ComposerState, modifier: Modifier, onClick: () -> Unit) {
    val s = state.session.summary
    val (name, effort) = modelLabel(s.settings, s.model, s.runs.effort, s.held == "mac", s.agent, state.host.models[s.agent].orEmpty())
    val spoken = tr("AI Model") + ", " + if (effort != null) tr("%@, effort %@", name, effort) else name
    Row(
        modifier.clickable(!s.restarting, onClick = onClick).heightIn(min = 44.dp).padding(horizontal = 6.dp)
            .semantics(true) { contentDescription = spoken },
        Arrangement.spacedBy(4.dp), Alignment.CenterVertically,
    ) {
        if (s.restarting) Spinner(14.dp)
        val style = MaterialTheme.typography.bodyMedium
        Text(name, Modifier.weight(1f, false), MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1, overflow = Ellipsis, style = style)
        effort?.let { Text(it, color = MaterialTheme.colorScheme.outline, maxLines = 1, style = style) }
        Icon(Icons.Default.KeyboardArrowDown, null, Modifier.size(16.dp), MaterialTheme.colorScheme.outline)
    }
}

/**
 * The model and its effort, for the chip: the one set, by its catalog name; or with none set, or
 * while the conversation is open at the Mac, which has settings of its own, the model it runs with
 * ([replying]). An alias set (`opus`) shows as the model it stands for. Codex with none set, on a Mac
 * that doesn't say, runs its catalog's default or first. The effort is the one set, the one it runs
 * with ([running]), or the model's default one when known.
 */
internal fun modelLabel(
    settings: LaunchSettings,
    replying: String?,
    running: String?,
    atMac: Boolean,
    agent: String,
    catalog: List<AgentModel>,
): Pair<String, String?> {
    val model = settings.model
    val entry = when {
        model != null -> catalog.find { it.model == model }
        agent == Agent.CODEX -> catalog.find { it.isDefault } ?: catalog.firstOrNull()
        else -> null
    }
    val alias = entry == null && model != null && replying?.contains(model) == true
    if (replying != null && (atMac || model == null || alias)) {
        // Its effort at the Mac isn't known.
        return AgentModel.nameOfReplying(replying, catalog) to (settings.effort ?: running)?.takeIf { !atMac }?.let(::effortName)
    }
    return (entry?.name ?: model ?: tr("Default")) to (settings.effort ?: running ?: entry?.defaultEffort)?.let(::effortName)
}
