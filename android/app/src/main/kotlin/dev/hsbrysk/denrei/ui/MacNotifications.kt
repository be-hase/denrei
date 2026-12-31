package dev.hsbrysk.denrei.ui

import android.Manifest
import android.content.Intent
import android.icu.text.ListFormatter
import android.os.Build
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts.RequestPermission
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.ui.platform.LocalContext
import androidx.lifecycle.compose.LifecycleResumeEffect
import dev.hsbrysk.denrei.Strings
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.Notifications
import dev.hsbrysk.denrei.model.Notifications.Permission
import dev.hsbrysk.denrei.tr

/** On a Mac's page: what it tells this device (docs/spec/10-android-app.md#notifications). */
@Composable
fun MacNotifications(host: HostConnection) {
    val notifications = LocalShell.current.model.notifications
    val context = LocalContext.current
    val denied = notifications.permission == Permission.DENIED
    val enabled = !denied && host.notifies != false
    val on = notifications.on(host)
    SectionTitle(tr("Notifications"))
    Group {
        SwitchRow(tr("When work waits for you"), Notifications.ANSWER in on, enabled) { notifications.set(Notifications.ANSWER, it, host) }
        Line()
        SwitchRow(tr("When work is finished"), Notifications.DONE in on, enabled) { notifications.set(Notifications.DONE, it, host) }
        if (denied) {
            Line()
            ListRow(null) { Text(tr("Notifications from Denrei are off in this device's settings.")) }
            Line()
            ListRow({
                context.startActivity(Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName))
            }) { Text(tr("Open Settings"), color = MaterialTheme.colorScheme.primary) }
        }
    }
    for (note in notes(host, notifications)) Footnote(note)
}

/** What they are, and what stands in the way. */
@Composable
private fun notes(host: HostConnection, notifications: Notifications): List<String> {
    if (host.notifies == false) return listOf(tr("To get notifications, update Denrei on this Mac."))
    val hubs = if (host.localOnly) notifications.hubs(host).map { it.name } else emptyList()
    return listOfNotNull(
        tr("Work waits for you at an approval, a question, an error, or an instruction that wasn't delivered."),
        tr("Apple's push service couldn't be reached, so notifications aren't set up yet. The app tries again the next time you open it.")
            .takeIf { notifications.failed && notifications.permission == Permission.ALLOWED && notifications.on(host).isNotEmpty() },
        when {
            !host.localOnly -> null
            hubs.isEmpty() -> tr("This Mac uses the local network only. Its notifications need a hub on the same network.")
            hubs.size == 1 -> tr("Notifications come through %@, and don't arrive while it is asleep.", hubs[0])
            else -> tr("Notifications come through whichever of %@ is awake.", either(hubs))
        },
        tr("The change takes effect the next time this device connects to the Mac.").takeIf { notifications.waits(host) && !host.caughtUp },
    )
}

private fun either(names: List<String>): String = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
    ListFormatter.getInstance(Strings.locale, ListFormatter.Type.OR, ListFormatter.Width.WIDE).format(names)
} else {
    names.joinToString(if (Strings.locale.language == "ja") "、" else ", ")
}

/** Android's question, once a Mac can notify this device and the user sees the app. */
@Composable
fun AskAboutNotifications(notifications: Notifications) {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
    val question = rememberLauncherForActivityResult(RequestPermission()) { notifications.asked() }
    val ask = notifications.toAsk
    LaunchedEffect(ask) { if (ask) question.launch(Manifest.permission.POST_NOTIFICATIONS) }
}

/** On a session's screen, which the lock takes away: while the user sees it, it has no notifications. */
@Composable
fun SeenSession(host: String, session: String) {
    val notifications = LocalShell.current.model.notifications
    LifecycleResumeEffect(host, session) {
        notifications.sees(host, session, true)
        onPauseOrDispose { notifications.sees(host, session, false) }
    }
}
