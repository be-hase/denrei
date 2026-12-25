package dev.hsbrysk.denrei.ui

import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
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
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.OpenInNew
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.AutoAwesome
import androidx.compose.material.icons.filled.Cancel
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Code
import androidx.compose.material.icons.filled.Edit
import androidx.compose.material.icons.filled.ExpandMore
import androidx.compose.material.icons.filled.Info
import androidx.compose.material.icons.filled.LinkOff
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Terminal
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.semantics.heading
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
import dev.hsbrysk.denrei.model.Section
import dev.hsbrysk.denrei.model.SessionModel
import dev.hsbrysk.denrei.model.Trouble
import dev.hsbrysk.denrei.model.Turn
import dev.hsbrysk.denrei.model.archived
import dev.hsbrysk.denrei.model.atMac
import dev.hsbrysk.denrei.model.atMacLabel
import dev.hsbrysk.denrei.model.conversationId
import dev.hsbrysk.denrei.model.conversationStays
import dev.hsbrysk.denrei.model.disconnectMessage
import dev.hsbrysk.denrei.model.disconnectable
import dev.hsbrysk.denrei.model.elsewhere
import dev.hsbrysk.denrei.model.endAsks
import dev.hsbrysk.denrei.model.endMessage
import dev.hsbrysk.denrei.model.endable
import dev.hsbrysk.denrei.model.fileName
import dev.hsbrysk.denrei.model.main
import dev.hsbrysk.denrei.model.openAtMac
import dev.hsbrysk.denrei.model.resumable
import dev.hsbrysk.denrei.model.section
import dev.hsbrysk.denrei.model.userText
import dev.hsbrysk.denrei.tr
import kotlinx.coroutines.launch

/** What a screen of sessions asks, one thing at a time. */
private sealed interface Asked {
    data class Rename(val session: SessionModel) : Asked

    data class End(val session: SessionModel, val op: Op) : Asked

    data class EndLaunch(val launch: Launch) : Asked

    data class Disconnect(val session: SessionModel) : Asked

    data class Trouble(val text: String) : Asked

    data class Info(val text: String) : Asked
}

/** The sessions of one Mac, by section. */
@Composable
fun SessionsScreen(host: HostConnection, screens: Screens) {
    val model = LocalShell.current.model
    var asked by remember { mutableStateOf<Asked?>(null) }
    var menu by remember { mutableStateOf(false) }
    var newSession by rememberSaveable { mutableStateOf(false) }
    var endingSeveral by remember { mutableStateOf(false) }
    var resuming by remember { mutableStateOf<SessionModel?>(null) }
    /** Opened or folded by the user; until then it is folded while there is anything above it. */
    var endedShown by rememberSaveable { mutableStateOf<Boolean?>(null) }
    val others = Section.entries.filter { it != Section.ENDED }.map { it to host.sessions(it) }.filter { it.second.isNotEmpty() }
    val ended = host.sessions(Section.ENDED)
    val showsEnded = endedShown ?: others.isEmpty()

    /** [quiet]: what the Mac answers isn't shown. */
    fun run(op: Op, quiet: Boolean = false, kind: LaunchRefusal.Kind? = null, then: () -> Unit = {}) {
        main.launch {
            try {
                val result = host.send(op)
                if (!quiet) result.message?.let { asked = Asked.Info(it.userText) }
                then()
            } catch (e: Trouble) {
                asked = Asked.Trouble(kind?.let { LaunchRefusal.text(e, it) } ?: e.userText)
            }
        }
    }

    fun end(session: SessionModel) {
        val op = host.endCommand(session)
        if (session.endAsks(host)) asked = Asked.End(session, op) else run(op, true, LaunchRefusal.Kind.END)
    }

    // The app connects to the Mac whose screens are open.
    LaunchedEffect(host.id) { if (!host.online && !model.closedByUser(host)) model.connect(host.id) }
    OpensSession(host, screens)
    val agents = ended.filter { it.conversationId != null }.map { it.summary.agent }.toSet() +
        others.flatMap { it.second }.filter { it.conversationId != null }.map { it.summary.agent }
    LaunchedEffect(host.online, agents) {
        // Whether the Mac resumes conversations says what Ended offers, and what End says.
        if (host.online) agents.sorted().filter(host::asksAgain).forEach { host.loadModels(it) }
    }
    LaunchedEffect(host.launching.changeRequest) {
        if (host.launching.changeRequest) {
            host.launching.changeRequest = false
            newSession = true
        }
    }

    Screen(
        {
            Column {
                Text(host.name, maxLines = 1, overflow = Ellipsis)
                Quiet(ConnectionText.title(host), maxLines = 1)
            }
        },
        screens::back,
        actions = {
            // Offline too, when a launch is kept unanswered or its refusal unread.
            IconButton(
                { newSession = true },
                enabled = host.online || host.launching.unanswered != null || host.launching.settled?.refusal != null,
            ) { Icon(Icons.Default.Add, tr("New Session")) }
            Box {
                IconButton({ menu = true }) { Icon(Icons.Default.MoreVert, tr("More")) }
                DropdownMenu(menu, { menu = false }) {
                    if (endItems(host).isNotEmpty()) {
                        MenuItem(tr("End Sessions…"), Icons.Default.Cancel) {
                            menu = false
                            endingSeveral = true
                        }
                        HorizontalDivider()
                    }
                    ConnectionMenuItems(host) { menu = false }
                }
            }
        },
    ) { padding ->
        LazyColumn(Modifier.fillMaxSize(), contentPadding = padding.above(24.dp)) {
            if (!host.online) item("connection") { ConnectionCard(host) }
            val notices = host.launching.notices
            if (notices.isNotEmpty()) {
                item("from-mac") {
                    SectionTitle(tr("From the Mac"))
                    Group {
                        for (notice in notices) {
                            val launch = notice.launch?.takeIf { it in host.launches }
                            ListRow(
                                launch?.let { { screens.launch(host, it) } },
                                leading = {
                                    val warns = notice.level != Level.INFO
                                    Icon(
                                        if (warns) Icons.Default.Warning else Icons.Default.Info, null, Modifier.size(20.dp),
                                        if (warns) signals.warning else MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                },
                                trailing = {
                                    IconButton({ host.launching.dismiss(notice.id) }) { Icon(Icons.Default.Close, tr("Dismiss")) }
                                },
                            ) { Text(notice.text, style = MaterialTheme.typography.bodyMedium) }
                        }
                    }
                }
            }
            item("starting") {
                Starting(host, { screens.launch(host, it) }) { asked = Asked.EndLaunch(it) }
            }
            for ((section, rows) in others) {
                item(section.name) { SectionTitle(section.title) }
                items(rows, { it.id }) { session ->
                    Group {
                        SessionRow(
                            host, session, { screens.session(host, session.id) }, { resuming = session },
                            { asked = Asked.Rename(session) }, { asked = Asked.Disconnect(session) }, { end(session) },
                        )
                    }
                }
            }
            if (ended.isNotEmpty()) {
                item("ended") {
                    val spoken = if (showsEnded) tr("Expanded") else tr("Collapsed")
                    Row(
                        Modifier.fillMaxWidth().clickable { endedShown = !showsEnded }
                            .padding(start = 16.dp, end = 16.dp, top = 20.dp, bottom = 6.dp)
                            .semantics {
                                heading()
                                stateDescription = spoken
                            },
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            "${Section.ENDED.title} (${ended.size})", color = MaterialTheme.colorScheme.onSurfaceVariant,
                            style = MaterialTheme.typography.titleSmall,
                        )
                        Icon(
                            Icons.Default.ExpandMore, null, Modifier.size(20.dp).rotate(if (showsEnded) 0f else -90f),
                            MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
                if (showsEnded) {
                    items(ended, { it.id }) { session ->
                        Group {
                            SessionRow(
                                host, session, { screens.session(host, session.id) }, { resuming = session },
                                { asked = Asked.Rename(session) }, { asked = Asked.Disconnect(session) }, { end(session) },
                            )
                        }
                    }
                }
            }
            if (host.online && host.sessions.isEmpty() && host.launches.values.none { it.state == Launch.STARTING }) {
                item("empty") {
                    Empty(
                        Icons.Default.Terminal, tr("No sessions"),
                        tr("Tap + to start a new session, or to resume one of this Mac's conversations."),
                    )
                }
            }
        }
    }

    if (newSession) NewSessionSheet(host, { screens.launch(host, it) }, { screens.session(host, it) }) { newSession = false }
    if (endingSeveral) EndSessionsSheet(host) { endingSeveral = false }
    resuming?.let { ResumeSheet(host, it, { id -> screens.launch(host, id) }) { resuming = null } }
    val dismiss = { asked = null }
    when (val now = asked) {
        null -> {}
        is Asked.Rename -> AskText(tr("Rename"), tr("Label"), now.session.title, tr("Rename"), dismiss) {
            run(Op.sessionRename(now.session.id, it.trim()))
        }
        is Asked.End -> Confirm(tr("End this session?"), now.session.endMessage(host), tr("End"), onDismiss = dismiss) {
            run(now.op, true, LaunchRefusal.Kind.END)
        }
        is Asked.EndLaunch -> Confirm(tr("End this launch?"), endLaunchMessage(now.launch.agent, host), tr("End"), onDismiss = dismiss) {
            // Taken: its page shows how it ends, and offers End again if the stop fails.
            run(Op.sessionEnd(launch = now.launch.id), kind = LaunchRefusal.Kind.END) { screens.launch(host, now.launch.id) }
        }
        is Asked.Disconnect -> Confirm(
            tr("Disconnect this session?"), now.session.disconnectMessage(host), tr("Disconnect"), false, dismiss,
        ) { run(Op.sessionRcOff(now.session.id), true) }
        is Asked.Trouble -> Told(tr("Couldn't do that"), now.text, dismiss)
        is Asked.Info -> Told(null, now.text, dismiss)
    }
}

fun endLaunchMessage(agent: String?, host: HostConnection): String =
    tr("It stops on the Mac. If its session has started meanwhile, that ends too.") + "\n" +
        conversationStays(agent == null || !host.cannotResume(agent))

/** Opens what is asked for from elsewhere: a launch, or a session named from outside the app. */
@Composable
fun OpensSession(host: HostConnection, screens: Screens) {
    val model = LocalShell.current.model
    LaunchedEffect(host.launching.open) {
        val launch = host.launching.open ?: return@LaunchedEffect
        host.launching.open = null
        screens.launch(host, launch)
    }
    // Its Mac's sessions are gone to first (Navigation): that would close it again.
    val target = model.openSession?.takeIf { model.openHost == null && it.first == host.id && it.second in host.sessions }
    LaunchedEffect(target) {
        if (target != null) {
            model.openSession = null
            screens.session(host, target.second)
        }
    }
}

/** Launches still starting, from any device, and those started here that failed before their reason was seen. */
@Composable
private fun Starting(host: HostConnection, open: (String) -> Unit, end: (Launch) -> Unit) {
    val starting = host.launches.values
        .filter { it.state == Launch.STARTING || it.state == Launch.FAILED && it.id in host.launching.unseen }.sortedBy { it.id }
    if (starting.isEmpty()) return
    SectionTitle(if (starting.any { it.state == Launch.FAILED }) tr("Launches") else tr("Starting"))
    Group {
        for (launch in starting) {
            val failed = launch.state == Launch.FAILED
            val agent = Agent.name(launch.agent)
            ListRow(
                { open(launch.id) },
                leading = { if (failed) Icon(Icons.Default.Warning, null, tint = signals.warning) else Spinner(22.dp) },
                trailing = {
                    if (failed) {
                        IconButton({ host.launching.sawFailure(launch.id) }) { Icon(Icons.Default.Close, tr("Dismiss")) }
                    } else {
                        SmallButton(tr("End"), host.online, signals.bad) { end(launch) }
                    }
                },
            ) {
                Text(fileName(launch.path), maxLines = 1, overflow = Ellipsis, style = MaterialTheme.typography.titleMedium)
                Quiet(if (failed) tr("%@ · failed", agent) else "$agent · ${launch.device}")
            }
        }
    }
}

@Composable
fun AgentIcon(agent: String, modifier: Modifier = Modifier) = Icon(
    if (agent == Agent.CODEX) Icons.Default.Code else Icons.Default.AutoAwesome, Agent.name(agent), modifier,
    MaterialTheme.colorScheme.primary,
)

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun SessionRow(
    host: HostConnection,
    session: SessionModel,
    open: () -> Unit,
    resume: () -> Unit,
    rename: () -> Unit,
    disconnect: () -> Unit,
    end: () -> Unit,
) {
    var menu by remember { mutableStateOf(false) }

    @Composable
    fun Item(text: String, icon: androidx.compose.ui.graphics.vector.ImageVector, destructive: Boolean = false, action: () -> Unit) =
        MenuItem(text, icon, destructive, host.online) {
            menu = false
            action()
        }
    Row(
        Modifier.fillMaxWidth().combinedClickable(onLongClickLabel = tr("More"), onLongClick = { menu = true }, onClick = open)
            .heightIn(min = 60.dp).padding(start = 16.dp, top = 12.dp, bottom = 12.dp, end = 4.dp),
        Arrangement.spacedBy(12.dp),
    ) {
        AgentIcon(session.summary.agent, Modifier.size(22.dp))
        Column(Modifier.weight(1f), Arrangement.spacedBy(2.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(
                    session.title, Modifier.weight(1f), fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = Ellipsis,
                    style = MaterialTheme.typography.bodyLarge,
                )
                Spacer(Modifier.size(8.dp))
                if (session.lastActivity > 0) Ago(session.lastActivity)
            }
            Quiet(describe(session))
            session.lastLine?.let { Quiet(it.trim(), maxLines = 1) }
        }
        Box {
            IconButton({ menu = true }, Modifier.size(36.dp)) {
                Icon(Icons.Default.MoreVert, tr("More"), Modifier.size(20.dp), MaterialTheme.colorScheme.outline)
            }
            DropdownMenu(menu, { menu = false }) {
                if (session.resumable(host)) Item(tr("Resume"), Icons.Default.PlayArrow, action = resume)
                Item(tr("Rename"), Icons.Default.Edit, action = rename)
                if (session.disconnectable) Item(tr("Disconnect"), Icons.Default.LinkOff, action = disconnect)
                if (session.endable(host)) Item(tr("End"), Icons.Default.Cancel, true, end)
            }
        }
    }
}

/** The agent, the directory when the name is another, and where it is when that isn't the app's own. */
private fun describe(session: SessionModel): String {
    val s = session.summary
    val state = when {
        s.turn == Turn.STOPPING -> tr("Stopping…")
        session.openAtMac -> atMacLabel(session.atMac)
        session.elsewhere != null -> atMacLabel(session.elsewhere)
        // Codex: a turn started in a terminal there, which can be used here too.
        s.turn != Turn.IDLE && s.turnAtMac -> tr("Working at the Mac")
        session.archived -> tr("Archived")
        else -> null
    }
    return listOfNotNull(Agent.name(s.agent), session.directory.takeIf { it != session.title }, s.placeText, state).joinToString(" · ")
}
