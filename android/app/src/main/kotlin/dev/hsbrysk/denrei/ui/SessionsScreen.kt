package dev.hsbrysk.denrei.ui

import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.AutoAwesome
import androidx.compose.material.icons.filled.Cancel
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Code
import androidx.compose.material.icons.filled.Edit
import androidx.compose.material.icons.filled.Error
import androidx.compose.material.icons.filled.ExpandMore
import androidx.compose.material.icons.filled.FilterList
import androidx.compose.material.icons.filled.Info
import androidx.compose.material.icons.filled.LinkOff
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.RadioButtonUnchecked
import androidx.compose.material.icons.filled.StopCircle
import androidx.compose.material.icons.filled.Terminal
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FilterChip
import androidx.compose.material3.FilterChipDefaults
import androidx.compose.material3.FloatingActionButton
import androidx.compose.material3.FloatingActionButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.disabled
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import dev.hsbrysk.denrei.model.Agent
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.Launch
import dev.hsbrysk.denrei.model.LaunchRefusal
import dev.hsbrysk.denrei.model.Level
import dev.hsbrysk.denrei.model.Op
import dev.hsbrysk.denrei.model.Project
import dev.hsbrysk.denrei.model.Section
import dev.hsbrysk.denrei.model.SessionModel
import dev.hsbrysk.denrei.model.Trouble
import dev.hsbrysk.denrei.model.Turn
import dev.hsbrysk.denrei.model.atMac
import dev.hsbrysk.denrei.model.atMacLabel
import dev.hsbrysk.denrei.model.conversationStays
import dev.hsbrysk.denrei.model.elsewhere
import dev.hsbrysk.denrei.model.fileName
import dev.hsbrysk.denrei.model.main
import dev.hsbrysk.denrei.model.userText
import dev.hsbrysk.denrei.tr
import kotlinx.coroutines.launch

/** What a screen of sessions asks, one thing at a time. */
private sealed interface Asked {
    /** The Mac it is about, if one. */
    val host: HostConnection? get() = null

    data class Rename(val session: SessionModel) : Asked {
        override val host get() = session.host
    }

    data class End(val session: SessionModel, val op: Op) : Asked {
        override val host get() = session.host
    }

    data class EndLaunch(override val host: HostConnection, val launch: Launch) : Asked

    data class Disconnect(val session: SessionModel) : Asked {
        override val host get() = session.host
    }

    data class Trouble(override val host: HostConnection, val text: String) : Asked

    data class Info(override val host: HostConnection, val text: String) : Asked
}

/** The sessions of all Macs in one list, by section, or those of the Mac picked above it (docs/spec/07-ios-app.md#sessions). */
@Composable
fun SessionsScreen(screens: Screens) {
    val model = LocalShell.current.model
    var asked by remember { mutableStateOf<Asked?>(null) }
    var resuming by remember { mutableStateOf<SessionModel?>(null) }
    /** Opened or folded by the user; until then it is folded while there is anything above it. */
    var endedShown by rememberSaveable { mutableStateOf<Boolean?>(null) }
    val listed = model.listed
    // A row says which Mac it is of when that isn't plain from the list.
    val named = listed.size > 1
    val others = Section.entries.filter { it != Section.ENDED }.map { it to model.sessions(it) }.filter { it.second.isNotEmpty() }
    val ended = model.sessions(Section.ENDED)
    val showsEnded = endedShown ?: others.isEmpty()
    val byProject = model.preferences.sessionsByProject

    /** [quiet]: what the Mac answers isn't shown. */
    fun run(host: HostConnection, op: Op, quiet: Boolean = false, kind: LaunchRefusal.Kind? = null, then: () -> Unit = {}) {
        main.launch {
            try {
                val result = host.send(op)
                if (!quiet) result.message?.let { asked = Asked.Info(host, it.userText) }
                then()
            } catch (e: Trouble) {
                // One forgotten meanwhile has nothing left to say.
                if (host in model.hosts) asked = Asked.Trouble(host, kind?.let { LaunchRefusal.text(e, it) } ?: e.userText)
            }
        }
    }

    fun end(session: SessionModel) {
        val op = session.host.endCommand(session)
        if (session.may.endAsks) asked = Asked.End(session, op) else run(session.host, op, true, LaunchRefusal.Kind.END)
    }

    for (host in listed) key(host.id) { AsksWhatItTakes(host) }

    @Composable
    fun Row(session: SessionModel, project: Project? = null) = Group(around = 1.5.dp) {
        SessionRow(
            session, named, project, { screens.session(session.host, session.id) }, { resuming = session },
            { asked = Asked.Rename(session) }, { asked = Asked.Disconnect(session) }, { end(session) },
        )
    }

    Screen(
        {
            Column {
                Text(tr("Sessions"), maxLines = 1)
                if (listed.isNotEmpty()) Quiet(ConnectionText.of(listed), maxLines = 1)
            }
        },
        null,
        actions = { if (model.hosts.isNotEmpty()) GroupBy() },
        below = { if (model.hosts.size > 1) Filter() },
        floating = { if (model.hosts.isNotEmpty()) NewSessionButton(model.hostForNewSession) { screens.newSession(it) } },
        bottom = { Tabs(screens) },
    ) { padding ->
        // The last row can be scrolled clear of the button.
        LazyColumn(Modifier.fillMaxSize(), contentPadding = padding.above(88.dp)) {
            // One item, and never empty: what comes in it is in sight for a list that isn't scrolled.
            item("above") {
                Column(Modifier.heightIn(min = 1.dp)) {
                    model.notice?.let { Notice(it) }
                    if (model.hosts.isEmpty()) NoMacs(screens.pair)
                    // Why there is no Mac to use, once none is being connected to. Until then the title
                    // and the marks above the list say that it is under way, and the list stays where it is.
                    if (listed.any { it.failed } && listed.all { it.away }) {
                        val one = listed.singleOrNull()
                        if (one == null) Connections(listed)
                        else ConnectionCard(one, named = model.hosts.size > 1, showsSessions = one.sessions.isNotEmpty())
                    }
                    FromTheMac(listed, screens)
                    Starting(listed, screens) { host, launch -> asked = Asked.EndLaunch(host, launch) }
                }
            }
            if (byProject) {
                for ((project, rows) in model.projects()) {
                    item("project ${project.key}") { SectionTitle(project.name, above = 14.dp) }
                    items(rows, SessionModel::key) { Row(it, project) }
                }
            } else {
                for ((section, rows) in others) {
                    item(section.name) { SectionTitle(section.title, above = 14.dp) }
                    items(rows, SessionModel::key) { Row(it) }
                }
            }
            if (ended.isNotEmpty()) {
                item("ended") { EndedTitle(ended.size, showsEnded) { endedShown = !showsEnded } }
                if (showsEnded) items(ended, SessionModel::key) { Row(it) }
            }
            val connecting = listed.any { !it.online && !it.away }
            if ((connecting || listed.any { it.online }) &&
                listed.all { host -> host.sessions.isEmpty() && host.launches.values.none { it.state == Launch.STARTING } }
            ) {
                item("empty") {
                    if (connecting) {
                        Connecting()
                    } else {
                        Empty(
                            Icons.Default.Terminal, tr("No sessions"),
                            tr("Tap + to start a new session, or to resume a past conversation."),
                        )
                    }
                }
            }
        }
    }

    LaunchedEffect(model.hosts.map { it.id }) {
        // A Mac was forgotten, here or there: nothing of it stays open.
        if (resuming?.host.let { it != null && it !in model.hosts }) resuming = null
        if (asked?.host.let { it != null && it !in model.hosts }) asked = null
    }
    resuming?.let { ResumeSheet(it.host, it, { id -> screens.launch(it.host, id) }) { resuming = null } }
    val dismiss = { asked = null }
    when (val now = asked) {
        null -> {}
        is Asked.Rename -> AskName(now.session, dismiss) {
            run(now.session.host, Op.sessionRename(now.session.id, it.trim()))
        }
        is Asked.End -> Confirm(tr("End this session?"), now.session.may.endSays, tr("End"), onDismiss = dismiss) {
            run(now.session.host, now.op, true, LaunchRefusal.Kind.END)
        }
        is Asked.EndLaunch -> Confirm(tr("End this launch?"), endLaunchMessage(now.launch.agent, now.host), tr("End"), onDismiss = dismiss) {
            // Taken: its page shows how it ends, and offers End again if the stop fails.
            run(now.host, Op.sessionEnd(launch = now.launch.id), kind = LaunchRefusal.Kind.END) { screens.launch(now.host, now.launch.id) }
        }
        is Asked.Disconnect -> Confirm(
            tr("Disconnect this session?"), now.session.may.disconnectSays, tr("Disconnect"), false, dismiss,
        ) { run(now.session.host, Op.sessionRcOff(now.session.id), true) }
        is Asked.Trouble -> Told(tr("Couldn't do that"), now.text, dismiss)
        is Asked.Info -> Told(null, now.text, dismiss)
    }
}

/** In the list of all Macs, two of them may have sessions of the same id. */
private val SessionModel.key get() = "${host.id}/$id"

/** Whether a Mac resumes conversations says what Ended offers, and what End says. */
@Composable
private fun AsksWhatItTakes(host: HostConnection) {
    val agents = host.sessions.values.filter { it.may.conversation != null }.map { it.summary.agent }.toSet()
    LaunchedEffect(host.online, agents) {
        if (host.online) agents.sorted().filter(host::asksAgain).forEach { host.loadModels(it) }
    }
}

/** What the list is divided by. */
@Composable
private fun GroupBy() {
    val preferences = LocalShell.current.model.preferences
    var open by remember { mutableStateOf(false) }
    Box {
        IconButton({ open = true }) { Icon(Icons.Default.FilterList, tr("Group By")) }
        DropdownMenu(open, { open = false }) {
            for ((text, byProject) in listOf(tr("Status") to false, tr("Project") to true)) {
                val picked = preferences.sessionsByProject == byProject
                DropdownMenuItem(
                    { Text(text) },
                    {
                        open = false
                        preferences.sessionsByProject = byProject
                    },
                    Modifier.semantics { selected = picked },
                    leadingIcon = { if (picked) Icon(Icons.Default.Check, null) },
                )
            }
        }
    }
}

/** All the Macs, or one of them. */
@Composable
private fun Filter() {
    val model = LocalShell.current.model
    val picked = model.hosts.indexOfFirst { it.id == model.onlyHost } + 1
    val row = rememberLazyListState()
    LaunchedEffect(picked) {
        // Picked elsewhere, it may be out of sight.
        val shown = row.layoutInfo
        val chip = shown.visibleItemsInfo.find { it.index == picked }
        if (chip == null || chip.offset < 0 || chip.offset + chip.size > shown.viewportEndOffset) row.animateScrollToItem(picked)
    }
    val colors = FilterChipDefaults.filterChipColors(labelColor = MaterialTheme.colorScheme.onSurface)
    LazyRow(Modifier.fillMaxWidth(), row, PaddingValues(horizontal = 16.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        item("all") { FilterChip(picked == 0, { model.onlyHost = null }, { Text(tr("All")) }, colors = colors) }
        items(model.hosts, { it.id }) { host ->
            FilterChip(
                host.id == model.onlyHost, { model.onlyHost = host.id }, { Text(host.name, maxLines = 1) },
                leadingIcon = { StateDot(host, ConnectionText.title(host)) }, colors = colors,
            )
        }
    }
}

/** [host]: the Mac it begins with; null: none takes a session now. */
@Composable
private fun NewSessionButton(host: HostConnection?, open: (HostConnection) -> Unit) {
    val colors = MaterialTheme.colorScheme
    FloatingActionButton(
        { host?.let(open) }, if (host == null) Modifier.semantics { disabled() } else Modifier,
        containerColor = if (host == null) colors.surfaceContainerHighest else colors.primary,
        contentColor = if (host == null) colors.onSurface.copy(alpha = 0.38f) else colors.onPrimary,
        elevation = if (host == null) FloatingActionButtonDefaults.elevation(0.dp, 0.dp, 0.dp, 0.dp) else FloatingActionButtonDefaults.elevation(),
    ) { Icon(Icons.Default.Add, tr("New Session")) }
}

/** In place of the sessions, while there are none to list yet. */
@Composable
private fun Connecting() = Column(
    Modifier.fillMaxWidth().padding(vertical = 56.dp).semantics(mergeDescendants = true) {},
    Arrangement.spacedBy(12.dp), Alignment.CenterHorizontally,
) {
    Spinner(36.dp)
    Quiet(tr("Connecting…"))
}

/** The Macs listed, when none of them could be connected to: how each is. */
@Composable
private fun Connections(hosts: List<HostConnection>) = Group {
    val model = LocalShell.current.model
    hosts.forEachIndexed { i, host ->
        if (i > 0) Line()
        ListRow(
            null, leading = { HostIcon(host) },
            trailing = { if (host.failed) SmallButton(tr("Try Again")) { model.connect(host.id) } },
        ) {
            Text(host.name, maxLines = 1, overflow = Ellipsis, style = MaterialTheme.typography.titleMedium)
            Quiet(ConnectionText.title(host))
            ConnectionText.detail(host)?.let { Quiet(it, maxLines = 2) }
        }
    }
}

/** What the Macs tell that is about no session. */
@Composable
private fun FromTheMac(hosts: List<HostConnection>, screens: Screens) {
    val notices = hosts.flatMap { host -> host.launching.notices.map { host to it } }
    if (notices.isEmpty()) return
    SectionTitle(tr("From the Mac"))
    Group {
        for ((host, notice) in notices) {
            val launch = notice.launch?.takeIf { it in host.launches }
            ListRow(
                launch?.let { { screens.launch(host, it) } },
                leading = {
                    val warns = notice.level != Level.INFO
                    Icon(
                        if (warns) Icons.Default.Warning else Icons.Default.Info, null, Modifier.size(20.dp),
                        if (warns) signals.attention else MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                },
                trailing = {
                    IconButton({ host.launching.dismiss(notice.id) }) { Icon(Icons.Default.Close, tr("Dismiss")) }
                },
            ) {
                Text(notice.text, style = MaterialTheme.typography.bodyMedium)
                if (hosts.size > 1) Quiet(host.name)
            }
        }
    }
}

/** The heading of the sessions that ended, which folds them. */
@Composable
private fun EndedTitle(count: Int, shown: Boolean, fold: () -> Unit) {
    val spoken = if (shown) tr("Expanded") else tr("Collapsed")
    Row(
        Modifier.fillMaxWidth().clickable(onClick = fold)
            .padding(start = 16.dp, end = 16.dp, top = 20.dp, bottom = 6.dp)
            .semantics {
                heading()
                stateDescription = spoken
            },
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            "${Section.ENDED.title} ($count)", color = MaterialTheme.colorScheme.onSurfaceVariant,
            style = MaterialTheme.typography.titleSmall,
        )
        Icon(
            Icons.Default.ExpandMore, null, Modifier.size(20.dp).rotate(if (shown) 0f else -90f),
            MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

fun endLaunchMessage(agent: String?, host: HostConnection): String =
    tr("It stops on the Mac. If its session has started meanwhile, that ends too.") + "\n" +
        conversationStays(agent == null || !host.cannotResume(agent))

/** Launches still starting, from any device, and those started here that failed before their reason was seen. */
@Composable
private fun Starting(hosts: List<HostConnection>, screens: Screens, end: (HostConnection, Launch) -> Unit) {
    val starting = hosts.flatMap { host ->
        host.launches.values.filter { it.state == Launch.STARTING || it.state == Launch.FAILED && it.id in host.launching.unseen }
            .sortedBy { it.id }.map { host to it }
    }
    if (starting.isEmpty()) return
    SectionTitle(if (starting.any { it.second.state == Launch.FAILED }) tr("Launches") else tr("Starting"))
    Group {
        for ((host, launch) in starting) {
            val failed = launch.state == Launch.FAILED
            val agent = Agent.name(launch.agent)
            ListRow(
                { screens.launch(host, launch.id) },
                leading = { if (failed) Icon(Icons.Default.Warning, null, tint = signals.red) else Spinner(22.dp) },
                trailing = {
                    if (failed) {
                        IconButton({ host.launching.sawFailure(launch.id) }) { Icon(Icons.Default.Close, tr("Dismiss")) }
                    } else {
                        SmallButton(tr("End"), host.online, signals.bad) { end(host, launch) }
                    }
                },
            ) {
                Text(fileName(launch.path), maxLines = 1, overflow = Ellipsis, style = MaterialTheme.typography.titleMedium)
                val about = if (failed) tr("%@ · failed", agent) else "$agent · ${launch.device}"
                Quiet(if (hosts.size > 1) "$about · ${host.name}" else about)
            }
        }
    }
}

@Composable
fun AgentIcon(agent: String, modifier: Modifier = Modifier, tint: Color = MaterialTheme.colorScheme.primary) = Icon(
    if (agent == Agent.CODEX) Icons.Default.Code else Icons.Default.AutoAwesome, Agent.name(agent), modifier, tint,
)

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun SessionRow(
    session: SessionModel,
    /** It says which Mac it is of. */
    named: Boolean,
    /** Listed under it: its name isn't said again. */
    project: Project?,
    open: () -> Unit,
    resume: () -> Unit,
    rename: () -> Unit,
    disconnect: () -> Unit,
    end: () -> Unit,
) {
    val host = session.host
    var menu by remember { mutableStateOf(false) }

    @Composable
    fun Item(text: String, icon: androidx.compose.ui.graphics.vector.ImageVector, destructive: Boolean = false, action: () -> Unit) =
        MenuItem(text, icon, destructive, host.online) {
            menu = false
            action()
        }
    Row(
        Modifier.fillMaxWidth().combinedClickable(onLongClickLabel = tr("More"), onLongClick = { menu = true }, onClick = open)
            .padding(start = 16.dp, top = 10.dp, bottom = 10.dp, end = 4.dp),
        Arrangement.spacedBy(14.dp),
    ) {
        // Grey while its Mac isn't connected: this is how it was last seen.
        val grey = MaterialTheme.colorScheme.onSurfaceVariant
        val lines = if (LocalDensity.current.fontScale >= 1.5f) 3 else 1
        // As high as the name, which it stands beside.
        Box(Modifier.height(with(LocalDensity.current) { MaterialTheme.typography.bodyLarge.lineHeight.toDp() }), Alignment.Center) {
            StateMark(session.section, host.away)
        }
        Column(Modifier.weight(1f), Arrangement.spacedBy(1.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(
                    session.title, Modifier.weight(1f), if (host.away) grey else Color.Unspecified, fontWeight = FontWeight.Medium, maxLines = lines, overflow = Ellipsis,
                    style = MaterialTheme.typography.bodyLarge,
                )
                Spacer(Modifier.size(8.dp))
                if (session.lastActivity > 0) Ago(session.lastActivity)
            }
            session.lastLine?.trim()?.takeIf { it.isNotEmpty() }?.let {
                val color = if (host.away) grey else MaterialTheme.colorScheme.onSurface.copy(alpha = 0.75f)
                Text(it, color = color, maxLines = lines, overflow = Ellipsis, style = MaterialTheme.typography.bodyMedium)
            }
            Text(about(session, named, project), color = grey, maxLines = lines, overflow = Ellipsis, style = MaterialTheme.typography.bodySmall)
        }
        Box {
            IconButton({ menu = true }, Modifier.size(36.dp)) {
                Icon(Icons.Default.MoreVert, tr("More"), Modifier.size(20.dp), MaterialTheme.colorScheme.onSurfaceVariant)
            }
            DropdownMenu(menu, { menu = false }) {
                if (session.may.resume) Item(tr("Resume"), Icons.Default.PlayArrow, action = resume)
                Item(tr("Rename"), Icons.Default.Edit, action = rename)
                if (session.may.disconnect) Item(tr("Disconnect"), Icons.Default.LinkOff, action = disconnect)
                if (session.may.end) Item(tr("End"), Icons.Default.Cancel, true, end)
            }
        }
    }
}

/** How a session is: grey while its Mac isn't connected. */
@Composable
private fun StateMark(section: Section, away: Boolean) {
    val grey = MaterialTheme.colorScheme.onSurfaceVariant
    val spoken = section.title
    val modifier = Modifier.size(20.dp)
    when (section) {
        Section.NEEDS_YOU -> Icon(Icons.Default.Error, spoken, modifier, if (away) grey else signals.attention)
        Section.RUNNING -> {
            val color = if (away) grey else MaterialTheme.colorScheme.primary
            // Not how far it got, which the ring would say for itself.
            val ring = modifier.padding(1.dp).clearAndSetSemantics { contentDescription = spoken }
            // It turns only while the Mac says so.
            if (away) {
                CircularProgressIndicator({ 0.3f }, ring, color, 2.dp, color.copy(alpha = 0.3f), gapSize = 0.dp)
            } else {
                CircularProgressIndicator(ring, color, 2.dp, color.copy(alpha = 0.3f), gapSize = 0.dp)
            }
        }
        Section.IDLE -> Icon(Icons.Default.RadioButtonUnchecked, spoken, modifier, grey.copy(alpha = 0.6f))
        Section.ENDED -> Icon(Icons.Default.StopCircle, spoken, modifier, grey.copy(alpha = 0.6f))
    }
}

/**
 * What is out of the ordinary first, as the end may be cut off. Then the directory when neither the name nor
 * the [project] says it, the agent, its Mac if [named], and where it is when that isn't the app's own.
 */
private fun about(session: SessionModel, named: Boolean, project: Project?): String {
    val s = session.summary
    val state = when {
        s.turn == Turn.STOPPING -> tr("Stopping…")
        session.may.openAtMac -> atMacLabel(session.atMac)
        session.elsewhere != null -> atMacLabel(session.elsewhere)
        // Codex: a turn started in a terminal there, which can be used here too.
        s.turn != Turn.IDLE && s.turnAtMac -> tr("Working at the Mac")
        session.may.archived -> tr("Archived")
        else -> null
    }
    return listOfNotNull(
        tr("Not Connected").takeIf { session.host.away }, state, session.directory.takeIf { project == null && it != session.title },
        Agent.name(s.agent), session.host.name.takeIf { named }, tr("Worktree").takeIf { SessionModel.home(s.cwd).second }, s.placeText,
    ).joinToString(" · ")
}
