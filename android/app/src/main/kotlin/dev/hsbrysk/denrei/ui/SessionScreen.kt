package dev.hsbrysk.denrei.ui

import android.content.Context
import android.content.Intent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.ArrowDownward
import androidx.compose.material.icons.filled.Computer
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.Edit
import androidx.compose.material.icons.filled.Forum
import androidx.compose.material.icons.filled.Layers
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.PanTool
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Schedule
import androidx.compose.material.icons.filled.Update
import androidx.compose.material.icons.outlined.Cancel
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SmallFloatingActionButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.core.content.FileProvider
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect
import dev.hsbrysk.denrei.core.Headset
import dev.hsbrysk.denrei.core.ReplyReader
import dev.hsbrysk.denrei.model.Activity
import dev.hsbrysk.denrei.model.Agent
import dev.hsbrysk.denrei.model.ApprovalRequest
import dev.hsbrysk.denrei.model.CommandFailed
import dev.hsbrysk.denrei.model.Delivery
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.LaunchCandidate
import dev.hsbrysk.denrei.model.LaunchRefusal
import dev.hsbrysk.denrei.model.LaunchRequest
import dev.hsbrysk.denrei.model.LaunchSettings
import dev.hsbrysk.denrei.model.Level
import dev.hsbrysk.denrei.model.Op
import dev.hsbrysk.denrei.model.PendingPrompt
import dev.hsbrysk.denrei.model.Section
import dev.hsbrysk.denrei.model.SessionExport
import dev.hsbrysk.denrei.model.SessionModel
import dev.hsbrysk.denrei.model.SlashCommand
import dev.hsbrysk.denrei.model.TimelineEntry
import dev.hsbrysk.denrei.model.TimelineItem
import dev.hsbrysk.denrei.model.Trouble
import dev.hsbrysk.denrei.model.appending
import dev.hsbrysk.denrei.model.elsewhere
import dev.hsbrysk.denrei.model.fileName
import dev.hsbrysk.denrei.model.main
import dev.hsbrysk.denrei.model.str
import dev.hsbrysk.denrei.model.strings
import dev.hsbrysk.denrei.model.userText
import dev.hsbrysk.denrei.tr
import java.io.File
import java.time.LocalDate
import java.util.UUID
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/** What can be open over a session. */
private enum class Over { SETTINGS, MODES, TASKS, SIDE, RESUME, ON_MAC }

/** What the screen asks before it is done. */
private sealed interface Question {
    data class Compact(val args: String) : Question

    /** With the End that goes with it, as the question came up. */
    data class Renew(val end: Op, val args: String) : Question

    data object Plan : Question

    data object Rename : Question

    data class End(val end: Op) : Question

    data class StopAtMac(val stop: Op) : Question
}

/** What a session's screen does, and what it asks and says while it does. */
private class SessionUi(val host: HostConnection, val session: SessionModel, val screens: Screens, val shell: Shell) {
    var over by mutableStateOf<Over?>(null)
    var question by mutableStateOf<Question?>(null)
    var error by mutableStateOf<String?>(null)
    var toast by mutableStateOf<String?>(null)
    private val context: Context get() = shell.activity

    fun send(op: Op, kind: LaunchRefusal.Kind? = null, quiet: Boolean = false) {
        main.launch {
            try {
                val said = host.send(op).message
                // A stop with nothing to stop, or one already under way, says so.
                if (!quiet && said != null) session.notice(said.userText)
            } catch (e: Trouble) {
                error = kind?.let { LaunchRefusal.text(e, it) } ?: e.userText
            }
        }
    }

    fun stop() {
        if (session.stopsAtMac) question = Question.StopAtMac(session.stop) else send(session.stop)
    }

    fun end() {
        val end = host.endCommand(session)
        if (session.may.endAsks) question = Question.End(end) else end(end)
    }

    fun end(op: Op) = send(op, LaunchRefusal.Kind.END, true)

    /** A slash command the app runs: its own, the session's settings, the Mac's, or a new session. */
    fun perform(command: SlashCommand, args: String) {
        if (command.isLocal) return local(command.name, args)
        when (command.run) {
            SlashCommand.Run.SETTINGS -> {
                // What follows /plan is an instruction: it stays, to be sent once the mode is Plan.
                if (command.name != "plan" || args.isEmpty()) session.draft = ""
                val blocked = session.may.settingsBlocked
                when {
                    command.name != "plan" -> over = Over.SETTINGS
                    session.summary.settings.mode == "plan" -> {
                        session.draft = args
                        toast = tr("This session is already in Plan mode.")
                    }
                    blocked != null -> error = blocked
                    else -> question = Question.Plan
                }
            }
            SlashCommand.Run.DAEMON -> when {
                command.name == "compact" -> question = Question.Compact(args)
                // A Mac without side chats: it needs the question.
                command.name == "btw" && args.isEmpty() -> session.draft = "/btw "
                else -> run(command.name, args)
            }
            SlashCommand.Run.NEW_SESSION -> {
                val end = host.endCommand(session)
                // A new worktree doesn't have what wasn't committed in this one.
                if (session.may.endAsks || session.may.freshWorktree) question = Question.Renew(end, args) else renew(end, args)
            }
            else -> {}
        }
    }

    private fun local(name: String, args: String) {
        session.draft = ""
        when (name) {
            "copy" -> {
                val reply = session.lastReply
                if (reply != null) context.copyText(reply)
                toast = if (reply != null) tr("Copied the last reply") else tr("There is no reply to copy yet.")
            }
            "export" -> export()
            "btw" -> {
                over = Over.SIDE
                // One at a time: while an answer is on its way, the question waits in the sheet.
                if (args.isNotEmpty()) host.askOrKeep(args, session)
            }
            "rename" -> if (args.isEmpty()) question = Question.Rename else rename(args)
        }
    }

    private fun export() {
        try {
            val directory = File(context.cacheDir, "export")
            // Shared before: whatever took it has it by now.
            directory.deleteRecursively()
            val file = File(directory, "${UUID.randomUUID()}/${SessionExport.fileName(session.title, LocalDate.now())}")
            file.parentFile!!.mkdirs()
            val s = session.summary
            file.writeText(SessionExport.markdown(session.title, s.agent, shortPath(s.cwd), session.items, System.currentTimeMillis()))
            val uri = FileProvider.getUriForFile(context, "${context.packageName}.files", file)
            val share = Intent(Intent.ACTION_SEND).setType("text/markdown").putExtra(Intent.EXTRA_STREAM, uri)
                .putExtra(Intent.EXTRA_TITLE, file.name).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            share.clipData = android.content.ClipData.newRawUri(null, uri)
            context.startActivity(Intent.createChooser(share, null))
        } catch (e: java.io.IOException) {
            error = tr("The conversation couldn't be exported: %@", e.localizedMessage.orEmpty())
        }
    }

    fun rename(name: String) = send(Op.sessionRename(session.id, name.trim()))

    /** Has the Mac run command [name]. What is written goes, and comes back if it fails. */
    fun run(name: String, args: String) {
        val id = session.sending(name, args)
        // What it says is a row of its own; a compaction shows as the session's state.
        if (name != "compact") session.runningNotice(name, id)
        main.launch {
            try {
                host.send(Op.sessionCommand(session.id, name, args), id)
                session.commandTaken(id)
            } catch (e: Trouble) {
                session.commandFailed(id, e is CommandFailed)
                error = e.userText
            }
        }
    }

    /**
     * Takes an instruction that waits out of the Mac's queue. Handed to the agent just before, it stands,
     * which its row shows.
     */
    fun cancel(prompt: PendingPrompt) {
        session.cancelBegan(prompt.commandId)
        main.launch {
            try {
                host.send(Op.promptCancel(session.id, prompt.commandId))
            } catch (e: Trouble) {
                if ((e as? CommandFailed)?.code != "not_found") error = e.userText
            } finally {
                session.cancelAnswered(prompt.commandId)
            }
        }
    }

    /** The mode, with the model and effort as they are; what happens next is a notice. */
    suspend fun apply(mode: String?) {
        val now = session.summary.settings
        val op = Op.launchSettings(session.id, now.copy(mode = mode), setOf(LaunchSettings.MODEL, LaunchSettings.EFFORT))
        session.settingsAnswered(host.send(op).message)
    }

    fun plan() {
        val written = session.draft
        main.launch {
            try {
                apply("plan")
                session.follows(written)?.let { session.draft = it }
            } catch (e: Trouble) {
                error = LaunchRefusal.text(e, LaunchRefusal.Kind.SETTINGS)
            }
        }
    }

    /**
     * Launches a new session in this one's place with its settings, and ends this one once that has
     * started: one that can't be launched costs nothing. [args], what follows the command, and the
     * composer's images go to the new one's composer then: as they are by then while the command is
     * still there, and as they were if something else is written in its place.
     */
    fun renew(end: Op, args: String) {
        val s = session.summary
        val (path, worktree) = session.may.run { freshPath to freshWorktree }
        val request = LaunchRequest(
            s.agent, LaunchCandidate(fileName(path), path, 0, worktree), worktree = worktree, settings = s.settings,
        )
        // Alone there: something may have come after it since it was asked about, shared from another app.
        if (args.isEmpty() && session.draft.startsWith("/") && session.follows(session.draft) == "") session.draft = ""
        val (written, images) = session.draft to session.images.chips.map { it.id }.toSet()
        main.launch {
            var ended = false
            try {
                val id = try {
                    host.launch(request)
                } catch (e: CommandFailed) {
                    if (e.code != "limit") throw e
                    // The list is full: this one makes room.
                    host.send(end)
                    ended = true
                    host.launch(request)
                }
                if (screens.shows(host, session.id)) screens.launch(host, id)
                when (host.started(id)) {
                    true -> try {
                        val now = session.follows(written)
                        if (now != null) session.draft = ""
                        host.launching.giveDraft(now ?: args, id, session.images, images.takeIf { now == null })
                        if (!ended) host.send(end)
                    } catch (e: Trouble) {
                        // This session's screen is gone: it says so when it is opened.
                        session.notice(LaunchRefusal.words(e, LaunchRefusal.Kind.END), Level.WARN)
                    }
                    false -> {}
                    null -> if (!ended) session.notice(tr("This session is still open: the new one hadn't started after two minutes."))
                }
            } catch (e: Trouble) {
                error = LaunchRefusal.text(e, LaunchRefusal.Kind.START)
            }
        }
    }

    /** Whether the answer was taken up. Bound to what the card showed: a request that changed is refused. */
    suspend fun decide(approval: ApprovalRequest, decision: String, reason: String?): Boolean {
        val lock = shell.lock
        if (lock.locked || !lock.confirmApproval(shell.activity) || lock.locked) return false
        // That took a while: the connection may have dropped, or it was answered meanwhile. Then
        // nothing is sent, and the card shows what is current.
        if (!host.online || !session.canAnswer(approval)) return false
        try {
            // For example: allowed once, because no session-wide rule could be made.
            host.send(Op.approvalDecide(session.id, approval.n, decision, reason, approval.digest)).message
                ?.let { session.notice(it.userText) }
        } catch (e: Trouble) {
            if ((e as? CommandFailed)?.code != "changed") {
                error = e.userText
                return true
            }
            // The Mac hands it back at once, most of the time; otherwise it comes again as it is now.
            // Nothing is sent again either way.
            for (i in 0 until 20) if (session.approval?.n == approval.n) delay(150)
            error = if (session.approval?.n == approval.n) {
                tr("This request changed; look at it again.")
            } else {
                tr("This request changed, and is no longer waiting here.")
            }
        }
        return true
    }
}

/** One session: its timeline, the open approval and the composer (docs/spec/07-ios-app.md#session). */
@Composable
fun SessionScreen(host: HostConnection, session: SessionModel, screens: Screens) {
    val shell = LocalShell.current
    val preferences = shell.preferences
    val context = LocalContext.current
    val ui = remember(session) { SessionUi(host, session, screens, shell) }
    val voice = rememberDictation { session.draft = session.draft.appending(it) }
    val composer = remember(session) {
        ComposerState(host, session, voice, shell.activity, shell.lock).also { it.perform = ui::perform }
    }
    val reader = remember { ReplyReader(context.applicationContext) }
    val live = session.section != Section.ENDED

    SeenSession(host.id, session.id)
    DisposableEffect(session) {
        composer.shown = true
        onDispose {
            composer.shown = false
            reader.close()
        }
    }
    LifecycleEventEffect(Lifecycle.Event.ON_STOP) { reader.stop() }
    LaunchedEffect(host.online) {
        // Words of the session's project, for dictation.
        if (!host.online || voice.vocabulary.isNotEmpty()) return@LaunchedEffect
        try {
            voice.vocabulary = host.send(Op.vocabGet(session = session.id)).data?.strings("terms").orEmpty()
        } catch (_: Trouble) {
        }
    }
    LaunchedEffect(host.online, live) {
        // Whether the Mac resumes this agent's conversations, once it could be resumed.
        val agent = session.summary.agent
        if (host.online && !live && session.may.conversation != null && host.asksAgain(agent)) host.loadModels(agent)
    }
    LaunchedEffect(live, ui.over) {
        // Ended, nothing more is read or heard; and the side chat has a mic of its own.
        if (!live || ui.over == Over.SIDE) {
            reader.stop()
            voice.interrupt()
        }
    }
    LaunchedEffect(voice.active) { if (voice.active) reader.stop() }
    val before = remember(session) { session.latestReply }
    LaunchedEffect(session.latestReply) {
        val reply = session.latestReply ?: return@LaunchedEffect
        val front = shell.activity.lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED)
        if (reply == before || !live || !preferences.readAloud || !front || voice.active || ui.over == Over.SIDE) return@LaunchedEffect
        reader.finished = {
            // Hands-free: with headphones, listens again for the next instruction.
            if (preferences.handsFree && Headset.connected(context) && composer.shown) composer.listen(preferences.voiceLanguage)
        }
        reader.read(reply.second)
    }
    LaunchedEffect(session.copy.opened) {
        // The copy takes this session's place on the screen.
        val id = session.copy.opened ?: return@LaunchedEffect
        session.copy.openedSeen()
        screens.launch(host, id)
    }

    Screen({ Title(host, session) }, screens::back, { Overflow(ui) }) { padding ->
        BoxWithConstraints(Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding).imePadding()) {
            val room = maxHeight
            Column(Modifier.fillMaxSize()) {
                Timeline(ui, composer, Modifier.weight(1f))
                Bottom(ui, composer, room)
            }
            ui.toast?.let { Toast(it, Modifier.align(Alignment.TopCenter)) { ui.toast = null } }
        }
    }
    Overs(ui, voice.vocabulary)
    Questions(ui)
}

@Composable
private fun Title(host: HostConnection, session: SessionModel) {
    val s = session.summary
    val name = Agent.name(s.agent)
    val under = if (host.online) {
        val (path, worktree) = SessionModel.home(s.cwd)
        listOfNotNull(name, s.placeText, shortPath(path), tr("Worktree").takeIf { worktree }).joinToString(" · ")
    } else {
        "$name · ${ConnectionText.title(host)}"
    }
    val spoken = session.title + ", " + under
    Column(Modifier.clearAndSetSemantics { contentDescription = spoken }) {
        Text(session.title, maxLines = 1, overflow = Ellipsis, style = MaterialTheme.typography.titleMedium)
        Text(
            under, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1,
            overflow = TextOverflow.MiddleEllipsis, style = MaterialTheme.typography.bodySmall,
        )
    }
}

@Composable
private fun Overflow(ui: SessionUi) {
    val (host, session) = ui.host to ui.session
    val context = LocalContext.current
    var open by remember { mutableStateOf(false) }

    @Composable
    fun Item(text: String, icon: ImageVector, destructive: Boolean = false, enabled: Boolean = true, action: () -> Unit) =
        MenuItem(text, icon, destructive, enabled) {
            open = false
            action()
        }
    Box {
        IconButton({ open = true }) { Icon(Icons.Default.MoreVert, tr("More")) }
        DropdownMenu(open, { open = false }) {
            if (session.side.offered && session.section != Section.ENDED) {
                Item(tr("Side Chat"), Icons.Default.Forum) { ui.over = Over.SIDE }
            }
            val running = session.tasks.count { it.running }
            Item(if (running > 0) tr("Background Tasks (%lld)", running) else tr("Background Tasks"), Icons.Default.Layers) { ui.over = Over.TASKS }
            if (session.may.command != null) Item(tr("Open on Mac"), Icons.Default.Computer) { ui.over = Over.ON_MAC }
            Item(tr("Rename"), Icons.Default.Edit, enabled = host.online) { ui.question = Question.Rename }
            Item(tr("Copy Path"), Icons.Default.ContentCopy) { context.copyText(session.summary.cwd) }
            if (session.may.resume) Item(tr("Resume"), Icons.Default.Refresh, enabled = host.online) { ui.over = Over.RESUME }
            if (session.may.end) Item(tr("End Session"), Icons.Outlined.Cancel, true, host.online, ui::end)
        }
    }
}

@Composable
private fun Timeline(ui: SessionUi, composer: ComposerState, modifier: Modifier) {
    val tools = rememberOpenTools(ui.session.id)
    OpensTools(tools, ui.session.summary.cwd, { ui.session.items }) { Timeline(ui, composer, tools, modifier) }
}

@Composable
private fun Timeline(ui: SessionUi, composer: ComposerState, tools: OpenTools, modifier: Modifier) {
    val (host, session) = ui.host to ui.session
    val cwd = session.summary.cwd
    var folds by rememberSaveable { mutableStateOf(listOf<String>()) }
    // Not as the screen is composed: what changes then is lost if that is given up.
    LaunchedEffect(session) { snapshotFlow { tools.rows + folds }.collect(session::opens) }
    val entries by remember(session) { derivedStateOf { session.entries.distinctBy { it.id }.asReversed() } }
    // Only the latest instruction says it was delivered.
    val latest by remember(session) {
        derivedStateOf { if (session.pending.isEmpty()) session.items.lastOrNull { (it.kind as? TimelineItem.User)?.fromDevice == true }?.id else null }
    }
    val list = rememberLazyListState()
    val focus = LocalFocusManager.current
    val pending = session.pending
    val follower = rememberFollower(list, listOf(entries.firstOrNull()?.id, session.items.lastOrNull(), pending.map { it.commandId }), pending.lastOrNull { it.delivery == Delivery.Sending }?.commandId ?: "")
    // The keyboard goes as the timeline is scrolled, or tapped.
    LaunchedEffect(list.isScrollInProgress) { if (list.isScrollInProgress) focus.clearFocus() }
    val scope = rememberCoroutineScope()
    Box(modifier.fillMaxWidth()) {
        LazyColumn(
            Modifier.fillMaxSize().pointerInput(Unit) { detectTapGestures { focus.clearFocus() } }, list,
            PaddingValues(sideMargin, 16.dp), reverseLayout = true, verticalArrangement = Arrangement.spacedBy(blockSpace, Alignment.Bottom),
        ) {
            items(pending.asReversed(), { "pending-" + it.commandId }) {
                val cancel = { ui.cancel(it) }.takeIf { _ -> session.cancelsPrompts && it.delivery is Delivery.Queued }
                UserBubble(
                    it.text, true, it.delivery, host, images = it.images, command = it.command, agent = session.summary.agent,
                    canCancel = host.online && it.commandId !in session.cancelling, cancel = cancel,
                )
            }
            items(entries, { it.id }, { it::class }) { entry ->
                when (entry) {
                    is TimelineEntry.Item -> {
                        val item = entry.item
                        val kind = item.kind
                        if (kind is TimelineItem.User) {
                            UserBubble(
                                kind.text, kind.fromDevice, item.delivery, host, kind.attachments, 0, item.command,
                                session.summary.agent, item.id == latest, item.failure,
                                canResend = composer.online && composer.pristine,
                            ) { session.requestResend(item) }
                        } else {
                            TimelineRow(item, host)
                        }
                    }
                    is TimelineEntry.Notice -> {
                        val notice = entry.item.kind as TimelineItem.Notice
                        val step = entry.item.next
                        if (step != null) NoticeCard(step, notice.text) else NoticeRow(notice, entry.times)
                    }
                    is TimelineEntry.Tools -> ToolGroup(entry.items, cwd, host)
                    is TimelineEntry.Folded -> FoldedTools(entry.fold, cwd, host, entry.id in folds) {
                        if (entry.id in folds) {
                            folds = folds - entry.id
                            // Closed with it: open, they would keep it from folding.
                            tools.rows -= entry.fold.items.map { it.id }.toSet()
                        } else {
                            folds = folds + entry.id
                        }
                    }
                }
            }
            if (entries.isEmpty() && pending.isEmpty()) {
                item("empty") {
                    Text(
                        tr("Instructions and replies show here."), Modifier.fillMaxWidth().padding(vertical = 32.dp),
                        MaterialTheme.colorScheme.onSurfaceVariant, textAlign = TextAlign.Center, style = MaterialTheme.typography.bodyMedium,
                    )
                }
            }
        }
        AnimatedVisibility(!follower.follows, Modifier.align(Alignment.BottomCenter), fadeIn(), fadeOut()) {
            SmallFloatingActionButton(
                { scope.launch { follower.toEnd() } }, Modifier.padding(8.dp), CircleShape,
                MaterialTheme.colorScheme.surfaceContainerHigh, MaterialTheme.colorScheme.onSurface,
            ) { Icon(Icons.Default.ArrowDownward, tr("Go to the End")) }
        }
    }
}

/** What is pinned under the timeline. */
@Composable
private fun Bottom(ui: SessionUi, composer: ComposerState, room: Dp) = Column(Modifier.fillMaxWidth()) {
    val (host, session) = ui.host to ui.session
    val s = session.summary
    session.approval?.let { approval ->
        androidx.compose.runtime.key(approval.n) {
            ApprovalCard(session, approval, s.agent, s.cwd, host.online && session.approvalActionable, room - 170.dp, s.turnAtMac) { decision, reason ->
                ui.decide(approval, decision, reason)
            }
        }
    }
    if (session.side.unread) {
        FilledTonalButton({
            session.side.openUnread()
            ui.over = Over.SIDE
        }, Modifier.align(Alignment.CenterHorizontally)) { Text(tr("Answered in Side Chat")) }
    }
    StatusLine(host, session) { ui.over = Over.TASKS }
    val mac = session.elsewhere
    if (session.may.openAtMac && s.rc) AtMacBanner(host, session)
    if (mac != null) ElsewhereBanner(host, session, mac, composer.voice.active) else if (session.may.archived) ArchivedBanner(host, session)
    if (session.may.resume) {
        if (session.draft.isNotBlank() || !session.images.isEmpty) Unsent(session, host)
        BigButton(tr("Resume"), host.online) { ui.over = Over.RESUME }
    } else {
        Composer(composer, room - 180.dp, { ui.over = Over.SETTINGS }, { ui.over = Over.MODES }, ui::stop)
    }
}

/** What the session does now, in one line, or why nothing can be sent. Absent with nothing to say. */
@Composable
private fun StatusLine(host: HostConnection, session: SessionModel, showTasks: () -> Unit) {
    val model = LocalShell.current.model
    val s = session.summary
    val tasks = session.tasks
    val running = tasks.count { it.running }
    val activity = session.activity
    val outdated = host.outdated
    val spin = @Composable { Spinner(14.dp) }
    val icon = @Composable { of: ImageVector -> Icon(of, null, Modifier.size(16.dp)) }
    when {
        outdated != null && !host.online -> Line(host.update(outdated), { icon(Icons.Default.Update) })
        !host.online -> Line(
            ConnectionText.detail(host, model) ?: ConnectionText.title(host),
            { Box(Modifier.size(8.dp).background(stateColor(host.state), CircleShape)) },
        )
        session.section == Section.ENDED -> Line(session.may.endedSays.orEmpty())
        s.restarting -> Line(
            if (s.restartReason == "compact") tr("Compacting the conversation…") else tr("Restarting with the new settings…"), spin,
        )
        activity != null && !(activity == Activity.Approval && session.approval != null && tasks.isEmpty()) -> {
            val since = session.activitySince
            val more = listOfNotNull(
                since?.let { Activity.elapsed((now(1000) - it) / 1000) }, if (tasks.isNotEmpty()) tr("· %lld more", tasks.size) else null,
            ).joinToString(" ")
            val waits = activity == Activity.Approval || activity == Activity.WaitingAtMac
            Line(
                activity.text, { if (waits) icon(Icons.Default.PanTool) else Dots() }, more,
                activity.spoken + if (tasks.isNotEmpty()) ", " + tr("%lld running in the background", running) else "",
                showTasks.takeIf { tasks.isNotEmpty() },
            )
        }
        tasks.isEmpty() -> {}
        running == 0 -> Line(tr("%lld scheduled", tasks.size), { icon(Icons.Default.Schedule) }, onClick = showTasks)
        // A Stop ends the turn, and leaves these.
        session.turnStopped -> Line(tr("%lld still running in the background", running), { icon(Icons.Default.Layers) }, onClick = showTasks)
        else -> Line(tr("%lld running in the background", running), { icon(Icons.Default.Layers) }, onClick = showTasks)
    }
}

@Composable
private fun Line(
    text: String,
    mark: @Composable () -> Unit = {},
    more: String = "",
    spoken: String = text,
    onClick: (() -> Unit)? = null,
) = Row(
    Modifier.fillMaxWidth().then(if (onClick != null) Modifier.tappable(onClick) else Modifier)
        .clearAndSetSemantics { contentDescription = spoken }.padding(horizontal = sideMargin, vertical = 6.dp),
    Arrangement.spacedBy(8.dp), Alignment.CenterVertically,
) {
    val quiet = MaterialTheme.colorScheme.onSurfaceVariant
    val style = MaterialTheme.typography.bodySmall
    mark()
    Text(
        text, Modifier.weight(1f, false), quiet, maxLines = if (more.isEmpty()) 2 else 1,
        overflow = if (more.isEmpty()) Ellipsis else TextOverflow.MiddleEllipsis, style = style,
    )
    if (more.isNotEmpty()) Text(more, color = quiet, maxLines = 1, style = style)
    if (onClick != null) Icon(Icons.AutoMirrored.Default.KeyboardArrowRight, null, Modifier.size(16.dp), MaterialTheme.colorScheme.outline)
}

/** Three dots, one brighter in turn. */
@Composable
private fun Dots() {
    val lit = (now(400) / 400 % 3).toInt()
    Row(Modifier, Arrangement.spacedBy(3.dp)) {
        for (i in 0..2) Box(Modifier.size(5.dp).alpha(if (i == lit) 1f else 0.35f).background(MaterialTheme.colorScheme.onSurfaceVariant, CircleShape))
    }
}

@Composable
private fun Toast(text: String, modifier: Modifier, over: () -> Unit) {
    LaunchedEffect(text) {
        delay(2000)
        over()
    }
    androidx.compose.material3.Surface(
        modifier.padding(top = 8.dp), CircleShape, MaterialTheme.colorScheme.inverseSurface, shadowElevation = 4.dp,
    ) { Text(text, Modifier.padding(horizontal = 16.dp, vertical = 10.dp), style = MaterialTheme.typography.bodyMedium) }
}

@Composable
private fun Overs(ui: SessionUi, vocabulary: List<String>) {
    val (host, session) = ui.host to ui.session
    val close = { ui.over = null }
    when (ui.over) {
        null -> {}
        Over.SETTINGS -> SessionSettingsSheet(host, session, close)
        Over.MODES -> ModeSheet(host, session, close, ui::apply)
        Over.TASKS -> TasksSheet(host, session, close)
        Over.SIDE -> SideChatSheet(host, session, vocabulary, close)
        Over.RESUME -> ResumeSheet(host, session, { ui.screens.launch(host, it) }, close)
        Over.ON_MAC -> OpenOnMacSheet(host, session, close)
    }
}

@Composable
private fun Questions(ui: SessionUi) {
    val (host, session) = ui.host to ui.session
    val codex = session.summary.agent == Agent.CODEX
    val inPlace = session.may.settingsAnytime
    val close = { ui.question = null }
    when (val asked = ui.question) {
        null -> {}
        is Question.Compact -> Confirm(
            tr("Compact the conversation?"),
            when {
                codex -> tr("Codex goes on with a summary of the conversation so far in place of it.")
                inPlace -> tr("Claude Code goes on with a summary of the conversation so far in place of it.")
                else -> tr("Claude Code restarts with a summary of the conversation so far in place of it.")
            },
            tr("Compact"), false, close,
        ) { ui.run("compact", asked.args) }
        is Question.Renew -> Confirm(
            tr("End this session and start a new one here?"),
            session.may.endSays + "\n" + if (session.may.freshWorktree) {
                tr("A new session starts in a new worktree of the same repository, with the same settings. Changes that aren't committed stay in the old one.")
            } else {
                tr("A new session starts in the same directory with the same settings.")
            },
            tr("End and Start New"), onDismiss = close,
        ) { ui.renew(asked.end, asked.args) }
        Question.Plan -> Confirm(
            tr("Switch to Plan mode?"),
            when {
                codex -> tr("Codex is in Plan mode from its next turn, with the same model and effort. It proposes a plan before it changes anything.")
                session.may.openAtMac -> tr("Claude Code is in Plan mode once the conversation goes on here, with the same model and effort. It plans, and asks before it changes anything.")
                inPlace -> tr("Claude Code switches to Plan mode at once, with the same model and effort. It plans, and asks before it changes anything.")
                else -> tr("Claude Code restarts in Plan mode, with the same model and effort. It plans, and asks before it changes anything.")
            },
            tr("Switch to Plan Mode"), false, close, ui::plan,
        )
        Question.Rename -> AskText(tr("Rename"), tr("Label"), session.title, tr("Rename"), close, ui::rename)
        is Question.End -> Confirm(tr("End this session?"), session.may.endSays, tr("End"), onDismiss = close) { ui.end(asked.end) }
        is Question.StopAtMac -> Confirm(
            tr("Stop what runs at the Mac?"), tr("This turn was started in a terminal at the Mac."), tr("Stop"), onDismiss = close,
        ) { ui.send(asked.stop) }
    }
    ui.error?.let { Told(tr("Couldn't do that"), it) { ui.error = null } }
    session.copy.error?.let { Told(tr("Couldn't make a copy"), it, session.copy::errorSeen) }
}
