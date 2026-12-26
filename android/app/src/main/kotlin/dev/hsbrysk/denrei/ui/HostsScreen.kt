package dev.hsbrysk.denrei.ui

import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Computer
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.HourglassTop
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.Button
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import dev.hsbrysk.denrei.core.HostStore
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.tr

/** The paired Macs. */
@Composable
fun HostsScreen(screens: Screens, pair: () -> Unit) {
    val model = LocalShell.current.model
    var forgetting by remember { mutableStateOf<HostConnection?>(null) }
    var stopping by remember { mutableStateOf<HostStore.Untold?>(null) }
    Screen(
        { Text("Denrei") }, null,
        actions = {
            IconButton(pair) { Icon(Icons.Default.Add, tr("Pair a Mac")) }
            IconButton(screens::settings) { Icon(Icons.Default.Settings, tr("Settings")) }
        },
    ) { padding ->
        LazyColumn(Modifier.fillMaxSize(), contentPadding = padding) {
            model.notice?.let { notice ->
                item("notice") {
                    Group {
                        Labeled(Icons.Default.Warning, notice, Modifier.padding(16.dp), signals.bad)
                        SmallButton(tr("OK")) { model.notice = null }
                    }
                }
            }
            if (model.hosts.isEmpty()) {
                item("empty") {
                    Empty(
                        Icons.Default.Computer, tr("No Macs yet"),
                        tr("Choose Pair a New Device in the Denrei menu on your Mac, then scan its QR code."),
                    ) { Button(pair) { Text(tr("Pair a Mac")) } }
                }
            }
            // Forgotten here, the Mac not told yet: it is once it can be reached.
            items(model.untold, { "untold-${it.id}" }) { mac ->
                Group {
                    Labeled(
                        Icons.Default.HourglassTop, tr("Removing from %@… The Mac will be told when it is reachable.", mac.name),
                        Modifier.padding(start = 16.dp, end = 16.dp, top = 16.dp), MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    SmallButton(tr("Stop Trying"), color = signals.bad) { stopping = mac }
                }
            }
            items(model.hosts, { it.id }) { host -> HostRow(host, { screens.host(host.id) }) { forgetting = host } }
        }
    }
    forgetting?.let { host ->
        Confirm(
            tr("Forget %@?", host.name),
            tr("This device stops connecting to %@, and %@ is told to remove it. To use it again, pair again.", host.name, host.name),
            tr("Forget"), onDismiss = { forgetting = null },
        ) { model.forget(host) }
    }
    stopping?.let { mac ->
        Confirm(
            tr("Stop trying to tell %@?", mac.name),
            tr("%@ keeps this device until you revoke it there, in Paired Devices… in the Denrei menu.", mac.name),
            tr("Stop Trying"), onDismiss = { stopping = null },
        ) { model.stopTelling(mac) }
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun HostRow(host: HostConnection, open: () -> Unit, forget: () -> Unit) {
    val model = LocalShell.current.model
    var menu by remember { mutableStateOf(false) }
    Group {
        Row(
            Modifier.fillMaxWidth().combinedClickable(onLongClick = { menu = true }, onClick = open)
                .padding(start = 16.dp, top = 14.dp, bottom = 14.dp, end = 4.dp),
            Arrangement.spacedBy(14.dp), Alignment.CenterVertically,
        ) {
            HostIcon(host)
            Column(Modifier.weight(1f)) {
                Text(host.name, maxLines = 1, overflow = Ellipsis, style = MaterialTheme.typography.titleMedium)
                Quiet(ConnectionText.title(host))
                ConnectionText.detail(host, model)?.let {
                    // Which side to update is the user's to do: cut short, it wouldn't say it.
                    Quiet(it, maxLines = if (it == host.outdated?.let(host::update)) 2 else 1)
                }
            }
            if (host.needsAttention > 0) {
                val spoken = tr("%lld sessions need you", host.needsAttention)
                Text(
                    "${host.needsAttention}",
                    Modifier.background(Color(0xFFBF5900), CircleShape).padding(horizontal = 8.dp, vertical = 2.dp)
                        .semantics { contentDescription = spoken },
                    Color.White, style = MaterialTheme.typography.labelMedium,
                )
            }
            Box {
                IconButton({ menu = true }) { Icon(Icons.Default.MoreVert, tr("More")) }
                DropdownMenu(menu, { menu = false }) {
                    ConnectionMenuItems(host) { menu = false }
                    MenuItem(tr("Forget %@", host.name), Icons.Default.Delete, destructive = true) {
                        menu = false
                        forget()
                    }
                }
            }
        }
        // Refused in cleartext, which proves nothing: the user may forget the Mac here.
        if (host.refused) SmallButton(tr("Forget %@", host.name), color = signals.bad, onClick = forget)
        if (!model.connects(host) && !host.online) {
            Row(Modifier.padding(start = 58.dp, bottom = 10.dp)) { RowConnectionButton(host) }
        }
    }
}
