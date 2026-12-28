package dev.hsbrysk.denrei.ui

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ErrorOutline
import androidx.compose.material.icons.filled.Layers
import androidx.compose.material.icons.filled.Schedule
import androidx.compose.material.icons.filled.SmartToy
import androidx.compose.material.icons.filled.StopCircle
import androidx.compose.material.icons.filled.Terminal
import androidx.compose.material.icons.outlined.CheckCircle
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import dev.hsbrysk.denrei.model.BackgroundTasks
import dev.hsbrysk.denrei.model.BackgroundTasks.Part
import dev.hsbrysk.denrei.model.BackgroundTasks.Read
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.MacText
import dev.hsbrysk.denrei.model.SessionModel
import dev.hsbrysk.denrei.model.SessionTask
import dev.hsbrysk.denrei.model.SessionTask.Kind
import dev.hsbrysk.denrei.model.TimelineEntry
import dev.hsbrysk.denrei.model.TimelineItem
import dev.hsbrysk.denrei.model.main
import dev.hsbrysk.denrei.model.said
import dev.hsbrysk.denrei.tr
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonElement

/** What runs in the background, what is scheduled and what ended (docs/spec/07-ios-app.md#background-tasks). */
@Composable
fun TasksSheet(host: HostConnection, session: SessionModel, onDismiss: () -> Unit) {
    val tasks = remember { BackgroundTasks(host, session) }
    DisposableEffect(Unit) { onDispose { tasks.close() } }
    var opened by rememberSaveable { mutableStateOf<String?>(null) }
    var problem by remember { mutableStateOf<JsonElement?>(null) }
    var stopping by remember { mutableStateOf<List<SessionTask>?>(null) }
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    LaunchedEffect(host.online, session.summary.background, session.summary.subagents) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            tasks.load()
            // How far the subagents are, which no summary says.
            while (!tasks.unsupported && tasks.running.any { it.kind == Kind.SUBAGENT }) {
                delay(3000)
                tasks.load()
            }
        }
    }

    @Composable
    fun Section(title: String, list: List<SessionTask>) {
        if (list.isEmpty()) return
        SectionTitle(title)
        Group {
            list.forEachIndexed { n, task ->
                if (n > 0) Line()
                TaskRow(task, task.id in tasks.ending, if (tasks.unsupported) null else ({ opened = task.id }))
            }
        }
    }
    FullSheet(tr("Background Tasks"), onDismiss) { padding ->
        Column(Modifier.fillMaxSize().padding(padding).verticalScroll(rememberScrollState()).padding(bottom = 24.dp)) {
            val subagents = tasks.running.filter { it.kind == Kind.SUBAGENT }
            val commands = tasks.running - subagents.toSet()
            Section(tr("Subagents"), subagents)
            Section(tr("Commands"), commands)
            val stoppable = tasks.stoppable
            if (stoppable.size > 1) {
                Box(Modifier.padding(horizontal = 8.dp)) {
                    SmallButton(tr("Stop All"), host.online && tasks.ending.isEmpty(), signals.bad) { stopping = stoppable }
                }
            }
            Section(tr("Scheduled"), tasks.scheduled)
            Section(tr("Finished"), tasks.finished)
            if (tasks.tasks.isEmpty()) {
                Empty(Icons.Default.Layers, tr("Nothing in the Background"), tr("Commands and subagents that go on beside a turn show here."))
            }
        }
    }
    opened?.let { TaskPage(host, session, tasks, it, onDismiss) { opened = null } }
    stopping?.let { asked ->
        Confirm(
            tr("Stop %lld tasks?", asked.size), tr("The work under way in them is lost. The session goes on."), tr("Stop All"),
            onDismiss = { stopping = null },
        ) { main.launch { problem = tasks.stop(asked) } }
    }
    problem?.let { Told(tr("Couldn't do that"), it.said()) { problem = null } }
}

@Composable
private fun TaskRow(task: SessionTask, ending: Boolean, onClick: (() -> Unit)?) = ListRow(
    onClick,
    leading = {
        val quiet = MaterialTheme.colorScheme.onSurfaceVariant
        when (task.state) {
            "done" -> Icon(Icons.Outlined.CheckCircle, null, tint = quiet)
            "failed" -> Icon(Icons.Default.ErrorOutline, null, tint = signals.bad)
            "stopped" -> Icon(Icons.Default.StopCircle, null, tint = quiet)
            else -> Icon(
                when (task.kind) {
                    Kind.COMMAND -> Icons.Default.Terminal
                    Kind.SUBAGENT -> Icons.Default.SmartToy
                    Kind.SCHEDULE -> Icons.Default.Schedule
                    Kind.OTHER -> Icons.Default.Layers
                },
                null, tint = quiet,
            )
        }
    },
    trailing = onClick?.let { { Chevron() } },
) {
    Text(task.name, maxLines = 2, overflow = Ellipsis)
    val known = when {
        task.running -> listOf(
            if (ending) tr("Stopping…") else task.agentType, task.elapsed(now(1000)), task.workText.takeIf { !ending }, task.byText,
        )
        task.state == SessionTask.SCHEDULED -> listOf(task.scheduleText)
        else -> listOf(task.stateText, task.elapsed(0), task.endedText)
    }.filterNot { it.isNullOrEmpty() }
    Quiet(known.joinToString(" · ").ifEmpty { task.stateText })
}

/** One task: what it does, what it wrote or did, and Stop; or a schedule, and what cancelling it does. */
@Composable
private fun TaskPage(
    host: HostConnection,
    session: SessionModel,
    tasks: BackgroundTasks,
    id: String,
    close: () -> Unit,
    onDismiss: () -> Unit,
) {
    val listed = tasks.tasks.find { it.id == id }
    // It may leave the list while its page is open.
    var last by remember { mutableStateOf(listed) }
    LaunchedEffect(listed) {
        val before = last
        when {
            listed != null -> last = listed
            before == null || before.kind == Kind.SCHEDULE -> onDismiss()
            // One the turn waited for leaves no trace as it ends.
            before.running -> last = before.gone()
        }
    }
    val task = listed ?: last ?: return
    var read by remember { mutableStateOf<Read?>(null) }
    var noLog by remember { mutableStateOf(false) }
    var problem by remember { mutableStateOf<JsonElement?>(null) }
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val showsLog = task.kind == Kind.SUBAGENT && !tasks.logsUnsupported && (!noLog || id in tasks.logs)
    LaunchedEffect(host.online, task.running) {
        if (!host.online || task.kind == Kind.SCHEDULE) return@LaunchedEffect
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            follow(tasks, task, { noLog = it }) { now ->
                // What was read before stays.
                if (now is Read.Output || read == null) read = now
            }
        }
    }
    DisposableEffect(Unit) { onDispose { tasks.forgetLog(id) } }

    FullSheet(task.kindText, onDismiss) { padding ->
        Column(Modifier.fillMaxSize().padding(padding)) {
            Head(task)
            if (task.kind == Kind.SCHEDULE) {
                Column(Modifier.weight(1f)) {}
            } else if (showsLog) {
                Log(host, session, tasks, task, Modifier.weight(1f))
            } else {
                val scroll = rememberScrollState()
                // The end of the output, as it grows.
                var atEnd by remember { mutableStateOf(true) }
                LaunchedEffect(scroll.isScrollInProgress) { if (!scroll.isScrollInProgress) atEnd = scroll.maxValue - scroll.value < 200 }
                LaunchedEffect(scroll.maxValue) { if (atEnd) scroll.scrollTo(scroll.maxValue) }
                Column(Modifier.weight(1f).verticalScroll(scroll).padding(16.dp), Arrangement.spacedBy(16.dp)) {
                    task.command?.let { Block(tr("Command"), it) }
                    Output(read, task.running, host.online)
                }
            }
            Actions(host, tasks, task, close) { problem = it }
        }
    }
    problem?.let { Told(tr("Couldn't do that"), it.said()) { problem = null } }
}

/**
 * Reads what the task wrote, or what a subagent did, while it runs, and the last of it once it has
 * ended. While the Mac has no log of a subagent, its output is read, and the log is asked for again.
 */
private suspend fun follow(tasks: BackgroundTasks, task: SessionTask, noLog: (Boolean) -> Unit, got: (Read) -> Unit) {
    if (task.kind == Kind.SUBAGENT) {
        var reads = 0
        while (!tasks.logsUnsupported) {
            // All of the latest page first, now and then, and at the end: what Codex lists late may
            // belong before what is known.
            when (val now = tasks.readLog(task, if (task.running && reads % 10 != 0) Part.NEW else Part.LATEST)) {
                is Read.Logged -> {
                    noLog(false)
                    reads += 1
                    if (!task.running) return
                    // Over by now, which the summary may not have said.
                    if (now.state != SessionTask.RUNNING) tasks.load()
                }
                Read.None -> {
                    noLog(true)
                    if (!task.running || tasks.logsUnsupported) break
                    (tasks.read(task) as? Read.Output)?.let(got)
                }
                else -> {}
            }
            delay(2000)
        }
        // What was read of its log stays.
        if (!tasks.logsUnsupported && task.id in tasks.logs) return
    }
    // Once it has ended, the Mac may still be reading the last of it: it is asked a few times.
    var tries = 4
    while (task.running || tries > 0) {
        val now = tasks.read(task)
        got(now)
        if (now is Read.Output) {
            if (!task.running) return
            if (now.output.state != SessionTask.RUNNING) tasks.load()
        }
        tries -= 1
        delay(2000)
    }
}

@Composable
private fun Head(task: SessionTask) = Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp), Arrangement.spacedBy(4.dp)) {
    SelectionContainer {
        val style = MaterialTheme.typography.titleMedium
        Text(task.name, maxLines = 6, overflow = Ellipsis, style = if (task.kind == Kind.COMMAND && task.command == null) MaterialTheme.typography.bodyMedium.mono else style)
    }
    val parts = if (task.kind == Kind.SCHEDULE) {
        listOf(task.scheduleText)
    } else {
        listOf(task.stateText, task.elapsed(if (task.running) now(1000) else 0), task.workText, task.byText)
    }
    Text(
        parts.filterNot { it.isNullOrEmpty() }.joinToString(" · "),
        color = if (task.state == "failed") signals.bad else MaterialTheme.colorScheme.onSurfaceVariant,
        style = MaterialTheme.typography.bodySmall,
    )
}

/** What a subagent was told, did and said, as a conversation shows it. */
@Composable
private fun Log(host: HostConnection, session: SessionModel, tasks: BackgroundTasks, task: SessionTask, modifier: Modifier) {
    val log = tasks.logs[task.id]
    val scope = rememberCoroutineScope()
    var reading by remember { mutableStateOf(false) }
    if (log == null) {
        return Column(modifier.fillMaxWidth().padding(24.dp), horizontalAlignment = Alignment.CenterHorizontally) { if (host.online) Spinner(28.dp) }
    }
    val tools = rememberOpenTools(task.id)
    val state = rememberLazyListState()
    rememberFollower(state, log.items.lastOrNull(), null)
    val calls = { log.entries.flatMap { (it as? TimelineEntry.Tools)?.items.orEmpty() } }
    OpensTools(tools, session.summary.cwd, calls) {
        LazyColumn(modifier.fillMaxWidth().padding(horizontal = 16.dp), state, reverseLayout = true, verticalArrangement = Arrangement.spacedBy(12.dp, Alignment.Bottom)) {
            items(log.entries.asReversed(), { it.id }) { entry ->
                when (entry) {
                    is TimelineEntry.Tools -> ToolGroup(entry.items, session.summary.cwd, host)
                    is TimelineEntry.Item -> when (val kind = entry.item.kind) {
                        is TimelineItem.User -> Told(kind.text)
                        else -> TimelineRow(entry.item, host)
                    }
                    // It has none of these.
                    is TimelineEntry.Notice, is TimelineEntry.Folded -> {}
                }
            }
            if (log.items.isEmpty()) item("empty") { Quiet(if (task.running) tr("It hasn't written anything yet.") else tr("It wrote nothing.")) }
            if (log.earlier) {
                item("earlier") {
                    SmallButton(tr("Show Earlier"), !reading && host.online) {
                        reading = true
                        scope.launch {
                            try {
                                tasks.readLog(task, Part.EARLIER)
                            } finally {
                                reading = false
                            }
                        }
                    }
                }
            }
        }
    }
}

/** What a subagent was told: its first lines, and all of it once tapped. */
@Composable
private fun Told(text: String) {
    var open by rememberSaveable { mutableStateOf(false) }
    Surface(Modifier.fillMaxWidth(), MaterialTheme.shapes.medium, MaterialTheme.colorScheme.surfaceContainer) {
        Column(Modifier.clickable { open = !open }.padding(12.dp), Arrangement.spacedBy(6.dp)) {
            Quiet(tr("Instruction"))
            Text(text, maxLines = if (open) Int.MAX_VALUE else 5, overflow = Ellipsis, style = MaterialTheme.typography.bodyMedium)
        }
    }
}

@Composable
private fun Output(read: Read?, running: Boolean, online: Boolean) {
    when (read) {
        null -> if (online) Spinner(28.dp)
        is Read.Output -> when {
            read.output.binary -> Quiet(tr("What it wrote isn't text."))
            read.output.text.isEmpty() -> Quiet(if (running) tr("It hasn't written anything yet.") else tr("It wrote nothing."))
            else -> {
                if (read.output.truncated) Quiet(tr("Only the end is shown."))
                Block(tr("Output"), read.output.text)
            }
        }
        Read.None -> Quiet(tr("What it wrote wasn't kept."))
        else -> Quiet(tr("Its output can't be read now."))
    }
}

/** Text as it was written, wrapped. */
@Composable
private fun Block(title: String, text: String) =
    Surface(Modifier.fillMaxWidth(), MaterialTheme.shapes.medium, MaterialTheme.colorScheme.surfaceContainer) {
        Column(Modifier.padding(12.dp), Arrangement.spacedBy(6.dp)) {
            Quiet(title)
            SelectionContainer { Text(text, style = MaterialTheme.typography.bodySmall.mono) }
        }
    }

/** Stop, or Cancel Schedule, under what it does. */
@Composable
private fun Actions(
    host: HostConnection,
    tasks: BackgroundTasks,
    task: SessionTask,
    close: () -> Unit,
    failed: (JsonElement?) -> Unit,
) {
    val cancel = task.cancel
    if (!task.canStop && cancel == null) return
    val ending = task.id in tasks.ending
    var asking by remember { mutableStateOf(false) }
    /** What the Mac said of a cancel still to come. */
    var said by remember { mutableStateOf<MacText?>(null) }

    fun end() {
        main.launch {
            if (task.kind != Kind.SCHEDULE) return@launch failed(tasks.stop(listOf(task)))
            val (answer, problem) = tasks.cancel(task)
            when {
                problem != null -> failed(problem)
                // It goes on in the session.
                cancel == "ask" -> close()
                else -> {
                    said = answer
                    // Still there after a while, it can be tried again.
                    delay(10_000)
                    if (answer?.code != "schedule_after_turn") said = null
                }
            }
        }
    }
    Column(Modifier.fillMaxWidth().padding(16.dp), Arrangement.spacedBy(8.dp)) {
        (said?.userText ?: task.effect)?.let { Quiet(it, Modifier.fillMaxWidth()) }
        OutlinedButton(
            { if (task.asks) asking = true else end() }, Modifier.fillMaxWidth(),
            !ending && said == null && host.online, colors = ButtonDefaults.outlinedButtonColors(contentColor = signals.bad),
        ) { if (ending) Spinner() else Text(if (cancel == null) tr("Stop") else tr("Cancel Schedule")) }
    }
    if (asking) {
        Confirm(
            task.question, if (cancel != null) "" else task.effect.orEmpty(), if (cancel != null) tr("Cancel All") else tr("Stop"),
            onDismiss = { asking = false }, onConfirm = ::end,
        )
    }
}
