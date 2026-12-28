package dev.hsbrysk.denrei.ui

import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.tween
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowUpward
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.Edit
import androidx.compose.material.icons.filled.ErrorOutline
import androidx.compose.material.icons.filled.Forum
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import dev.hsbrysk.denrei.core.Dictation
import dev.hsbrysk.denrei.model.Agent
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.Section
import dev.hsbrysk.denrei.model.SessionModel
import dev.hsbrysk.denrei.model.SideChat
import dev.hsbrysk.denrei.model.Trouble
import dev.hsbrysk.denrei.model.appending
import dev.hsbrysk.denrei.model.main
import dev.hsbrysk.denrei.model.userText
import dev.hsbrysk.denrei.tr
import kotlinx.coroutines.launch

/** Questions beside the session's conversation, which never sees them (docs/spec/07-ios-app.md#side-chat). */
@Composable
fun SideChatSheet(host: HostConnection, session: SessionModel, vocabulary: List<String>, onDismiss: () -> Unit) {
    val side = session.side
    val voice = rememberDictation { side.draft = side.draft.appending(it) }
    val focus = remember { FocusRequester() }
    var error by remember { mutableStateOf<String?>(null) }
    val online = host.online && session.section != Section.ENDED
    LaunchedEffect(vocabulary) { voice.vocabulary = vocabulary }
    DisposableEffect(side) {
        side.shown = true
        onDispose { side.shown = false }
    }

    fun ask(question: String) {
        side.draft = ""
        host.ask(question, session)
    }

    fun tried(what: suspend () -> Unit) {
        main.launch {
            try {
                what()
            } catch (e: Trouble) {
                error = e.userText
            }
        }
    }
    FullSheet(
        tr("Side Chat"), onDismiss,
        actions = {
            IconButton({
                tried {
                    host.clearSideChat(session)
                    focus.requestFocus()
                }
            }, enabled = side.exchanges.isNotEmpty() && side.clearing == null && host.online) {
                Icon(Icons.Default.Edit, tr("New Side Chat"))
            }
        },
    ) { padding ->
        Column(Modifier.fillMaxSize().padding(top = padding.calculateTopPadding()).navigationBarsPadding().imePadding()) {
            // Always in sight, however far the chat goes.
            Quiet(tr("The main conversation doesn't see this."), Modifier.padding(horizontal = sideMargin, vertical = 4.dp))
            val exchanges = side.exchanges
            if (exchanges.isEmpty()) {
                Empty(
                    Icons.Default.Forum, tr("Ask beside the conversation"),
                    if (session.summary.agent == Agent.CODEX) {
                        tr("Codex answers from the conversation so far, also while it works. It can read files, but changes nothing.")
                    } else {
                        tr("Claude answers from the conversation so far, also while it works. It uses no tools.")
                    },
                )
                Spacer(Modifier.weight(1f))
                LaunchedEffect(Unit) { focus.requestFocus() }
            } else {
                val state = rememberLazyListState()
                rememberFollower(state, listOf(exchanges.last(), side.asked), side.asked)
                LazyColumn(Modifier.weight(1f).fillMaxWidth().padding(horizontal = sideMargin), state, reverseLayout = true, verticalArrangement = Arrangement.spacedBy(blockSpace, Alignment.Bottom)) {
                    itemsIndexed(exchanges.asReversed(), { _, it -> it.id }) { _, exchange ->
                        Exchange(
                            exchange, online && side.asking == null,
                            {
                                side.remove(exchange.id)
                                host.ask(exchange.question, session)
                            },
                            {
                                // For the conversation to know it.
                                session.draft = listOf(session.draft.trim(), SideChat.quote(it)).filter(String::isNotEmpty).joinToString("\n\n")
                                onDismiss()
                            },
                        )
                    }
                }
            }
            SideComposer(session, online, voice, focus, ::ask) { tried { host.stopAsking(session) } }
        }
    }
    error?.let { Told(tr("Couldn't do that"), it) { error = null } }
}

@Composable
private fun Exchange(exchange: SideChat.Exchange, canAsk: Boolean, again: () -> Unit, quote: (String) -> Unit) =
    Column(Modifier.fillMaxWidth(), Arrangement.spacedBy(10.dp)) {
        val context = LocalContext.current
        Surface(Modifier.align(Alignment.End).padding(start = 40.dp), RoundedCornerShape(16.dp), signals.bubble) {
            SelectionContainer { Text(exchange.question, Modifier.padding(horizontal = 12.dp, vertical = 9.dp)) }
        }
        when (val state = exchange.state) {
            SideChat.State.Sending, is SideChat.State.Asking -> {
                val text = (state as? SideChat.State.Asking)?.text
                if (text != null) Markdown(text)
                Row(Modifier, Arrangement.spacedBy(8.dp), Alignment.CenterVertically) {
                    Spinner()
                    if (text == null) Quiet(tr("Thinking…"))
                }
            }
            is SideChat.State.Answered -> {
                Markdown(state.markdown)
                Row(verticalAlignment = Alignment.CenterVertically) {
                    IconButton({ context.copyText(state.markdown) }) {
                        Icon(Icons.Default.ContentCopy, tr("Copy"), Modifier.size(18.dp), MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                    SmallButton(tr("Quote in Conversation")) { quote(state.markdown) }
                }
            }
            is SideChat.State.Failed -> {
                Labeled(
                    Icons.Default.ErrorOutline, tr("Not answered: %@", state.why), color = MaterialTheme.colorScheme.onSurfaceVariant, tint = signals.bad,
                )
                SmallButton(tr("Ask Again"), canAsk, onClick = again)
            }
            SideChat.State.Stopped -> {
                Quiet(tr("Stopped"))
                SmallButton(tr("Ask Again"), canAsk, onClick = again)
            }
        }
    }

/** As the Mac takes them. */
private const val LONGEST = 8000

@Composable
private fun SideComposer(
    session: SessionModel,
    online: Boolean,
    voice: Dictation,
    focus: FocusRequester,
    ask: (String) -> Unit,
    stop: () -> Unit,
) = Surface(Modifier.fillMaxWidth().padding(horizontal = sideMargin, vertical = 12.dp), RoundedCornerShape(24.dp), MaterialTheme.colorScheme.surfaceContainerHigh) {
    val side = session.side
    val long = side.draft.trim().length > LONGEST
    val waits = side.asking != null
    fun send() {
        val text = side.draft.trim()
        if (online && side.asking == null && text.isNotEmpty() && text.length <= LONGEST) ask(text)
    }
    val source = remember { MutableInteractionSource() }
    // As the session's composer: until the field is tapped, with nothing in it or to say.
    val oneLine = !source.writes() && !voice.active && voice.error == null && side.draft.isEmpty()
    Column(Modifier.animateContentSize(tween(150)).padding(horizontal = 6.dp, vertical = if (oneLine) 0.dp else 4.dp)) {
        (voice.error ?: if (long) tr("Too long to send.") else null)?.let {
            Text(it, Modifier.padding(horizontal = 10.dp), signals.bad, style = MaterialTheme.typography.bodySmall)
        }
        ComposerRows(oneLine) {
            if (voice.active) {
                LiveDictation(voice, side.draft, Modifier.part(Part.FIELD).padding(horizontal = 10.dp, vertical = 8.dp))
                IconButton({ voice.cancel() }, Modifier.part(Part.LEAD)) { Icon(Icons.Default.Close, tr("Discard dictation")) }
                VoiceWave(voice, Modifier.part(Part.MIDDLE).padding(horizontal = 6.dp))
            } else {
                val hint = if (session.section == Section.ENDED) tr("Ended") else if (online) tr("Ask a side question") else tr("Not Connected")
                Box(Modifier.part(Part.FIELD)) { Field(side.draft, { side.draft = it }, hint, true, focus, source) }
            }
            Box(Modifier.part(Part.MIC)) { MicButton(voice) { side.draft = side.draft.appending(it) } }
            when {
                voice.active -> {
                    val ready = online && !waits && voice.state == Dictation.State.LISTENING
                    IconButton({
                        main.launch {
                            val said = voice.stop() ?: return@launch
                            if (said.isNotEmpty()) side.draft = side.draft.appending(said)
                            send()
                        }
                    }, Modifier.part(Part.ACTION), ready) { Round(Icons.Default.ArrowUpward, tr("Stop dictation and send"), ready) }
                }
                waits -> IconButton(stop, Modifier.part(Part.ACTION), online) { Round(Icons.Default.Stop, tr("Stop"), online) }
                !oneLine -> {
                    val ready = online && side.draft.isNotBlank() && !long
                    IconButton(::send, Modifier.part(Part.ACTION), ready) { Round(Icons.Default.ArrowUpward, tr("Send"), ready) }
                }
            }
        }
    }
}
