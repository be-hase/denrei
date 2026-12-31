package dev.hsbrysk.denrei.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.Error
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import dev.hsbrysk.denrei.model.Pairing
import dev.hsbrysk.denrei.tr
import kotlinx.coroutines.delay

/** What is written in the pairing sheet. In memory only: the link pairs a device. */
class PairingWritten {
    var link by mutableStateOf("")
    var name by mutableStateOf<String?>(null)
}

/**
 * Pairing: scan (or paste) the Mac's link, compare the six words with it, then confirm them on both.
 * A link opened from outside the app is started only once the user says to.
 */
@Composable
fun PairSheet(written: PairingWritten, onDismiss: () -> Unit) {
    val shell = LocalShell.current
    val model = shell.model
    val name = written.name ?: shell.preferences.deviceName.ifEmpty { tr("My iPhone") }
    /** Opened from outside, until the user goes on with it or not. */
    var asked by remember { mutableStateOf<String?>(null) }
    var started by remember { mutableStateOf<Pair<String, Pairing>?>(null) }
    val pairing = started?.second
    val closed = remember { booleanArrayOf(false) }

    fun start(link: String) {
        shell.preferences.deviceName = name.trim()
        asked = null
        written.link = ""
        started = link to model.pair(link)
    }

    fun close() {
        closed[0] = true
        if (pairing?.busy == true) pairing.giveUp()
        onDismiss()
    }

    // One at a time: while a pairing is under way, a link that comes waits until it is over.
    LaunchedEffect(model.pendingLink, pairing?.busy) {
        val link = model.pendingLink
        if (link != null && pairing?.busy != true) {
            model.pendingLink = null
            started = null
            asked = link
        }
    }
    LaunchedEffect(pairing?.step) {
        if (pairing?.step is Pairing.Step.Done) {
            delay(1500)
            if (model.pendingLink == null) close()
        }
    }
    val left by rememberUpdatedState {
        // Not closed by the user, but by the lock: asked again after it.
        if (!closed[0]) {
            started?.takeIf { it.second.busy }?.let { (link, one) ->
                one.giveUp()
                if (one.step == Pairing.Step.Connecting && !one.spent && model.pendingLink == null) model.pendingLink = link
            }
            asked?.let { if (model.pendingLink == null) model.pendingLink = it }
        }
    }
    DisposableEffect(Unit) { onDispose { left() } }

    val busy = pairing?.busy == true || asked != null
    FullSheet(tr("Pair a Mac"), ::close, dismissable = !busy) { padding ->
        Column(
            Modifier.padding(padding).consumeWindowInsets(padding).imePadding().verticalScroll(rememberScrollState())
                .padding(bottom = 24.dp),
        ) {
            // From the first frame on: the scanner would ask for the camera.
            val link = asked ?: model.pendingLink?.takeIf { pairing?.busy != true }
            when {
                link != null -> {
                    Group { Text(tr("A pairing link was opened. Pair this device with the Mac that shows it?"), Modifier.padding(16.dp)) }
                    Footnote(tr("Continue only if you have just started pairing on your own Mac. Nothing is sent before you do."))
                    DeviceName(name) { written.name = it }
                    BigButton(tr("Continue")) { start(link) }
                }
                pairing == null -> Scan(written, name, ::start)
                else -> Progress(pairing, ::close) { started = null }
            }
        }
    }
}

@Composable
private fun DeviceName(name: String, onChange: (String) -> Unit) {
    SectionTitle(tr("Device name"))
    OutlinedTextField(
        name, onChange, Modifier.fillMaxWidth().padding(horizontal = 16.dp), label = { Text(tr("Name shown at the Mac")) },
        singleLine = true, keyboardOptions = KeyboardOptions(KeyboardCapitalization.Words),
    )
}

@Composable
private fun Scan(written: PairingWritten, name: String, start: (String) -> Unit) {
    val link = written.link
    DeviceName(name) { written.name = it }
    val camera = hasCamera()
    if (camera) {
        SectionTitle(tr("Scan the QR code from your Mac"))
        QrScanner(start)
        Footnote(tr("Choose Pair a New Device in the Denrei menu on your Mac, then scan its QR code."))
    }
    SectionTitle(tr("Or paste the link"))
    OutlinedTextField(
        link, { written.link = it }, Modifier.fillMaxWidth().padding(horizontal = 16.dp), placeholder = { Text("denrei://pair?…") },
        textStyle = MaterialTheme.typography.bodySmall.mono, maxLines = 5,
        keyboardOptions = KeyboardOptions(KeyboardCapitalization.None, autoCorrectEnabled = false, keyboardType = KeyboardType.Uri),
    )
    if (!camera) Footnote(tr("Choose Pair a New Device in the Denrei menu on your Mac, then copy the link below its QR code."))
    BigButton(tr("Pair"), link.isNotBlank()) { start(link) }
}

@Composable
private fun Progress(pairing: Pairing, close: () -> Unit, again: () -> Unit) {
    val model = LocalShell.current.model
    when (val step = pairing.step) {
        Pairing.Step.Connecting -> Waiting(tr("Connecting to the Mac…"))
        is Pairing.Step.Compare -> {
            Words(step)
            if (model.namesake(pairing.host, step.mac) != null) {
                Group {
                    Labeled(
                        Icons.Default.Warning,
                        tr("A Mac named %@ is already paired. Unless you have just started pairing on another Mac of that name, tap Cancel.", step.mac),
                        Modifier.padding(16.dp), signals.bad,
                    )
                }
            }
            if (step.matched) {
                Waiting(tr("Waiting for the Mac…"))
            } else {
                BigButton(tr("Words match"), onClick = pairing::wordsMatch)
            }
            TextButton(close, Modifier.fillMaxWidth().padding(horizontal = 16.dp)) { Text(tr("Cancel")) }
        }
        is Pairing.Step.Done -> {
            Labeled(Icons.Default.CheckCircle, tr("Paired with %@", model.host(pairing.host)?.name ?: step.mac), Modifier.padding(16.dp), signals.good)
            BigButton(tr("Done"), onClick = close)
        }
        is Pairing.Step.Failed -> {
            Labeled(Icons.Default.Error, step.why, Modifier.padding(16.dp), signals.bad)
            BigButton(tr("Try again"), onClick = again)
        }
    }
}

@Composable
private fun Waiting(text: String) = Row(Modifier.padding(16.dp), Arrangement.spacedBy(12.dp), Alignment.CenterVertically) {
    Spinner()
    Text(text)
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun Words(step: Pairing.Step.Compare) {
    SectionTitle(tr("Check the words of %@", step.mac))
    Group {
        FlowRow(
            Modifier.fillMaxWidth().padding(16.dp).clearAndSetSemantics {
                contentDescription = step.words.withIndex().joinToString(", ") { (i, word) -> "${i + 1} $word" }
            },
            Arrangement.spacedBy(20.dp), Arrangement.spacedBy(12.dp), maxItemsInEachRow = 3,
        ) {
            // Numbered, as the Mac numbers them.
            step.words.forEachIndexed { i, word ->
                Row(Modifier.widthIn(min = 96.dp), Arrangement.spacedBy(6.dp), Alignment.Bottom) {
                    Quiet("${i + 1}")
                    Text(word, fontWeight = FontWeight.Bold, style = MaterialTheme.typography.titleMedium.mono)
                }
            }
        }
    }
    Footnote(
        if (step.matched) {
            tr("Confirm the same words on %@ too.", step.mac)
        } else {
            tr("%@ shows six words. If they are the same, tap Words match, and confirm them on the Mac too. If not, tap Cancel: someone else may be pairing.", step.mac)
        },
    )
}
