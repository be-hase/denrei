package dev.hsbrysk.denrei.ui

import android.Manifest
import android.content.pm.PackageManager
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.waitForUpOrCancellation
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Mic
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.runtime.getValue
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleEventEffect
import androidx.lifecycle.Lifecycle
import dev.hsbrysk.denrei.core.Dictation
import dev.hsbrysk.denrei.model.main
import dev.hsbrysk.denrei.tr
import kotlinx.coroutines.launch

/** A dictation for this screen: it ends with it, and what was heard goes to [keep]. */
@Composable
fun rememberDictation(keep: (String) -> Unit): Dictation {
    val context = LocalContext.current.applicationContext
    val voice = remember { Dictation(context) }
    val kept by rememberUpdatedState(keep)
    LaunchedEffect(voice.leftover) { voice.takeLeftover()?.let(kept) }
    LifecycleEventEffect(Lifecycle.Event.ON_STOP) { voice.interrupt() }
    DisposableEffect(voice) {
        onDispose {
            voice.interrupt()
            voice.takeLeftover()?.let(kept)
        }
    }
    return voice
}

/**
 * The mic: tapped, it listens until it is tapped again; held, until it is let go. [released] gets
 * what was said while it was held, and [said] what was said otherwise.
 */
@Composable
fun MicButton(voice: Dictation, enabled: Boolean = true, released: ((String) -> Unit)? = null, said: (String) -> Unit) {
    val context = LocalContext.current
    if (!remember { Dictation.available(context) }) return
    val preferences = LocalShell.current.preferences
    val permission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {
        // Refused: starting says so. Allowed by a tap that is long over, it isn't started unseen.
        if (!it) voice.start(preferences.voiceLanguage)
    }
    val onSaid by rememberUpdatedState(said)
    val onReleased by rememberUpdatedState(released ?: said)

    fun start(): Boolean {
        if (context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
            voice.start(preferences.voiceLanguage)
            return true
        }
        permission.launch(Manifest.permission.RECORD_AUDIO)
        return false
    }

    fun stop(held: Boolean) {
        main.launch {
            val text = voice.stop()
            if (!text.isNullOrEmpty()) (if (held) onReleased else onSaid)(text)
        }
    }
    val name = if (voice.active) tr("Stop dictation") else tr("Dictate")
    Box(
        Modifier.size(44.dp).clearAndSetSemantics {
            contentDescription = name
            role = Role.Button
            onClick {
                if (voice.active) stop(false) else start()
                true
            }
        }.then(
            if (!enabled) Modifier else Modifier.pointerInput(voice) {
                awaitEachGesture {
                    val down = awaitFirstDown()
                    down.consume()
                    val began = !voice.active && start()
                    if (!began && !voice.active) return@awaitEachGesture
                    val up = waitForUpOrCancellation()
                    // Moved off the mic, it wasn't let go of on purpose: the words stay to be looked over.
                    if (up == null) return@awaitEachGesture stop(false)
                    // A tap that started it leaves it listening.
                    if (!began || up.uptimeMillis - down.uptimeMillis >= 500) stop(began)
                }
            },
        ),
        Alignment.Center,
    ) {
        if (voice.active) {
            Round(Icons.Default.Stop, null, filled = false)
        } else {
            Icon(Icons.Default.Mic, null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
        }
    }
}

/** The voice as it is heard: a bar for each moment, moving left. */
@Composable
fun VoiceWave(voice: Dictation, modifier: Modifier = Modifier) {
    val color = MaterialTheme.colorScheme.primary
    val quiet = MaterialTheme.colorScheme.outlineVariant
    val levels = voice.levels
    Canvas(modifier.height(24.dp)) {
        val step = 6.dp.toPx()
        val wide = 3.dp.toPx()
        for (n in levels.indices) {
            val x = size.width - wide - (levels.lastIndex - n) * step
            if (x < 0) continue
            val high = maxOf(wide, levels[n] * size.height)
            drawRoundRect(
                if (levels[n] > 0.05f) color else quiet, Offset(x, (size.height - high) / 2), Size(wide, high), CornerRadius(wide / 2),
            )
        }
    }
}

/** What is being said, after what is [written] already. Its end stays in view. */
@Composable
fun LiveDictation(voice: Dictation, written: String, modifier: Modifier = Modifier) {
    val quiet = MaterialTheme.colorScheme.onSurfaceVariant
    val said = voice.draft
    val scroll = rememberScrollState()
    LaunchedEffect(said, scroll.maxValue) { scroll.scrollTo(scroll.maxValue) }
    Text(
        buildAnnotatedString {
            val before = written.trim()
            if (before.isNotEmpty()) append("$before ")
            if (said.isEmpty()) withStyle(SpanStyle(quiet)) { append(tr("Listening…")) } else append(said)
        },
        modifier.fillMaxWidth().heightIn(max = 180.dp).verticalScroll(scroll).semantics { contentDescription = tr("Dictation") },
        style = MaterialTheme.typography.bodyLarge,
    )
}

/** A mic of its own, for a form's field: what was said shows once it stops. */
@Composable
fun DictationButton(enabled: Boolean, said: (String) -> Unit) {
    val voice = rememberDictation(said)
    MicButton(voice, enabled, said = said)
    if (voice.active) Quiet(voice.draft.ifEmpty { tr("Listening…") }, maxLines = 2)
    voice.error?.let { Text(it, color = signals.bad, style = MaterialTheme.typography.bodySmall) }
}

/** An action in a circle: filled in the accent colour when it is the one to take. */
@Composable
fun Round(icon: androidx.compose.ui.graphics.vector.ImageVector, name: String?, filled: Boolean, modifier: Modifier = Modifier) = Box(
    modifier.size(36.dp).background(if (filled) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.surfaceContainerHighest, CircleShape),
    Alignment.Center,
) {
    Icon(
        icon, name, Modifier.size(20.dp).padding(0.dp),
        if (filled) MaterialTheme.colorScheme.onPrimary else MaterialTheme.colorScheme.onSurfaceVariant,
    )
}
