package dev.hsbrysk.denrei.ui

import android.content.Intent
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Share
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import dev.hsbrysk.denrei.AppLock
import dev.hsbrysk.denrei.BuildConfig
import dev.hsbrysk.denrei.MainActivity
import dev.hsbrysk.denrei.core.Dictation
import dev.hsbrysk.denrei.model.Appearance
import dev.hsbrysk.denrei.model.ImagePreparation
import dev.hsbrysk.denrei.model.Log
import dev.hsbrysk.denrei.model.main
import dev.hsbrysk.denrei.tr
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import kotlinx.coroutines.launch

@Composable
fun SettingsScreen(screens: Screens) {
    val shell = LocalShell.current
    val preferences = shell.preferences
    val context = LocalContext.current
    var needsLock by remember { mutableStateOf(false) }
    var authenticating by remember { mutableStateOf(false) }
    var page by rememberSaveable { mutableStateOf<String?>(null) }

    /** What weakens a protection is changed only once the owner has authenticated. */
    fun change(weakens: Boolean, set: () -> Unit) {
        if (authenticating) return
        if (!weakens) return set()
        authenticating = true
        main.launch {
            try {
                if (shell.lock.confirm(shell.activity, tr("Change a protection"))) set()
            } finally {
                authenticating = false
            }
        }
    }

    @Composable
    fun Protection(title: String, on: Boolean, set: (Boolean) -> Unit) = SwitchRow(title, on) { new ->
        if (new && !AppLock.available(shell.activity)) needsLock = true else change(!new) { set(new) }
    }
    Screen({ Text(tr("Settings")) }, null, bottom = { Tabs(screens) }) { padding ->
        Column(Modifier.padding(padding).verticalScroll(rememberScrollState()).padding(bottom = 32.dp)) {
            if (shell.model.notifications.available) NotificationSettings()
            Spacer(Modifier.size(16.dp))
            Group {
                Choice(
                    tr("Appearance"), preferences.appearance,
                    listOf(Appearance.SYSTEM to tr("System"), Appearance.LIGHT to tr("Light"), Appearance.DARK to tr("Dark")),
                ) { new ->
                    if (new != preferences.appearance) {
                        preferences.appearance = new
                        (shell.activity as? MainActivity)?.show(new)
                    }
                }
            }
            SectionTitle(tr("Security"))
            Group {
                Protection(tr("Lock the app"), preferences.appLock) { preferences.appLock = it }
                if (preferences.appLock) {
                    Line()
                    Choice(
                        tr("Lock after"), preferences.lockAfter,
                        listOf(0 to tr("Immediately"), 1 to tr("1 minute"), 5 to tr("5 minutes"), 15 to tr("15 minutes")),
                    ) { new -> change(new > preferences.lockAfter) { preferences.lockAfter = new } }
                }
                Line()
                Protection(tr("Face ID for approvals"), preferences.confirmApprovals) { preferences.confirmApprovals = it }
            }
            SectionTitle(tr("Voice"))
            val dictates = remember { Dictation.available(context) }
            Group {
                if (dictates) {
                    Choice(
                        tr("Language"), preferences.voiceLanguage,
                        listOf("" to tr("Automatic"), "ja-JP" to tr("Japanese"), "en-US" to tr("English")),
                    ) { preferences.voiceLanguage = it }
                    Line()
                    Choice(
                        tr("After holding the mic"), preferences.sendAfterDictation,
                        listOf(false to tr("Review first"), true to tr("Send directly")),
                    ) { preferences.sendAfterDictation = it }
                    Line()
                }
                SwitchRow(tr("Read replies aloud"), preferences.readAloud) { preferences.readAloud = it }
                // It listens again after a reply was read.
                if (dictates && preferences.readAloud) {
                    Line()
                    SwitchRow(tr("Hands-free with headphones"), preferences.handsFree) { preferences.handsFree = it }
                }
            }
            Footnote(
                when {
                    !dictates -> tr("This device has no speech recognition of its own, so there is no voice input: Denrei never sends audio over the network.")
                    preferences.readAloud ->
                        tr("Speech is recognized on this iPhone. Automatic follows the keyboard's language. Hands-free: with headphones, the app listens again after a reply was read, and sends what you said.")
                    else -> tr("Speech is recognized on this iPhone. Automatic follows the keyboard's language.")
                },
            )
            SectionTitle(tr("Images"))
            Group {
                Choice(
                    tr("Maximum size"), preferences.imageLongEdge,
                    listOf(1024 to tr("1024 px"), 2048 to tr("2048 px"), 4096 to tr("4096 px")),
                ) { preferences.imageLongEdge = it }
                Line()
                Choice(
                    tr("Format"), preferences.imageFormat,
                    listOf(
                        ImagePreparation.Format.AUTOMATIC to tr("Automatic"), ImagePreparation.Format.JPEG to "JPEG",
                        ImagePreparation.Format.PNG to "PNG",
                    ),
                ) { preferences.imageFormat = it }
            }
            SectionTitle(tr("About"))
            Group {
                Fact(tr("Version"), BuildConfig.VERSION_NAME)
                Line()
                Fact(tr("Internet"), if (BuildConfig.GATEWAY.isEmpty()) tr("Off in this build") else tr("Through the gateway"))
                Line()
                ListRow({ page = "licenses" }) { Text(tr("Acknowledgements")) }
                Line()
                ListRow({ page = "log" }) { Text(tr("Debug log")) }
            }
            Footnote(tr("Away from the Mac's network, the app reaches it through the gateway's relay, which forwards only encrypted messages."))
            Spacer(Modifier.size(16.dp))
        }
    }
    if (needsLock) {
        Told(tr("Set a passcode first"), tr("The app lock and Face ID for approvals need a passcode on this device.")) { needsLock = false }
    }
    when (page) {
        "licenses" -> Licenses { page = null }
        "log" -> DebugLog { page = null }
    }
}

/** A row with its value: tapped, the choices. */
@Composable
private fun <T> Choice(title: String, value: T, choices: List<Pair<T, String>>, onChange: (T) -> Unit) {
    var open by remember { mutableStateOf(false) }
    ValueRow(title, choices.find { it.first == value }?.second ?: value.toString()) { open = true }
    if (open) {
        AlertDialog(
            { open = false }, { TextButton({ open = false }) { Text(tr("Cancel")) } }, title = { Text(title) },
            text = {
                Column {
                    for ((choice, name) in choices) {
                        PickRow(name, null, choice == value) {
                            open = false
                            onChange(choice)
                        }
                    }
                }
            },
        )
    }
}

/** The licenses of denrei and of the code the app is built from (scripts/third-party-notices.py). */
@Composable
private fun Licenses(onDismiss: () -> Unit) {
    val assets = LocalContext.current.assets
    // Laid out as it is scrolled to: it is long.
    val parts = remember {
        try {
            assets.open("ThirdPartyNotices.txt").use { it.readBytes().decodeToString() }.lines().chunked(40).map { it.joinToString("\n") }
        } catch (_: java.io.IOException) {
            listOf(tr("The licenses are missing from this build."))
        }
    }
    FullSheet(tr("Acknowledgements"), onDismiss) { padding ->
        SelectionContainer {
            LazyColumn(contentPadding = padding) {
                items(parts) { Text(it, Modifier.padding(horizontal = 16.dp), style = MaterialTheme.typography.bodySmall) }
            }
        }
    }
}

@Composable
private fun DebugLog(onDismiss: () -> Unit) {
    val context = LocalContext.current
    val lines = remember {
        val time = DateTimeFormatter.ofPattern("HH:mm:ss").withZone(ZoneId.systemDefault())
        Log.lines.map { time.format(it.at.toInstant()) + " " + it.text }
    }
    FullSheet(
        tr("Debug log"), onDismiss,
        actions = {
            IconButton({
                val share = Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, lines.joinToString("\n"))
                context.startActivity(Intent.createChooser(share, null))
            }) { Icon(Icons.Default.Share, tr("Share")) }
        },
    ) { padding ->
        LazyColumn(contentPadding = padding) {
            items(lines.asReversed()) { Text(it, Modifier.padding(horizontal = 16.dp, vertical = 2.dp), style = MaterialTheme.typography.bodySmall.mono) }
        }
    }
}
