package dev.hsbrysk.denrei.ui

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.HelpOutline
import androidx.compose.material.icons.filled.Block
import androidx.compose.material.icons.filled.Bolt
import androidx.compose.material.icons.filled.Code
import androidx.compose.material.icons.filled.PanTool
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.outlined.Description
import androidx.compose.material.icons.outlined.VerifiedUser
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.SheetValue
import androidx.compose.material3.Text
import androidx.compose.material3.rememberBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.unit.dp
import dev.hsbrysk.denrei.model.Agent
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.LaunchRefusal
import dev.hsbrysk.denrei.model.Modes
import dev.hsbrysk.denrei.model.SessionModel
import dev.hsbrysk.denrei.model.Trouble
import dev.hsbrysk.denrei.model.main
import dev.hsbrysk.denrei.model.openAtMac
import dev.hsbrysk.denrei.model.settingsBlocked
import dev.hsbrysk.denrei.model.takesSettingsAnytime
import dev.hsbrysk.denrei.tr
import kotlinx.coroutines.launch

fun modeIcon(mode: String?, agent: String): ImageVector = when {
    mode == null -> Icons.Default.Settings
    agent == Agent.CODEX && mode == "auto" -> Icons.Outlined.VerifiedUser
    mode == "manual" -> Icons.Default.PanTool
    mode == "acceptEdits" -> Icons.Default.Code
    mode == "plan" -> Icons.Outlined.Description
    mode == "auto" -> Icons.Default.Bolt
    mode == "dontAsk" -> Icons.Default.Block
    else -> Icons.AutoMirrored.Default.HelpOutline
}

private fun modeName(mode: String?, agent: String) = mode?.let { Modes.name(it, agent) } ?: tr("Default")

/** In the accent colour only for a mode that changes how the agent works. */
@Composable
fun ModeButton(agent: String, mode: String?, enabled: Boolean, onClick: () -> Unit) {
    val name = modeName(mode, agent)
    IconButton(onClick, Modifier.semantics { stateDescription = name }, enabled) {
        val plain = mode == null || mode == "manual"
        Icon(
            modeIcon(mode ?: "manual", agent), tr("Permission Mode"), Modifier.size(20.dp),
            tint = if (plain) MaterialTheme.colorScheme.onSurfaceVariant else MaterialTheme.colorScheme.primary,
        )
    }
}

/** The session's permission modes: picking one applies it, with the model and effort as they are. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ModeSheet(host: HostConnection, session: SessionModel, onDismiss: () -> Unit, apply: suspend (String?) -> Unit) {
    val agent = session.summary.agent
    // The one chosen, or the one it runs in with none.
    val current = session.summary.settings.mode ?: session.summary.runs.mode
    val offered = Modes.offered(agent, host.modes[agent])
    // Default only where the Mac doesn't say which one it is.
    val unsaid = current == null || host.defaults(agent)?.mode == null && !host.awaitsDefaults(agent)
    val modes = (if (unsaid && Modes.defaultOffered(agent, current, true)) listOf(null) else emptyList()) +
        if (current == null || current in offered) offered else offered + current
    val blocked = session.settingsBlocked(host)
    var applying by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    LaunchedEffect(host.online) { if (host.online && agent !in host.models) host.loadModels(agent) }
    LaunchedEffect(host.online) { if (host.awaitsDefaults(agent)) host.loadDefaults(agent) }

    fun pick(mode: String?) {
        if (mode == current) return onDismiss()
        applying = true
        error = null
        main.launch {
            try {
                apply(mode)
                onDismiss()
            } catch (e: Trouble) {
                error = LaunchRefusal.text(e, LaunchRefusal.Kind.SETTINGS)
            } finally {
                applying = false
            }
        }
    }
    ModalBottomSheet(onDismiss, sheetState = rememberBottomSheetState(SheetValue.Hidden, setOf(SheetValue.Hidden, SheetValue.Expanded))) {
        Column(Modifier.verticalScroll(rememberScrollState()).padding(bottom = 24.dp)) {
            Row(Modifier.padding(PaddingValues(horizontal = 24.dp, vertical = 8.dp)), verticalAlignment = Alignment.CenterVertically) {
                Text(tr("Choose Mode"), Modifier.weight(1f), style = MaterialTheme.typography.titleLarge)
                if (applying) Spinner()
            }
            for (mode in modes) {
                PickRow(modeName(mode, agent), Modes.about(mode, agent), mode == current, modeIcon(mode, agent), blocked == null && !applying) {
                    pick(mode)
                }
            }
            error?.let { Footnote(it, color = signals.bad) }
            blocked?.let { Footnote(it) }
            Footnote(
                when {
                    agent == Agent.CODEX -> tr("Codex takes the new mode from its next turn.")
                    session.openAtMac -> tr("The new mode applies once the conversation goes on here.")
                    session.takesSettingsAnytime -> tr("Claude Code takes the new mode at once; the conversation goes on.")
                    else -> tr("Claude Code restarts to change its mode; the conversation goes on.")
                },
            )
        }
    }
}
