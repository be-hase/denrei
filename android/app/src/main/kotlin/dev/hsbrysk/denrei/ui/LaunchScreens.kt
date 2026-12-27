package dev.hsbrysk.denrei.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.Computer
import androidx.compose.material.icons.filled.Folder
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.StopCircle
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.Lifecycle
import dev.hsbrysk.denrei.model.Agent
import dev.hsbrysk.denrei.model.AtMac
import dev.hsbrysk.denrei.model.Attempts
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.Launch
import dev.hsbrysk.denrei.model.LaunchForm
import dev.hsbrysk.denrei.model.LaunchRefusal
import dev.hsbrysk.denrei.model.LaunchSettings
import dev.hsbrysk.denrei.model.MacText
import dev.hsbrysk.denrei.model.Modes
import dev.hsbrysk.denrei.model.Op
import dev.hsbrysk.denrei.model.PastConversation
import dev.hsbrysk.denrei.model.PastList
import dev.hsbrysk.denrei.model.ResumeHold
import dev.hsbrysk.denrei.model.Section
import dev.hsbrysk.denrei.model.SessionModel
import dev.hsbrysk.denrei.model.SessionSummary
import dev.hsbrysk.denrei.model.SettingsDraft
import dev.hsbrysk.denrei.model.TakeOver
import dev.hsbrysk.denrei.model.Trouble
import dev.hsbrysk.denrei.model.appending
import dev.hsbrysk.denrei.model.atMac
import dev.hsbrysk.denrei.model.atMacLabel
import dev.hsbrysk.denrei.model.conversationId
import dev.hsbrysk.denrei.model.effortName
import dev.hsbrysk.denrei.model.endAsks
import dev.hsbrysk.denrei.model.endable
import dev.hsbrysk.denrei.model.fileName
import dev.hsbrysk.denrei.model.main
import dev.hsbrysk.denrei.model.maybeOpenAtMac
import dev.hsbrysk.denrei.model.openAtMac
import dev.hsbrysk.denrei.model.resumeRequest
import dev.hsbrysk.denrei.model.resumeSettings
import dev.hsbrysk.denrei.model.section
import dev.hsbrysk.denrei.model.settingsBlocked
import dev.hsbrysk.denrei.model.staysAtMac
import dev.hsbrysk.denrei.model.stopFailed
import dev.hsbrysk.denrei.model.takesSettingsAnytime
import dev.hsbrysk.denrei.model.userText
import dev.hsbrysk.denrei.tr
import java.text.Collator
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/** Starts an agent on the Mac in one of its recent directories (docs/spec/07-ios-app.md#new-session). */
@Composable
fun NewSessionSheet(host: HostConnection, launched: (String) -> Unit, open: (String) -> Unit, onDismiss: () -> Unit) {
    val preferences = LocalShell.current.preferences
    val form = remember { host.form as? LaunchForm ?: LaunchForm(host, preferences).also { host.form = it } }
    val scope = rememberCoroutineScope()
    var picking by remember { mutableStateOf(false) }
    var settings by remember { mutableStateOf(false) }
    val launching = host.launching

    LaunchedEffect(form.launched) {
        form.launched?.let {
            onDismiss()
            launched(it)
        }
    }
    LaunchedEffect(form.generation, host.online) {
        if (form.candidates.isNotEmpty() || form.loading) return@LaunchedEffect
        // Typing: a pause before asking the Mac.
        if (form.query.isNotEmpty()) delay(300)
        form.load(false)
    }
    LaunchedEffect(form.agent, host.online) { if (host.online) host.loadModels(form.agent) }
    // What it runs with when nothing is chosen, wherever and in the directory picked.
    LaunchedEffect(form.agent, host.online) { host.loadDefaults(form.agent) }
    LaunchedEffect(form.agent, form.selected?.path, host.online) { form.selected?.let { host.loadDefaults(form.agent, it.path) } }
    LaunchedEffect(form.agent, form.selected?.path, host.online, form.agent in host.resumes) {
        if (host.online) form.loadHistory(false)
    }
    val settled = launching.settled
    LaunchedEffect(settled, form.launching, settled?.launch in host.launches, host.sessions.size) { settled?.let(form::show) }

    fun close() {
        form.cancel()
        onDismiss()
    }

    FullSheet(
        tr("New Session"), ::close, !form.launching,
        actions = {
            if (form.launching) {
                Spinner(22.dp, Modifier.padding(end = 20.dp))
            } else {
                Button(form::launch, Modifier.padding(end = 12.dp), form.ready) { Text(if (form.opens) tr("Open") else tr("Launch")) }
            }
        },
    ) { padding ->
        LazyColumn(Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding).imePadding(), contentPadding = PaddingValues(bottom = 32.dp)) {
            if (!host.online) item("offline") { Footnote(tr("Launches are sent only while connected to the Mac.")) }
            launching.unanswered?.let { item("unanswered") { Unanswered(host, form) } }
            item("agent") {
                SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth().padding(16.dp)) {
                    Agent.all.forEachIndexed { i, agent ->
                        SegmentedButton(
                            form.agent == agent, { form.pick(agent) }, SegmentedButtonDefaults.itemShape(i, Agent.all.size),
                            enabled = !form.locked,
                        ) { Text(Agent.name(agent)) }
                    }
                }
            }
            item("prompt") {
                SectionTitle(tr("First prompt"))
                Column(Modifier.padding(horizontal = 16.dp)) {
                    OutlinedTextField(
                        form.prompt, { form.prompt = it }, Modifier.fillMaxWidth(), !form.locked,
                        placeholder = { Text(tr("What should it do?")) }, minLines = 3, maxLines = 10,
                    )
                    ImageChips(form.images, form.locked)
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        AddImages(form.images, !form.locked)
                        Spacer(Modifier.weight(1f))
                        DictationButton(!form.locked) { form.prompt = form.prompt.appending(it) }
                    }
                }
            }
            item("choices") {
                Group {
                    val picked = form.picked
                    if (form.showsHistory) {
                        ValueRow(tr("Conversation"), picked?.let(::nameOf) ?: tr("New Conversation"), !form.locked) { picking = true }
                    }
                    if (form.selected?.git == true && picked == null) {
                        SwitchRow(tr("Worktree"), form.worktree, !form.locked, form::setWorktree)
                    }
                    ValueRow(
                        if (form.draft.modes.isEmpty()) tr("Model and Effort") else tr("Model and Permissions"), form.draft.summary,
                        !form.locked,
                    ) { settings = true }
                }
                val mac = form.picked?.mac
                if (mac?.opens == true) {
                    ReadNote(mac, form.written)
                } else if (mac?.hold != null) {
                    Footnote(
                        if (mac.state == "idle") {
                            tr("It's open at the Mac. Launch closes it in the terminal there. Anything typed there but not sent is lost.")
                        } else {
                            tr("It's working at the Mac. Launch asks whether to wait for that.")
                        },
                    )
                }
                if (form.worktree && form.picked == null) Footnote(tr("Work in a new Git worktree instead of the directory itself."))
            }
            item("directory") {
                SectionTitle(tr("Directory"))
                OutlinedTextField(
                    form.query, form::search, Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp), !form.locked,
                    placeholder = { Text(tr("Search directories")) }, leadingIcon = { Icon(Icons.Default.Search, null) }, singleLine = true,
                    keyboardOptions = KeyboardOptions(KeyboardCapitalization.None, autoCorrectEnabled = false, imeAction = ImeAction.Search),
                )
                form.reloaded?.let { Footnote(it) }
            }
            items(form.candidates, { it.path }) { c ->
                val selected = c.path == form.selected?.path
                ListRow(
                    { form.pick(c) }, enabled = !form.locked,
                    leading = {
                        Icon(
                            if (selected) Icons.Default.CheckCircle else Icons.Default.Folder, null,
                            tint = if (selected) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    },
                    trailing = { if (c.lastUsed > 0) Ago(c.lastUsed) },
                ) {
                    Row(Modifier, Arrangement.spacedBy(6.dp), Alignment.CenterVertically) {
                        Text(c.name, Modifier.weight(1f, false), maxLines = 1, overflow = Ellipsis)
                        if (c.git) Text("Git", color = MaterialTheme.colorScheme.primary, style = MaterialTheme.typography.labelSmall)
                    }
                    Text(
                        c.path, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1,
                        overflow = androidx.compose.ui.text.style.TextOverflow.StartEllipsis, style = MaterialTheme.typography.bodySmall,
                    )
                }
            }
            item("end") {
                val error = form.loadError
                when {
                    form.loading -> Row(Modifier.fillMaxWidth().padding(16.dp), Arrangement.Center) { Spinner(24.dp) }
                    error != null -> {
                        Footnote(error)
                        SmallButton(tr("Try Again")) { form.restart() }
                    }
                    form.more -> SmallButton(tr("Load More")) { scope.launch { form.load(true) } }
                    form.candidates.isEmpty() -> Footnote(
                        if (form.query.isBlank()) {
                            tr("%@ hasn't been used in any directory on this Mac yet.", Agent.name(form.agent))
                        } else {
                            tr("No recent directory matches.")
                        },
                    )
                    else -> Footnote(tr("Directories %@ was used in, newest first.", Agent.name(form.agent)))
                }
            }
        }
    }

    if (settings) {
        FullSheet(if (form.draft.modes.isEmpty()) tr("Model and Effort") else tr("Model and Permissions"), { settings = false }) { padding ->
            Column(Modifier.padding(padding).verticalScroll(rememberScrollState())) { SettingsFields(form.draft) { form.draft = it } }
        }
    }
    if (picking) {
        ConversationPicker(
            form.past, form.picked,
            open = { c ->
                // It is in the list of sessions already: there, in place of this form.
                "${form.agent}:${c.id}".takeIf { id -> host.sessions[id]?.let { it.summary.section != Section.ENDED } == true }?.let { id ->
                    {
                        close()
                        open(id)
                    }
                }
            },
            { more, shows -> scope.launch { form.loadHistory(more, shows) } }, form::pick,
        ) { picking = false }
    }
    form.asking?.let { mac -> TakeOverQuestion(mac, { form.asking = null }, form::launch) }
    (launching.settled?.refusal ?: form.error)?.let { Told(tr("Couldn't launch"), it, form::acknowledge) }
}

@Composable
private fun Unanswered(host: HostConnection, form: LaunchForm) {
    val r = host.launching.unanswered?.request ?: return
    SectionTitle(tr("Not answered yet"))
    Group {
        Column(Modifier.padding(start = 16.dp, end = 16.dp, top = 12.dp), Arrangement.spacedBy(4.dp)) {
            val agent = Agent.name(r.agent)
            Text(if (r.worktree) tr("%@ in %@, in a new worktree", agent, r.candidate.name) else tr("%@ in %@", agent, r.candidate.name))
            if (r.resume != null) Quiet(if (r.copy) tr("Continues a past conversation in a copy") else tr("Resumes a past conversation"))
            if (!r.settings.isDefault) Quiet(SettingsDraft.summary(r.settings, r.agent, host.models[r.agent].orEmpty()))
            if (r.prompt.isNotEmpty()) Quiet(r.prompt, maxLines = 3)
        }
        if (form.editing) {
            SmallButton(tr("Send It as It Was"), !form.launching, onClick = form::sendAsItWas)
        } else {
            SmallButton(tr("Change the Request"), !form.launching, onClick = form::change)
        }
    }
    Footnote(
        if (form.editing) {
            tr("Launch sends the request as changed below; sent unchanged, it still won't start twice.")
        } else {
            tr("The Mac didn't answer this launch. Launch sends it again, so it won't start twice.")
        },
    )
}

// Past conversations

fun nameOf(conversation: PastConversation) = conversation.title ?: tr("Untitled conversation")

@Composable
private fun ConversationPicker(
    past: PastList,
    picked: PastConversation?,
    open: (PastConversation) -> (() -> Unit)?,
    load: (Boolean, (PastConversation) -> Boolean) -> Unit,
    pick: (PastConversation?) -> Unit,
    onDismiss: () -> Unit,
) = FullSheet(tr("Conversation"), onDismiss) { padding ->
    var query by remember { mutableStateOf("") }
    val words = query.trim().split(Regex("\\s+")).filter { it.isNotEmpty() }
    val matches = { c: PastConversation -> words.all { nameOf(c).contains(it, ignoreCase = true) } }
    LazyColumn(Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding).imePadding()) {
        item("search") {
            OutlinedTextField(
                query, { query = it }, Modifier.fillMaxWidth().padding(16.dp), placeholder = { Text(tr("Search conversations")) },
                leadingIcon = { Icon(Icons.Default.Search, null) }, singleLine = true,
            )
            if (words.isEmpty()) {
                Group {
                    PickRow(tr("New Conversation"), null, picked == null) {
                        pick(null)
                        onDismiss()
                    }
                }
                Footnote(tr("A past conversation goes on from where it ended, in its own directory."))
            }
        }
        for ((day, list) in past.list.filter(matches).groupBy { it.day() }.toSortedMap()) {
            item(day.name) {
                SectionTitle(
                    when (day) {
                        PastConversation.Day.TODAY -> tr("Today")
                        PastConversation.Day.YESTERDAY -> tr("Yesterday")
                        else -> tr("Earlier")
                    },
                )
            }
            items(list, { it.id }) { c ->
                // One in use in a session of the list: that is where it goes on.
                val shown = if (c.available) null else open(c)
                val state = if (c.atMac) atMacLabel(c.mac) else if (c.running) tr("In use") else null
                val time = c.updated?.let { ago(now(60_000) - it) }
                PickRow(nameOf(c), listOfNotNull(time, state).joinToString(" · "), picked?.id == c.id, enabled = c.available || shown != null) {
                    onDismiss()
                    if (shown != null) shown() else pick(c)
                }
            }
        }
        item("end") {
            val error = past.error
            when {
                past.loading -> Row(Modifier.fillMaxWidth().padding(16.dp), Arrangement.Center) { Spinner(24.dp) }
                error != null -> {
                    Footnote(error)
                    SmallButton(tr("Try Again")) { load(past.more, matches) }
                }
                past.more -> {
                    SmallButton(tr("Load More")) { load(true, matches) }
                    // The titles are searched here, not on the Mac.
                    if (words.isNotEmpty()) Footnote(tr("Only the conversations loaded so far are searched."))
                }
                past.list.none(matches) ->
                    Footnote(if (words.isEmpty()) tr("No past conversations in this directory.") else tr("No conversation matches."))
            }
        }
    }
}

// Settings of a launch

/** The model, the effort and the permission mode. [modeless]: the mode has a button of its own. */
@Composable
fun SettingsFields(draft: SettingsDraft, modeless: Boolean = false, enabled: Boolean = true, onChange: (SettingsDraft) -> Unit) {
    var older by remember { mutableStateOf(false) }

    @Composable
    fun Model(model: SettingsDraft.Model, name: String) =
        PickRow(name, null, draft.shownModel == model, enabled = enabled) { onChange(draft.pick(model)) }
    SectionTitle(tr("AI Model"))
    Group {
        if (draft.modelDefaultListed) Model(SettingsDraft.Model.Standard, draft.defaultName)
        draft.models(false).forEach { Model(SettingsDraft.Model.Named(it), draft.modelName(it)) }
        val earlier = draft.models(true)
        if (earlier.isNotEmpty() && !older && earlier.none { draft.shownModel == SettingsDraft.Model.Named(it) }) {
            ListRow({ older = true }, enabled = enabled, trailing = { Chevron() }) { Text(tr("Earlier Models")) }
        } else {
            earlier.forEach { Model(SettingsDraft.Model.Named(it), draft.modelName(it)) }
        }
        Model(SettingsDraft.Model.Other, tr("Other…"))
        if (draft.model == SettingsDraft.Model.Other) {
            OutlinedTextField(
                draft.typed, { onChange(draft.typing(it)) }, Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp), enabled,
                label = { Text(tr("Model name")) }, singleLine = true, isError = draft.modelProblem != null,
                supportingText = draft.modelProblem?.let { { Text(it) } }, textStyle = MaterialTheme.typography.bodyLarge.mono,
                keyboardOptions = KeyboardOptions(KeyboardCapitalization.None, autoCorrectEnabled = false),
            )
        }
    }
    SectionTitle(tr("Effort"))
    Group {
        if (draft.effortDefaultListed) {
            PickRow(draft.defaultName, null, draft.shownEffort == null, enabled = enabled) { onChange(draft.copy(effort = null)) }
        }
        for (effort in draft.efforts) {
            val shown = draft.shownEffort == effort
            PickRow(draft.effortLabel(effort), null, shown, enabled = enabled) { if (!shown) onChange(draft.copy(effort = effort)) }
        }
    }
    if (draft.defaults == null && (!draft.modelDefaultOffered || !draft.effortDefaultOffered)) {
        Footnote(tr("Codex can't take a running session back to its default model or effort."))
    }
    if (!modeless && draft.modes.isNotEmpty()) {
        SectionTitle(tr("Permission Mode"))
        Group {
            for (mode in (if (draft.modeDefaultListed) listOf(null) else emptyList()) + draft.modes) {
                PickRow(
                    mode?.let { Modes.name(it, draft.agent) } ?: draft.defaultName, Modes.about(mode, draft.agent), draft.shownMode == mode,
                    modeIcon(mode, draft.agent), enabled,
                ) { onChange(draft.copy(mode = mode)) }
            }
        }
    }
    Spacer(Modifier.size(24.dp))
}

/** A launched session's model and effort. */
@Composable
fun SessionSettingsSheet(host: HostConnection, session: SessionModel, onDismiss: () -> Unit) {
    val agent = session.summary.agent
    val current = session.summary.settings
    val runs = session.summary.runs
    val cwd = session.summary.cwd
    var edited by remember {
        mutableStateOf(SettingsDraft.of(agent, current, current, host.models[agent].orEmpty(), host.modes[agent]).copy(runs = runs))
    }
    val draft = edited.use(host, cwd)
    var before by remember { mutableStateOf(current) }
    var sending by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    val blocked = session.settingsBlocked(host)
    LaunchedEffect(host.online) { if (host.online) host.loadModels(agent) }
    // What it runs with when nothing is chosen.
    LaunchedEffect(host.online) { host.loadDefaults(agent, cwd) }
    LaunchedEffect(host.models[agent], host.modes[agent]) {
        edited = edited.use(host.models[agent] ?: edited.catalog).copy(listedModes = host.modes[agent] ?: edited.listedModes)
    }
    LaunchedEffect(current) {
        if (current != before) edited = edited.use(host, cwd).follow(current, before)
        before = current
    }
    LaunchedEffect(runs) { edited = edited.copy(runs = runs) }

    fun apply() {
        val settings = draft.settings ?: return
        sending = true
        main.launch {
            try {
                // What happens next ("restarting", say); how it went comes as a notice.
                session.settingsAnswered(host.send(Op.launchSettings(session.id, settings, draft.kept)).message)
                onDismiss()
            } catch (e: Trouble) {
                error = LaunchRefusal.text(e, LaunchRefusal.Kind.SETTINGS)
            } finally {
                sending = false
            }
        }
    }
    FullSheet(
        tr("Model and Effort"), onDismiss, !sending,
        actions = {
            if (sending) {
                Spinner(22.dp, Modifier.padding(end = 20.dp))
            } else {
                Button(::apply, Modifier.padding(end = 12.dp), blocked == null && draft.changed) { Text(tr("Apply")) }
            }
        },
    ) { padding ->
        Column(Modifier.padding(padding).verticalScroll(rememberScrollState())) {
            blocked?.let { Footnote(it, color = signals.warning) }
            Footnote(
                when {
                    agent == Agent.CODEX -> tr("New settings apply from Codex's next turn.")
                    session.openAtMac -> tr("New settings apply once the conversation goes on here.")
                    session.takesSettingsAnytime -> tr("Claude Code takes new settings at once; the conversation goes on.")
                    else -> tr("Claude Code restarts to take new settings; the conversation goes on.")
                },
            )
            SettingsFields(draft, true, !sending) { edited = it }
        }
    }
    error?.let { Told(tr("Couldn't change the settings"), it) { error = null } }
}

// Resuming

/** An ended session's conversation, started again as a launch in its directory. */
@Composable
fun ResumeSheet(host: HostConnection, session: SessionModel, launched: (String) -> Unit, onDismiss: () -> Unit) {
    val preferences = LocalShell.current.preferences
    val s = session.summary
    var edited by remember { mutableStateOf(session.resumeSettings(host)) }
    val draft = edited.use(host, s.cwd)
    var sending by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    var asking by remember { mutableStateOf<AtMac?>(null) }
    val attempts = remember { Attempts() }
    val hold = remember { ResumeHold() }
    // Claude Code run in the background by an older Mac: it goes on as it last ran.
    val keepsSettings = s.agent == Agent.CLAUDE && s.surface == SessionSummary.LAUNCHED && s.held == null
    val openAtMac = hold.atMac || s.held == "mac" && session.maybeOpenAtMac
    val mac = if (hold.atMac) hold.mac else session.atMac
    val opened = mac?.takeIf { openAtMac && it.opens }
    val id = session.conversationId

    LaunchedEffect(host.online, s.held) {
        if (!host.online) return@LaunchedEffect
        host.loadModels(s.agent)
        // Again for as long as something at the Mac has it: it may be done, or closed.
        if (id != null && s.agent in host.resumes) hold.follow(id) { host.history(s.agent, s.cwd, it) }
    }
    LaunchedEffect(host.online) { host.loadDefaults(s.agent, s.cwd) }
    LaunchedEffect(host.models[s.agent], host.modes[s.agent]) {
        edited = edited.use(host.models[s.agent] ?: edited.catalog).copy(listedModes = host.modes[s.agent] ?: edited.listedModes)
    }

    fun start(takeOver: TakeOver?) {
        val settings = if (keepsSettings) s.settings else draft.settings ?: return
        val request = session.resumeRequest(settings, takeOver, read = opened?.read == true) ?: return
        if (sending) return
        if (!keepsSettings) preferences.remember(host.own(settings, request.agent, request.candidate.path), request.agent)
        sending = true
        main.launch {
            try {
                val launch = host.launch(request, attempts.commandId(request))
                onDismiss()
                launched(launch)
            } catch (e: Trouble) {
                attempts.failed(e)
                error = LaunchRefusal.text(e, LaunchRefusal.Kind.RESUME)
            } finally {
                sending = false
            }
        }
    }

    fun start() {
        val held = mac?.hold?.takeIf { openAtMac && opened == null } ?: return start(null)
        if (mac.state == "idle") start(TakeOver(held)) else asking = mac
    }

    FullSheet(
        tr("Resume"), onDismiss, !sending,
        actions = {
            val able = host.online && (keepsSettings || draft.settings != null) && (!openAtMac || mac?.hold != null || opened != null)
            if (sending) {
                Spinner(22.dp, Modifier.padding(end = 20.dp))
            } else {
                Button(::start, Modifier.padding(end = 12.dp), able) { Text(if (opened != null) tr("Open") else tr("Resume")) }
            }
        },
    ) { padding ->
        Column(Modifier.padding(padding).verticalScroll(rememberScrollState())) {
            if (!host.online) Footnote(tr("Launches are sent only while connected to the Mac."))
            Group {
                Fact(tr("Agent"), Agent.name(s.agent))
                val (path, worktree) = SessionModel.home(s.cwd)
                Fact(tr("Directory"), listOfNotNull(shortPath(path), tr("Worktree").takeIf { worktree }).joinToString(" · "))
                if (session.title != session.directory) Fact(tr("Name"), session.title)
            }
            Footnote(tr("The conversation goes on from where it ended."))
            if (opened != null) {
                ReadNote(opened)
            } else if (openAtMac) {
                Footnote(
                    when {
                        mac?.hold != null ->
                            tr("This conversation is open at the Mac. Resuming it here closes it in the terminal there. Anything typed there but not sent is lost.")
                        mac?.place == "claude_app" -> tr("The Claude app at the Mac works in this conversation. Resume it here once that is done.")
                        else -> tr("This conversation is open at the Mac. Close it there to resume it here.")
                    },
                )
            } else if (session.maybeOpenAtMac && !hold.known) {
                Footnote(tr("If this session is still open at the Mac, close it there first."))
            }
            if (keepsSettings) {
                Group { Fact(tr("Model and Permissions"), SettingsDraft.summary(s.settings, s.agent, host.models[s.agent].orEmpty())) }
                Footnote(tr("Claude Code goes on with the settings this session last ran with."))
            } else {
                SettingsFields(draft, enabled = !sending) { edited = it }
            }
        }
    }
    asking?.let { TakeOverQuestion(it, { asking = null }, ::start) }
    error?.let { Told(tr("Couldn't resume"), it) { error = null } }
}

@Composable
fun Fact(name: String, value: String) = ListRow(null) {
    Quiet(name)
    Text(value)
}

/** What becomes of what a terminal at the Mac does with a conversation. */
@Composable
fun TakeOverQuestion(mac: AtMac, onDismiss: () -> Unit, choose: (TakeOver) -> Unit) = AlertDialog(
    onDismissRequest = onDismiss,
    title = { Text(tr("Stop what runs at the Mac?")) },
    text = {
        Text(
            if (mac.remote) {
                tr("Either way it is closed in the terminal at the Mac, and anything typed there but not sent is lost. It is also connected to the Claude app.")
            } else {
                tr("Either way it is closed in the terminal at the Mac, and anything typed there but not sent is lost.")
            },
        )
    },
    confirmButton = {
        Column(horizontalAlignment = Alignment.End) {
            val hold = mac.hold.orEmpty()
            SmallButton(tr("Stop and Continue Here"), color = signals.bad) {
                onDismiss()
                choose(TakeOver(hold, interrupt = true))
            }
            SmallButton(tr("When It's Done")) {
                onDismiss()
                choose(TakeOver(hold, whenIdle = true))
            }
            SmallButton(tr("Cancel"), onClick = onDismiss)
        }
    },
)

/** A conversation the Mac has open is about to be opened here, to be read. */
@Composable
fun ReadNote(mac: AtMac, written: Boolean = false) = Group {
    Row(Modifier.padding(16.dp), Arrangement.spacedBy(12.dp)) {
        Icon(Icons.Default.Computer, null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
        Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(atMacLabel(mac), style = MaterialTheme.typography.titleSmall)
            Quiet(
                if (mac.copy) {
                    tr("Because of a limit in Codex, it can only be read here while it's open there. What goes on at the Mac shows here too.")
                } else {
                    tr("It stays open there, and what goes on at the Mac shows here too. Open it, and you can choose to continue here.")
                },
            )
            if (written) Quiet(tr("What you've written isn't sent. It waits in the composer."))
        }
    }
}

// A launch

/** "Starting…" until the launch is bound, then its session; or how it ended. */
@Composable
fun LaunchScreen(host: HostConnection, id: String, screens: Screens) {
    val launch = host.launches[id]
    val session = if (launch == null) {
        host.sessions.values.find { it.summary.launchId == id }
    } else {
        launch.session?.takeIf { launch.state != Launch.FAILED }?.let { host.sessions[it] }
    }
    if (session != null) return SessionScreen(host, session, screens)
    var confirming by remember { mutableStateOf(false) }
    var ending by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    val failed = launch?.state == Launch.FAILED
    LaunchedEffect(failed) { if (failed) host.launching.sawFailure(id) }

    Screen({ Text(launch?.let { fileName(it.path) }.orEmpty(), maxLines = 1, overflow = Ellipsis) }, screens::back) { padding ->
        Column(
            Modifier.fillMaxSize().padding(padding).verticalScroll(rememberScrollState()).padding(32.dp),
            Arrangement.spacedBy(12.dp, Alignment.CenterVertically), Alignment.CenterHorizontally,
        ) {
            if (launch == null) {
                Text(tr("Unknown launch"), style = MaterialTheme.typography.titleMedium)
                return@Column
            }
            val what = tr("%@ in %@", Agent.name(launch.agent), fileName(launch.path))
            if (launch.active) {
                Spinner(36.dp)
                Text(tr("Starting…"), style = MaterialTheme.typography.titleMedium)
                Text(what, color = MaterialTheme.colorScheme.onSurfaceVariant)
                Quiet(shortPath(launch.path))
                if (launch.worktree) Quiet(tr("In a new worktree"))
                if (launch.state == Launch.STARTING) OutlinedButton({ confirming = true }, enabled = !ending && host.online) { Text(tr("End")) }
            } else {
                Icon(
                    if (failed) Icons.Default.Warning else Icons.Default.StopCircle, null, Modifier.size(40.dp),
                    if (failed) signals.warning else MaterialTheme.colorScheme.outline,
                )
                Text(if (failed) tr("Launch failed") else tr("Launch ended"), style = MaterialTheme.typography.titleMedium)
                Text(what, color = MaterialTheme.colorScheme.onSurfaceVariant)
                launch.reason?.let { Text(it.userText, textAlign = TextAlign.Center) }
                LaunchRefusal.advice(launch.agent, launch.reason)?.let { Text(it, textAlign = TextAlign.Center) }
                if (host.launching.failedRequest(id) != null) {
                    Button({
                        host.launching.change(id)
                        screens.back()
                    }) { Text(tr("Change the Request")) }
                }
                if (id in host.stopFailures) {
                    Quiet(tr("Denrei couldn't stop what this launch started on the Mac."))
                    OutlinedButton({ confirming = true }, enabled = !ending && host.online) { Text(tr("End Again")) }
                }
            }
        }
    }
    if (confirming) {
        Confirm(tr("End this launch?"), endLaunchMessage(launch?.agent, host), tr("End"), onDismiss = { confirming = false }) {
            ending = true
            main.launch {
                try {
                    host.send(Op.sessionEnd(launch = id))
                } catch (e: Trouble) {
                    error = LaunchRefusal.text(e, LaunchRefusal.Kind.END)
                } finally {
                    ending = false
                }
            }
        }
    }
    error?.let { Told(tr("Couldn't do that"), it) { error = null } }
}

// Ending several

/** What can be ended: by its launch, or by session for one whose launch this device doesn't know. */
data class EndItem(
    val key: String,
    val op: Op,
    val title: String,
    val agent: String,
    val path: String,
    val staysAtMac: Boolean,
    val queued: Boolean,
    val scheduled: Boolean,
    /** Something is lost by ending it, or it is still starting. */
    val asks: Boolean,
    val detail: String = "",
)

fun endItems(host: HostConnection): List<EndItem> {
    val found = mutableListOf<Pair<EndItem, String?>>()
    fun add(key: String, op: Op, session: SessionModel?, agent: String, path: String, note: String?) {
        val s = session?.summary
        val scheduled = s?.background?.any { it.kind == "schedule" } == true && !session.openAtMac
        val title = session?.title ?: fileName(path)
        val asks = session?.endAsks(host) ?: true
        found += EndItem(key, op, title, agent, path, session?.staysAtMac(host) == true, (s?.queue ?: 0) > 0, scheduled, asks) to note
    }
    for (launch in host.launches.values.filter { it.active }) {
        val session = launch.session?.let { host.sessions[it] }
        // Its session is another launch's by this time, or has ended.
        if (session != null && ((session.summary.launchId ?: launch.id) != launch.id || !session.endable(host))) continue
        val note = if (launch.state == Launch.STARTING) "starting" else if (session?.openAtMac == true) "mac" else null
        add("l:${launch.id}", Op.sessionEnd(launch = launch.id), session, launch.agent, session?.summary?.cwd ?: launch.path, note)
    }
    for (session in host.sessions.values.filter { it.endable(host) }) {
        val launch = session.summary.launchId ?: host.launchOf(session.id)?.id
        if (launch != null && found.any { it.first.key == "l:$launch" }) continue
        val note = if (session.stopFailed(host)) "failed" else if (session.openAtMac) "mac" else null
        add("s:${session.id}", host.endCommand(session), session, session.summary.agent, session.summary.cwd, note)
    }
    val whats = whats(found.map { it.first })
    val order = Collator.getInstance(dev.hsbrysk.denrei.Strings.locale)
    return found.map { (item, note) ->
        val what = whats.getValue(item.key)
        item.copy(
            detail = when (note) {
                "starting" -> tr("%@ · starting", what)
                "failed" -> tr("%@ · couldn't be stopped", what)
                "mac" -> what + " · " + tr("Open at the Mac")
                else -> what
            },
        )
    }.sortedWith(compareBy<EndItem, String>(order) { it.title }.thenBy { it.detail })
}

/**
 * The agent and the directory of each, by its key. Sessions of one name in worktrees of one
 * repository are told apart by the worktrees' own names.
 */
private fun whats(items: List<EndItem>): Map<String, String> {
    val places = places(items.map { SessionModel.home(it.path).first }.toSet())
    return items.associate { item ->
        val (path, worktree) = SessionModel.home(item.path)
        val twin = items.any {
            it.key != item.key && it.title == item.title && it.agent == item.agent &&
                it.path != item.path && SessionModel.home(it.path).first == path
        }
        val name = SessionModel.worktreeName(item.path).takeIf { twin }
        item.key to listOfNotNull(Agent.name(item.agent), places[path], tr("Worktree").takeIf { worktree }, name).joinToString(" · ")
    }
}

/** Each path by its directory's name, with as many of those above it as tell it from the others. */
private fun places(paths: Set<String>): Map<String, String> {
    val parts = paths.associateWith { path -> path.split('/').filter { it.isNotEmpty() } }
    return parts.mapValues { (path, mine) ->
        val count = (1..mine.size).find { n -> parts.none { (other, its) -> other != path && its.takeLast(n) == mine.takeLast(n) } }
        if (count == null || count == mine.size) shortPath(path) else mine.takeLast(count).joinToString("/")
    }
}

/** The path with the Mac's home directory as `~`. */
fun shortPath(path: String): String = path.replaceFirst(Regex("^/Users/[^/]+(?=/|$)"), "~")

@Composable
fun EndSessionsSheet(host: HostConnection, onDismiss: () -> Unit) {
    val items = endItems(host)
    val selected = remember { mutableStateListOf<String>() }
    val errors = remember { mutableStateListOf<String>() }
    var confirming by remember { mutableStateOf(false) }
    var ending by remember { mutableStateOf(false) }
    val scope = rememberCoroutineScope()
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val chosen = items.filter { it.key in selected }

    fun end(all: List<EndItem>) {
        ending = true
        errors.clear()
        // Sent while the list is shown: closed, the rest aren't.
        scope.launch {
            try {
                for (item in all) {
                    if (!lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED)) {
                        errors += tr("%@: not sent, as the app left the screen. End it again if still needed.", item.title)
                        continue
                    }
                    try {
                        host.send(item.op)
                        selected -= item.key
                    } catch (e: Trouble) {
                        errors += tr("%@: %@", item.title, LaunchRefusal.text(e, LaunchRefusal.Kind.END))
                    }
                }
            } finally {
                ending = false
            }
        }
    }
    FullSheet(
        tr("End Sessions"), onDismiss,
        actions = {
            if (ending) {
                Spinner(22.dp, Modifier.padding(end = 20.dp))
            } else {
                TextButton({ if (chosen.any { it.asks }) confirming = true else end(chosen) }, enabled = chosen.isNotEmpty() && host.online) {
                    Text(tr("End Selected (%lld)", chosen.size))
                }
            }
        },
    ) { padding ->
        LazyColumn(Modifier.fillMaxSize(), contentPadding = padding) {
            items(items, { it.key }) { item ->
                val on = item.key in selected
                ListRow(
                    { if (on) selected -= item.key else selected += item.key }, enabled = !ending,
                    leading = { Checkbox(on, null, enabled = !ending) },
                ) {
                    Text(item.title, maxLines = 2, overflow = Ellipsis)
                    Quiet(item.detail)
                }
            }
            if (items.isEmpty()) item("none") { Footnote(tr("There is no session to end.")) }
            if (errors.isNotEmpty()) {
                item("errors") {
                    SectionTitle(tr("Couldn't end"))
                    errors.forEach { Footnote(it) }
                }
            }
        }
    }
    if (confirming) {
        Confirm(tr("End %lld sessions?", chosen.size), endMessage(chosen, host), tr("End"), onDismiss = { confirming = false }) { end(chosen) }
    }
}

private fun endMessage(items: List<EndItem>, host: HostConnection): String {
    val lines = if (items.isNotEmpty() && items.all { it.staysAtMac }) {
        mutableListOf(tr("These sessions end here, and their conversations stay open at the Mac."))
    } else {
        listOfNotNull(
            tr("Their agents stop on the Mac, and work under way is interrupted."),
            if (items.any { host.cannotResume(it.agent) }) {
                tr("The conversations stay, and you can continue them at the Mac.")
            } else {
                tr("The conversations stay, and you can resume them at any time.")
            },
            if (items.any { it.staysAtMac }) tr("The ones open at the Mac stay open there.") else null,
        ).toMutableList()
    }
    if (items.any { it.scheduled }) lines += tr("What is scheduled in them won't run while they're ended.")
    if (items.any { it.queued }) lines += tr("Instructions still waiting are discarded.")
    return lines.joinToString("\n")
}
