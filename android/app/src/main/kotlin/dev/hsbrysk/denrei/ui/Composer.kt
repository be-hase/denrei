package dev.hsbrysk.denrei.ui

import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.tween
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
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
import androidx.compose.material3.TextButton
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
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.LocalContext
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
import dev.hsbrysk.denrei.model.Composing
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.Modes
import dev.hsbrysk.denrei.model.SessionModel
import dev.hsbrysk.denrei.model.SlashCommand
import dev.hsbrysk.denrei.model.Turn
import dev.hsbrysk.denrei.model.main
import dev.hsbrysk.denrei.model.modelLabel
import dev.hsbrysk.denrei.tr
import kotlinx.coroutines.launch

/** The composer on screen: what sends itself, or is said, goes by whether the app is in front. */
class ComposerState(
    host: HostConnection,
    session: SessionModel,
    val voice: Dictation,
    private val activity: FragmentActivity,
    private val lock: AppLock,
) : Composing(host, session) {
    /** The session is on screen. */
    var shown = false
    val agent get() = session.summary.agent

    /** What the command named takes, while nothing is written after it. */
    val hint get() = session.typed?.hint

    fun choose(command: SlashCommand) {
        if (command.takesArguments) {
            session.draft = command.written + " "
        } else {
            session.draft = ""
            perform(command, "")
        }
    }

    /** Dictated: into the composer, and sent at once when that is wanted and nothing else is in it. */
    fun take(said: String, send: Boolean) = dictated(said, send, inFront)

    private val inFront get() = shown && !lock.locked && activity.lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED)

    /** Stops the dictation, and sends what was said with what was written. */
    fun sendDictation() {
        main.launch {
            val said = voice.stop() ?: return@launch
            if (said.isNotEmpty()) take(said, false)
            submit()
        }
    }

    /** After a reply was read aloud: listens, and sends what is said once the speaker pauses. */
    fun listen(language: String) {
        if (!online || sending || voice.active || !pristine) return
        dictationBegan()
        voice.start(language) { take(it, true) }
    }
}

/**
 * One box: one line with +, the field and the mic until the field is tapped; then the images, the field,
 * and a row with +, the mode, the model, the mic and Send.
 */
@Composable
fun Composer(state: ComposerState, room: Dp, openSettings: () -> Unit, openModes: () -> Unit, stop: () -> Unit) {
    val (session, host, voice) = Triple(state.session, state.host, state.voice)
    val preferences = LocalShell.current.preferences
    val focus = remember { FocusRequester() }
    val focused = LocalFocusManager.current
    val query = state.query
    LaunchedEffect(query != null, host.online) {
        // Asked for as the palette opens, and again once the Mac's list is old. The answer is waited for
        // also when the palette closes meanwhile.
        if (query != null) main.launch { host.loadCommands(session, old = true) }
    }
    LaunchedEffect(state.online) {
        if (state.online && session.may.settings && state.agent !in host.models) host.loadModels(state.agent)
    }
    LaunchedEffect(session.resendRequest) { state.resend() }
    LaunchedEffect(voice.active) { if (voice.active) state.dictationBegan() }
    LaunchedEffect(state.sending) { if (state.sending) focused.clearFocus() }

    if (query != null) {
        Palette(session, host, query, room) {
            state.choose(it)
            if (it.takesArguments) focus.requestFocus()
        }
    }
    val source = remember { MutableInteractionSource() }
    val writes = source.writes()
    val said = state.error ?: voice.error
    // Until the field is tapped, with nothing in it or to say: the conversation has the room.
    val oneLine = !writes && !state.sending && !voice.active && said == null && state.note == null && session.draft.isEmpty() &&
        session.images.isEmpty
    Surface(
        Modifier.fillMaxWidth().padding(horizontal = sideMargin, vertical = 6.dp), RoundedCornerShape(24.dp),
        MaterialTheme.colorScheme.surfaceContainerHigh,
    ) {
        Column(
            Modifier.tappable { if (!state.sending && !voice.active) focus.requestFocus() }.animateContentSize(tween(150))
                .padding(start = 6.dp, end = 6.dp, top = if (oneLine) 0.dp else 6.dp, bottom = if (oneLine) 0.dp else 2.dp),
        ) {
            if (said != null) {
                Message(said, true)
            } else {
                state.note?.let { Message(it, false) }
            }
            Box(Modifier.padding(horizontal = 8.dp)) { ImageChips(session.images, host, state.sending) }
            state.hint?.let { Text(it, Modifier.padding(horizontal = 10.dp), MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodySmall.mono) }
            ComposerRows(oneLine) {
                if (voice.active) {
                    LiveDictation(voice, session.draft, Modifier.part(Part.FIELD).padding(horizontal = 10.dp, vertical = 8.dp))
                } else {
                    Box(Modifier.part(Part.FIELD)) {
                        Field(session.draft, { session.draft = it }, state.placeholder, !state.sending && !session.copy.starting, focus, source)
                    }
                }
                if (voice.active) {
                    IconButton({ voice.cancel() }, Modifier.part(Part.LEAD)) { Icon(Icons.Default.Close, tr("Discard dictation")) }
                    VoiceWave(voice, Modifier.part(Part.MIDDLE).padding(horizontal = 6.dp))
                } else {
                    val commands = {
                        session.draft = "/"
                        focus.requestFocus()
                        Unit
                    }
                    Box(Modifier.part(Part.LEAD)) { AddImages(session.images, host.videoBytes, !state.sending, if (state.pristine) commands else null) }
                    if (!oneLine && session.may.settings) {
                        Row(Modifier.part(Part.MIDDLE), verticalAlignment = Alignment.CenterVertically) {
                            val s = session.summary
                            val listed = host.modes[state.agent]
                            if (remember(state.agent, listed) { Modes.offered(state.agent, listed) }.any { it.id != null }) {
                                ModeButton(state.agent, s.settings.mode ?: session.runs.mode, !s.restarting, openModes)
                            }
                            Box(Modifier.weight(1f)) { ModelChip(state, Modifier, openSettings) }
                        }
                    }
                }
                Box(Modifier.part(Part.MIC)) {
                    MicButton(
                        voice, !state.sending, { state.take(it, preferences.sendAfterDictation) },
                    ) { state.take(it, false) }
                }
                // In one line there is nothing to send: only a turn to stop.
                if (!oneLine || state.online && (session.stoppable || session.summary.turn == Turn.STOPPING)) {
                    Box(Modifier.part(Part.ACTION)) { Action(state, stop) }
                }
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
 * What is written elsewhere (a command chosen, words put back) puts the cursor at its end, and what
 * comes above the text leaves it where it is in that. The draft
 * is the session's own, so the field takes its text rather than a state that would have a copy.
 */
@Suppress("DEPRECATION")
@Composable
fun Field(
    text: String,
    onChange: (String) -> Unit,
    placeholder: String,
    enabled: Boolean,
    focus: FocusRequester,
    source: MutableInteractionSource,
) {
    var value by remember { mutableStateOf(TextFieldValue(text, TextRange(text.length))) }
    if (value.text != text) {
        val above = text.length - value.text.length
        val at = value.selection
        value = TextFieldValue(text, if (text.endsWith("\n" + value.text)) TextRange(at.start + above, at.end + above) else TextRange(text.length))
    }
    val style = MaterialTheme.typography.bodyLarge
    BasicTextField(
        value,
        {
            value = it
            if (it.text != text) onChange(it.text)
        },
        Modifier.fillMaxWidth().focusRequester(focus).padding(horizontal = 10.dp, vertical = 8.dp), enabled,
        textStyle = style.copy(MaterialTheme.colorScheme.onSurface), maxLines = 8, cursorBrush = SolidColor(MaterialTheme.colorScheme.primary),
        interactionSource = source,
    ) { field ->
        Box {
            if (value.text.isEmpty()) Text(placeholder, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1, overflow = Ellipsis, style = style)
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
    val session = state.session
    val s = session.summary
    val catalog = state.host.models[s.agent].orEmpty()
    val (name, effort) = remember(s, session.replying, session.runs, catalog) {
        modelLabel(s.settings, session.replying, session.runs.effort, s.held == "mac", s.agent, catalog)
    }
    val spoken = tr("AI Model") + ", " + if (effort != null) tr("%@, effort %@", name, effort) else name
    Row(
        modifier.clickable(!s.restarting, onClick = onClick).heightIn(min = 44.dp).padding(horizontal = 6.dp)
            .semantics(true) { contentDescription = spoken },
        Arrangement.spacedBy(4.dp), Alignment.CenterVertically,
    ) {
        if (s.restarting) Spinner(14.dp)
        val style = MaterialTheme.typography.bodyMedium
        // The effort goes first when the row is narrow, then the name is shortened, and gone
        // where not even a few letters of it would show.
        Layout(
            {
                Text(name, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1, overflow = Ellipsis, style = style)
                effort?.let { Text(it, color = MaterialTheme.colorScheme.outline, maxLines = 1, style = style) }
            },
            Modifier.weight(1f, false),
        ) { texts, room ->
            val gap = 4.dp.roundToPx()
            val widths = texts.map { it.maxIntrinsicWidth(room.maxHeight) }
            val fitting = when {
                widths.sum() + gap * (texts.size - 1) <= room.maxWidth -> texts
                room.maxWidth < minOf(widths[0], 32.dp.roundToPx()) -> emptyList()
                else -> texts.take(1)
            }
            val shown = fitting.map { it.measure(room.copy(minWidth = 0, minHeight = 0)) }
            layout(shown.sumOf { it.width } + gap * (shown.size - 1).coerceAtLeast(0), shown.maxOfOrNull { it.height } ?: 0) {
                var x = 0
                for (text in shown) {
                    text.placeRelative(x, 0)
                    x += text.width + gap
                }
            }
        }
        Icon(Icons.Default.KeyboardArrowDown, null, Modifier.size(16.dp), MaterialTheme.colorScheme.outline)
    }
}

/** What an ended session's composer still has, while Resume is in its place. */
@Composable
fun Unsent(session: SessionModel, host: HostConnection) {
    val context = LocalContext.current
    Surface(
        Modifier.fillMaxWidth().padding(horizontal = 16.dp), RoundedCornerShape(20.dp), MaterialTheme.colorScheme.surfaceContainerHigh,
    ) {
        Column(Modifier.padding(start = 16.dp, end = 4.dp, bottom = 12.dp)) {
            Row(Modifier.heightIn(min = 48.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(
                    tr("Unsent Instruction"), Modifier.weight(1f), MaterialTheme.colorScheme.onSurfaceVariant,
                    style = MaterialTheme.typography.labelLarge,
                )
                if (session.draft.isNotEmpty()) TextButton({ context.copyText(session.draft) }) { Text(tr("Copy")) }
            }
            ImageChips(session.images, host, true)
            if (session.draft.isNotEmpty()) Text(session.draft, Modifier.padding(end = 12.dp), maxLines = 4, overflow = Ellipsis)
            Text(
                tr("Resume to edit and send it."), Modifier.padding(top = 4.dp), MaterialTheme.colorScheme.onSurfaceVariant,
                style = MaterialTheme.typography.bodySmall,
            )
        }
    }
}
