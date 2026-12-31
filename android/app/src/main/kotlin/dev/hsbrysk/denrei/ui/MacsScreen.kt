package dev.hsbrysk.denrei.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Computer
import androidx.compose.material.icons.filled.HourglassTop
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material.icons.outlined.Folder
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import dev.hsbrysk.denrei.core.HostStore
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.RecentDirectory
import dev.hsbrysk.denrei.model.Section
import dev.hsbrysk.denrei.model.Tab
import dev.hsbrysk.denrei.tr

/** The paired Macs, each on a card (docs/spec/07-ios-app.md#macs). */
@Composable
fun MacsScreen(screens: Screens) {
    val model = LocalShell.current.model
    var stopping by remember { mutableStateOf<HostStore.Untold?>(null) }
    Screen(
        { Text(tr("Macs")) }, null,
        actions = { IconButton(screens.pair) { Icon(Icons.Default.Add, tr("Pair a Mac")) } },
        bottom = { Tabs(screens) },
    ) { padding ->
        LazyColumn(Modifier.fillMaxSize(), contentPadding = padding.above(16.dp)) {
            // Never empty: a notice that comes is in sight for a list that isn't scrolled.
            item("notice") { Column(Modifier.heightIn(min = 1.dp)) { model.notice?.let { Notice(it) } } }
            if (model.hosts.isEmpty()) item("empty") { NoMacs(screens.pair) }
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
            items(model.hosts, { it.id }) { host -> MacCard(host) { screens.mac(host) } }
        }
    }
    stopping?.let { mac ->
        Confirm(
            tr("Stop trying to tell %@?", mac.name),
            tr("%@ keeps this device until you revoke it there, in Paired Devices… in the Denrei menu.", mac.name),
            tr("Stop Trying"), onDismiss = { stopping = null },
        ) { model.stopTelling(mac) }
    }
}

/** What the user is told until they dismiss it, above a tab's list. */
@Composable
fun Notice(text: String) {
    val model = LocalShell.current.model
    Group {
        Labeled(Icons.Default.Warning, text, Modifier.padding(16.dp), signals.bad)
        SmallButton(tr("OK")) { model.notice = null }
    }
}

/** In place of a list while no Mac is paired. */
@Composable
fun NoMacs(pair: () -> Unit) = Empty(
    Icons.Default.Computer, tr("No Macs yet"), tr("Choose Pair a New Device in the Denrei menu on your Mac, then scan its QR code."),
) { Button(pair) { Text(tr("Pair a Mac")) } }

@Composable
private fun MacCard(host: HostConnection, open: () -> Unit) = Group {
    Column(
        Modifier.fillMaxWidth().clickable(role = Role.Button, onClick = open).padding(16.dp), Arrangement.spacedBy(12.dp),
    ) {
        Row(Modifier, Arrangement.spacedBy(14.dp), Alignment.CenterVertically) {
            val tint = if (host.online) signals.green else MaterialTheme.colorScheme.onSurfaceVariant
            Box(Modifier.size(48.dp).background(tint.copy(alpha = 0.14f), RoundedCornerShape(12.dp)), Alignment.Center) { HostIcon(host) }
            Column(Modifier.weight(1f)) {
                Text(host.name, maxLines = 1, overflow = Ellipsis, style = MaterialTheme.typography.titleMedium)
                Quiet(ConnectionText.title(host))
            }
        }
        if (host.online) Counts(host) else ConnectionText.detail(host)?.let { Quiet(it) }
    }
}

/** How many sessions wait, work and rest. */
@Composable
private fun Counts(host: HostConnection) {
    val tile = @Composable { section: Section, color: Color, modifier: Modifier ->
        Column(
            modifier.clip(RoundedCornerShape(12.dp)).background(MaterialTheme.colorScheme.surface)
                .semantics(mergeDescendants = true) {}.padding(horizontal = 12.dp, vertical = 8.dp),
        ) {
            Row(Modifier, Arrangement.spacedBy(6.dp), Alignment.CenterVertically) {
                Box(Modifier.size(8.dp).background(color, CircleShape))
                Quiet(section.title, maxLines = 1)
            }
            Text("${host.sessions(section).size}", style = MaterialTheme.typography.titleLarge)
        }
    }
    val sections = listOf(
        Section.NEEDS_YOU to signals.attention, Section.RUNNING to MaterialTheme.colorScheme.primary,
        Section.IDLE to MaterialTheme.colorScheme.onSurfaceVariant,
    )
    // Large texts don't fit side by side.
    if (LocalDensity.current.fontScale > 1.3f) {
        Column(Modifier, Arrangement.spacedBy(8.dp)) { for ((section, color) in sections) tile(section, color, Modifier.fillMaxWidth()) }
    } else {
        Row(Modifier, Arrangement.spacedBy(8.dp)) { for ((section, color) in sections) tile(section, color, Modifier.weight(1f)) }
    }
}

/** One Mac: its connection, where its agents worked last, its notifications, and leaving it. */
@Composable
fun MacScreen(host: HostConnection, screens: Screens) {
    val model = LocalShell.current.model
    var recent by remember { mutableStateOf<List<RecentDirectory>>(emptyList()) }
    var ending by remember { mutableStateOf(false) }
    var forgetting by remember { mutableStateOf(false) }
    var renaming by remember { mutableStateOf(false) }
    LaunchedEffect(host.online) {
        // What was listed stays while they are asked for again.
        if (host.online) host.recentDirectories()?.let { recent = it }
    }
    Screen(
        {
            Column {
                Text(host.name, maxLines = 1, overflow = Ellipsis)
                Quiet(ConnectionText.title(host), maxLines = 1)
            }
        },
        screens::back, bottom = { Tabs(screens) },
    ) { padding ->
        Column(Modifier.padding(padding).verticalScroll(rememberScrollState()).padding(top = 4.dp, bottom = 32.dp)) {
            if (!host.online) {
                ConnectionCard(host, showsRoute = true)
            } else {
                host.route?.let { route -> Group { RouteView(route, host.name, Modifier.padding(horizontal = 8.dp, vertical = 16.dp)) } }
            }
            Group {
                ListRow(
                    {
                        // The list of a single Mac is of that one anyway.
                        model.onlyHost = host.id.takeIf { model.hosts.size > 1 }
                        screens.tab(Tab.SESSIONS)
                    },
                    trailing = { Value("${host.sessions.values.count { it.section != Section.ENDED }}") },
                ) { Text(tr("Sessions")) }
            }
            if (host.online && recent.isNotEmpty()) {
                SectionTitle(tr("Recent Directories"))
                Group {
                    recent.forEachIndexed { i, one ->
                        if (i > 0) Line()
                        ListRow(
                            { screens.newSession(host, one) },
                            leading = { Icon(Icons.Outlined.Folder, null, tint = MaterialTheme.colorScheme.primary) },
                            trailing = { if (one.directory.lastUsed > 0) Ago(one.directory.lastUsed) },
                        ) { Text(one.directory.name, maxLines = 1, overflow = Ellipsis) }
                    }
                }
            }
            if (model.notifications.available) MacNotifications(host)
            Spacer(Modifier.size(16.dp))
            // Reached through a hub, or it would be if the user hadn't turned that off.
            model.hub(host)?.let { hub ->
                Group { SwitchRow(tr("Reach Through %@", hub.name), host.hubLinkOn) { model.setHubLink(host, it) } }
                Spacer(Modifier.size(12.dp))
            }
            Group {
                host.version?.let {
                    ListRow(null, trailing = { Value(it) }) { Text(tr("Denrei Version")) }
                    Line()
                }
                ListRow({ renaming = true }) { Text(tr("Rename")) }
                Line()
                if (host.ends.isNotEmpty()) {
                    ListRow({ ending = true }) { Text(tr("End Sessions…")) }
                    Line()
                }
                ListRow({ forgetting = true }) { Text(tr("Forget"), color = signals.bad) }
            }
        }
    }
    if (ending) EndSessionsSheet(host) { ending = false }
    if (renaming) {
        AskName(
            remember { host.nameToEdit() }, host::keepName, { renaming = false }, { model.rename(host, it) },
            tr("The name changes in this app only. Leave it empty to go back to the Mac's own name."),
        )
    }
    if (forgetting) {
        Confirm(
            tr("Forget %@?", host.name),
            tr("This device stops connecting to %@, and %@ is told to remove it. To use it again, pair again.", host.name, host.name),
            tr("Forget"), onDismiss = { forgetting = false },
        ) { model.forget(host) }
    }
}

/** At the end of a row, beside what it is the value of. */
@Composable
private fun Value(text: String) = Text(text, color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodyMedium)
