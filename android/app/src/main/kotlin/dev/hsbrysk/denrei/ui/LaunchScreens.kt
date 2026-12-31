package dev.hsbrysk.denrei.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.Computer
import androidx.compose.material.icons.filled.Folder
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.StopCircle
import androidx.compose.material.icons.filled.UnfoldMore
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import dev.hsbrysk.denrei.model.Agent
import dev.hsbrysk.denrei.model.AtMac
import dev.hsbrysk.denrei.model.EndItem
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.Launch
import dev.hsbrysk.denrei.model.LaunchCandidate
import dev.hsbrysk.denrei.model.LaunchForm
import dev.hsbrysk.denrei.model.LaunchRefusal
import dev.hsbrysk.denrei.model.Op
import dev.hsbrysk.denrei.model.PastConversation
import dev.hsbrysk.denrei.model.PastList
import dev.hsbrysk.denrei.model.Pick
import dev.hsbrysk.denrei.model.Section
import dev.hsbrysk.denrei.model.SessionModel
import dev.hsbrysk.denrei.model.SettingsDraft
import dev.hsbrysk.denrei.model.TakeOver
import dev.hsbrysk.denrei.model.Trouble
import dev.hsbrysk.denrei.model.appending
import dev.hsbrysk.denrei.model.atMacLabel
import dev.hsbrysk.denrei.model.byTitle
import dev.hsbrysk.denrei.model.endMessage
import dev.hsbrysk.denrei.model.fileName
import dev.hsbrysk.denrei.model.found
import dev.hsbrysk.denrei.model.main
import dev.hsbrysk.denrei.model.userText
import dev.hsbrysk.denrei.tr
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * Starts an agent on [host] in one of its recent directories (docs/spec/07-ios-app.md#new-session). [move]:
 * another Mac was picked, and has the form.
 */
@Composable
fun NewSessionSheet(
    host: HostConnection,
    move: (HostConnection) -> Unit,
    launched: (String) -> Unit,
    open: (String) -> Unit,
    onDismiss: () -> Unit,
) {
    val shell = LocalShell.current
    val form = remember(host) { host.newSession(shell.preferences) }
    val scope = rememberCoroutineScope()
    var settings by remember { mutableStateOf(false) }
    val launching = host.launching

    // Each is asked for again when another Mac has the form.
    LaunchedEffect(form, form.launched) {
        form.launched?.let {
            onDismiss()
            launched(it)
        }
    }
    LaunchedEffect(form, host.online) { if (host.online) form.connected() }
    val generation = form.generation
    LaunchedEffect(form, generation) {
        // Begun anew since this was drawn: the list is asked for once that is.
        if (generation != form.generation || form.candidates.isNotEmpty() || form.loading) return@LaunchedEffect
        // Typing: a pause before asking the Mac.
        if (form.query.isNotEmpty()) delay(300)
        form.load(false)
    }
    LaunchedEffect(form, form.agent, host.online) { if (host.online) host.loadModels(form.agent) }
    // What it runs with when nothing is chosen, wherever and in the directory picked.
    LaunchedEffect(form, form.agent, host.online) { host.loadDefaults(form.agent) }
    LaunchedEffect(form, form.agent, form.selected?.path, host.online) { form.selected?.let { host.loadDefaults(form.agent, it.path) } }
    LaunchedEffect(form, form.agent, form.selected?.path, host.online, form.agent in host.resumes) {
        if (host.online) form.loadHistory(false)
    }
    val settled = launching.settled
    LaunchedEffect(form, settled, form.launching, settled?.launch in host.launches, host.sessions.size) {
        if (settled != null) form.showSettled()
    }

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
                Button({ form.launch() }, Modifier.padding(end = 12.dp), form.ready) { Text(if (form.opens) tr("Open") else tr("Launch")) }
            }
        },
    ) { padding ->
        LazyColumn(Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding).imePadding(), contentPadding = PaddingValues(bottom = 32.dp)) {
            val macs = shell.model.hosts
            if (macs.size > 1) {
                item("mac") {
                    SectionTitle(tr("Which Mac"))
                    Group {
                        macs.forEachIndexed { i, mac ->
                            if (i > 0) Line()
                            PickRow(mac.name, tr("Not Connected").takeIf { !mac.online }, mac == host, enabled = mac.online && !form.launching) {
                                if (mac != host) {
                                    form.move(mac)
                                    move(mac)
                                }
                            }
                        }
                    }
                }
            }
            if (!host.online) item("offline") { Footnote(tr("Launches are sent only while connected to the Mac.")) }
            if (form.tellsUnanswered) item("unanswered") { Unanswered(host, form) }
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
            item("directory") { SectionTitle(tr("Directory")) }
            items(form.few, { it.path }) { c -> DirectoryRow(c, form) { form.pick(c) } }
            item("directories") {
                if (form.further) {
                    Box(Modifier.padding(horizontal = 8.dp)) { SmallButton(tr("All Directories"), !form.locked) { form.showDirectories(true) } }
                }
                if (!form.known) {
                    DirectoriesNotListed(form)
                } else if (form.few.isEmpty()) {
                    NoDirectories(form)
                }
            }
            item("choices") {
                Group {
                    val picked = form.picked
                    if (form.showsHistory) {
                        ValueRow(tr("Conversation"), picked?.name ?: tr("New Conversation"), !form.locked) { form.showConversations(true) }
                    }
                    if (form.selected?.git == true && picked == null) {
                        SwitchRow(tr("Worktree"), form.worktree, !form.locked, form::chooseWorktree)
                    }
                    ValueRow(
                        if (form.draft.shown.hasModes) tr("Model and Permissions") else tr("Model and Effort"), form.draft.shown.summary,
                        !form.locked,
                    ) { settings = true }
                }
                val mac = form.picked?.mac
                if (mac?.opens == true) {
                    ReadNote(mac, form.hasWritten)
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
            item("prompt") {
                SectionTitle(tr("First prompt"))
                Column(Modifier.padding(horizontal = 16.dp)) {
                    OutlinedTextField(
                        form.prompt, { form.prompt = it }, Modifier.fillMaxWidth(), !form.locked,
                        placeholder = { Text(tr("What should it do?")) }, minLines = 3, maxLines = 10,
                    )
                    ImageChips(form.images, host, form.locked)
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        AddImages(form.images, host.videoBytes, !form.locked)
                        Spacer(Modifier.weight(1f))
                        DictationButton(!form.locked) { form.prompt = form.prompt.appending(it) }
                    }
                }
            }
        }
    }

    if (settings) {
        FullSheet(if (form.draft.shown.hasModes) tr("Model and Permissions") else tr("Model and Effort"), { settings = false }) { padding ->
            Column(Modifier.padding(padding).verticalScroll(rememberScrollState())) { SettingsFields(form.draft) { form.draft = it } }
        }
    }
    if (form.choosing) DirectoryPicker(form, { scope.launch { form.load(true) } }) { form.showDirectories(false) }
    if (form.picking) {
        ConversationPicker(
            form.past, form.picked, form.searched, { form.searched = it },
            open = { c ->
                // It is in the list of sessions already: there, in place of this form.
                host.sessions["${form.agent}:${c.id}"]?.takeIf { it.section != Section.ENDED }?.let { session ->
                    {
                        form.give(session)
                        close()
                        open(session.id)
                    }
                }
            },
            { more, shows -> scope.launch { form.loadHistory(more, shows) } }, form::pick,
        ) { form.showConversations(false) }
    }
    form.asking?.let { mac -> TakeOverQuestion(mac, form::notTaken, form::launch) }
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
    // Sent again, it is waited for: there is nothing to tap.
    if (form.launching) return
    Footnote(
        if (form.editing) {
            tr("Launch sends the request as changed below; sent unchanged, it still won't start twice.")
        } else {
            tr("The Mac didn't answer this launch. Launch sends it again, so it won't start twice.")
        },
    )
}

// Past conversations

/** Every directory the agent was used in, and a search among them. */
@Composable
private fun DirectoryPicker(form: LaunchForm, more: () -> Unit, onDismiss: () -> Unit) = FullSheet(tr("Directory"), onDismiss) { padding ->
    LazyColumn(Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding).imePadding(), contentPadding = PaddingValues(bottom = 32.dp)) {
        item("search") {
            OutlinedTextField(
                form.query, form::search, Modifier.fillMaxWidth().padding(16.dp), !form.locked,
                placeholder = { Text(tr("Search directories")) }, leadingIcon = { Icon(Icons.Default.Search, null) }, singleLine = true,
                keyboardOptions = KeyboardOptions(KeyboardCapitalization.None, autoCorrectEnabled = false, imeAction = ImeAction.Search),
            )
            form.reloaded?.let { Footnote(it) }
        }
        items(form.directories, { it.path }) { c ->
            DirectoryRow(c, form) {
                form.pick(c)
                onDismiss()
            }
        }
        item("end") {
            when {
                form.loading || form.loadError != null -> DirectoriesNotListed(form)
                form.more -> SmallButton(tr("Load More"), onClick = more)
                form.candidates.isNotEmpty() -> Footnote(tr("Directories %@ was used in, newest first.", Agent.name(form.agent)))
                form.query.isBlank() -> NoDirectories(form)
                else -> Footnote(tr("No recent directory matches."))
            }
        }
    }
}

/** The directories are being listed, or couldn't be. */
@Composable
private fun DirectoriesNotListed(form: LaunchForm) {
    val error = form.loadError
    if (error == null) {
        Row(Modifier.fillMaxWidth().padding(16.dp), Arrangement.Center) { Spinner(24.dp) }
    } else {
        Footnote(error)
        SmallButton(tr("Try Again"), onClick = form::reload)
    }
}

@Composable
private fun NoDirectories(form: LaunchForm) =
    Footnote(tr("%@ hasn't been used in any directory on this Mac yet.", Agent.name(form.agent)))

@Composable
private fun DirectoryRow(c: LaunchCandidate, form: LaunchForm, pick: () -> Unit) {
    val selected = c.path == form.selected?.path
    ListRow(
        pick, enabled = !form.locked,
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

@Composable
private fun ConversationPicker(
    past: PastList,
    picked: PastConversation?,
    query: String,
    search: (String) -> Unit,
    open: (PastConversation) -> (() -> Unit)?,
    load: (Boolean, (PastConversation) -> Boolean) -> Unit,
    pick: (PastConversation?) -> Unit,
    onDismiss: () -> Unit,
) = FullSheet(tr("Conversation"), onDismiss) { padding ->
    val searching = query.isNotBlank()
    val found = remember(past.list, query) { past.list.found(query) }
    val matches = { c: PastConversation -> listOf(c).found(query).isNotEmpty() }
    LazyColumn(Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding).imePadding()) {
        item("search") {
            OutlinedTextField(
                query, search, Modifier.fillMaxWidth().padding(16.dp), placeholder = { Text(tr("Search conversations")) },
                leadingIcon = { Icon(Icons.Default.Search, null) }, singleLine = true,
            )
            if (!searching) {
                Group {
                    PickRow(tr("New Conversation"), null, picked == null) {
                        pick(null)
                        onDismiss()
                    }
                }
                Footnote(tr("A past conversation goes on from where it ended, in its own directory."))
            }
        }
        for ((day, list) in found.groupBy { it.day() }.toSortedMap()) {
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
                val time = c.updated?.let { ago(now(60_000) - it) }
                PickRow(c.name, listOfNotNull(time, c.says).joinToString(" · "), picked?.id == c.id, enabled = c.available || shown != null) {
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
                    if (searching) Footnote(tr("Only the conversations loaded so far are searched."))
                }
                found.isEmpty() ->
                    Footnote(if (!searching) tr("No past conversations in this directory.") else tr("No conversation matches."))
            }
        }
    }
}

// Settings of a launch

/** The model, the effort and the permission mode, with every choice in sight. [modeless]: the mode has a button of its own. */
@Composable
fun SettingsFields(draft: SettingsDraft, modeless: Boolean = false, enabled: Boolean = true, onChange: (SettingsDraft) -> Unit) {
    var older by remember { mutableStateOf(false) }

    val shown = draft.shown

    @Composable
    fun Model(pick: Pick) {
        val model = pick.id?.let(SettingsDraft.Model::Named) ?: SettingsDraft.Model.Standard
        PickRow(pick.name, null, shown.model == model, enabled = enabled) { onChange(draft.pick(model)) }
    }
    SectionTitle(tr("AI Model"))
    Group {
        shown.models.forEach { Model(it) }
        if (shown.older.isNotEmpty() && !older && shown.older.none { shown.model == SettingsDraft.Model.Named(it.id!!) }) {
            ListRow({ older = true }, enabled = enabled) { Text(tr("Earlier Models")) }
        } else {
            shown.older.forEach { Model(it) }
        }
        PickRow(tr("Other…"), null, shown.model == SettingsDraft.Model.Other, enabled = enabled) { onChange(draft.pick(SettingsDraft.Model.Other)) }
        if (draft.model == SettingsDraft.Model.Other) {
            ModelName(draft, enabled, onChange)
        }
    }
    SectionTitle(tr("Effort"))
    Group {
        for (effort in shown.efforts) {
            val picked = shown.effort == effort.id
            PickRow(effort.name, null, picked, enabled = enabled) { if (!picked || effort.id == null) onChange(draft.copy(effort = effort.id)) }
        }
    }
    if (shown.noWayBack) {
        Footnote(tr("Codex can't take a running session back to its default model or effort."))
    }
    if (!modeless && shown.hasModes) {
        SectionTitle(tr("Permission Mode"))
        Group {
            for (mode in shown.modes) {
                PickRow(mode.name, mode.about, shown.mode == mode.id, modeIcon(mode.id, draft.agent), enabled) { onChange(draft.copy(mode = mode.id)) }
            }
        }
    }
    Spacer(Modifier.size(24.dp))
}

/** The same in a row each, with what is picked; its choices open from it. */
@Composable
private fun SettingsRows(draft: SettingsDraft, enabled: Boolean, onChange: (SettingsDraft) -> Unit) {
    val shown = draft.shown
    val standard = SettingsDraft.Model.Standard
    fun modelOf(pick: Pick) = pick.id?.let(SettingsDraft.Model::Named) ?: standard
    val mode = shown.modes.find { it.id == shown.mode }
    var modes by remember { mutableStateOf(false) }
    Group(Modifier.padding(top = 12.dp)) {
        val model = (shown.models + shown.older).find { modelOf(it) == shown.model }?.name ?: tr("Other…")
        MenuRow(tr("AI Model"), model, enabled) { close ->
            @Composable
            fun Item(pick: Pick) = Choice(pick.name, modelOf(pick) == shown.model, close) { onChange(draft.pick(modelOf(pick))) }
            shown.models.forEach { Item(it) }
            if (shown.older.isNotEmpty()) {
                Quiet(tr("Earlier Models"), Modifier.padding(start = 12.dp, end = 12.dp, top = 12.dp, bottom = 4.dp).semantics { heading() })
                shown.older.forEach { Item(it) }
            }
            Choice(tr("Other…"), shown.model == SettingsDraft.Model.Other, close) { onChange(draft.pick(SettingsDraft.Model.Other)) }
        }
        if (draft.model == SettingsDraft.Model.Other) ModelName(draft, enabled, onChange)
        Line()
        MenuRow(tr("Effort"), shown.efforts.find { it.id == shown.effort }?.name.orEmpty(), enabled) { close ->
            for (effort in shown.efforts) {
                val picked = shown.effort == effort.id
                Choice(effort.name, picked, close) { if (!picked || effort.id == null) onChange(draft.copy(effort = effort.id)) }
            }
        }
        if (shown.hasModes) {
            Line()
            ListRow({ modes = true }, enabled = enabled) {
                Valued(tr("Permission Mode"), mode?.name.orEmpty())
            }
        }
    }
    if (shown.hasModes) mode?.about?.let { Footnote(it) }
    if (shown.noWayBack) Footnote(tr("Codex can't take a running session back to its default model or effort."))
    Spacer(Modifier.size(24.dp))
    if (modes) {
        FullSheet(tr("Permission Mode"), { modes = false }) { padding ->
            Column(Modifier.padding(padding).verticalScroll(rememberScrollState())) {
                Group {
                    for (one in shown.modes) {
                        PickRow(one.name, one.about, shown.mode == one.id, modeIcon(one.id, draft.agent), enabled) {
                            modes = false
                            onChange(draft.copy(mode = one.id))
                        }
                    }
                }
            }
        }
    }
}

/** A row whose choices open over it. */
@Composable
private fun MenuRow(title: String, value: String, enabled: Boolean, choices: @Composable ColumnScope.(close: () -> Unit) -> Unit) {
    var open by remember { mutableStateOf(false) }
    ListRow(
        { open = true }, enabled = enabled,
        trailing = {
            Box {
                Icon(Icons.Default.UnfoldMore, null, Modifier.size(20.dp), MaterialTheme.colorScheme.outline)
                DropdownMenu(open, { open = false }) { choices { open = false } }
            }
        },
    ) { Valued(title, value) }
}

/** What a row is about and its value at the other end, or below it when they don't fit side by side. */
@Composable
private fun Valued(title: String, value: String) = FlowRow(Modifier.fillMaxWidth(), Arrangement.SpaceBetween) {
    Text(title, Modifier.padding(end = 12.dp))
    Text(value, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1, overflow = Ellipsis)
}

@Composable
private fun Choice(name: String, picked: Boolean, close: () -> Unit, onPick: () -> Unit) = DropdownMenuItem(
    { Text(name) },
    {
        close()
        onPick()
    },
    Modifier.semantics { selected = picked },
    trailingIcon = { if (picked) Icon(Icons.Default.Check, null, tint = MaterialTheme.colorScheme.primary) },
)

/** The model's name, typed in. */
@Composable
private fun ModelName(draft: SettingsDraft, enabled: Boolean, onChange: (SettingsDraft) -> Unit) {
    val problem = draft.shown.problem
    OutlinedTextField(
        draft.typed, { onChange(draft.typing(it)) }, Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp), enabled,
        label = { Text(tr("Model name")) }, singleLine = true, isError = problem != null,
        supportingText = problem?.let { { Text(it) } }, textStyle = MaterialTheme.typography.bodyLarge.mono,
        keyboardOptions = KeyboardOptions(KeyboardCapitalization.None, autoCorrectEnabled = false),
    )
}

/** A launched session's model and effort. */
@Composable
fun SessionSettingsSheet(host: HostConnection, session: SessionModel, onDismiss: () -> Unit) {
    val agent = session.summary.agent
    val current = session.summary.settings
    val runs = session.runs
    val cwd = session.summary.cwd
    var edited by remember {
        mutableStateOf(SettingsDraft.of(agent, current, current, host.models[agent].orEmpty(), host.modes[agent]).copy(runs = runs))
    }
    val draft = edited.use(host, cwd)
    var before by remember { mutableStateOf(current) }
    var sending by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    val blocked = session.may.settingsBlocked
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
        val settings = draft.shown.settings ?: return
        sending = true
        main.launch {
            try {
                // What happens next ("restarting", say); how it went comes as a notice.
                session.settingsAnswered(host.send(Op.launchSettings(session.id, settings, draft.shown.kept)).message)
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
                Button(::apply, Modifier.padding(end = 12.dp), blocked == null && draft.shown.changed) { Text(tr("Apply")) }
            }
        },
    ) { padding ->
        Column(Modifier.padding(padding).verticalScroll(rememberScrollState())) {
            blocked?.let { Warned(it, Modifier.padding(horizontal = 16.dp, vertical = 6.dp)) }
            Footnote(
                when {
                    agent == Agent.CODEX -> tr("New settings apply from Codex's next turn.")
                    session.may.openAtMac -> tr("New settings apply once the conversation goes on here.")
                    session.may.settingsAnytime -> tr("Claude Code takes new settings at once; the conversation goes on.")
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
    val form = remember {
        host.resuming(session, preferences) {
            onDismiss()
            launched(it)
        }
    }
    DisposableEffect(form) { onDispose { form.close() } }
    LaunchedEffect(host.online, s.held) {
        if (!host.online) return@LaunchedEffect
        host.loadModels(s.agent)
        form.follow()
    }
    LaunchedEffect(host.online) { host.loadDefaults(s.agent, s.cwd) }

    FullSheet(
        tr("Resume"), onDismiss, !form.sending,
        actions = {
            if (form.sending) {
                Spinner(22.dp, Modifier.padding(end = 20.dp))
            } else {
                Button({ form.start() }, Modifier.padding(end = 12.dp), form.ready) { Text(if (form.opened != null) tr("Open") else tr("Resume")) }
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
            form.opened?.let { ReadNote(it) }
            form.says?.let { Footnote(it) }
            if (form.keepsSettings) {
                Group { Fact(tr("Model and Permissions"), SettingsDraft.summary(s.settings, s.agent, host.models[s.agent].orEmpty())) }
                Footnote(tr("Claude Code goes on with the settings this session last ran with."))
            } else {
                SettingsRows(form.draft, !form.sending) { form.draft = it }
            }
        }
    }
    form.asking?.let { TakeOverQuestion(it, form::notTaken, form::start) }
    form.error?.let { Told(tr("Couldn't resume"), it, form::acknowledge) }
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
                if (launch.state == Launch.STARTING) {
                    LinedButton({ confirming = true }, enabled = !ending && host.online, color = signals.bad) { Text(tr("End")) }
                }
            } else {
                Icon(
                    if (failed) Icons.Default.Warning else Icons.Default.StopCircle, null, Modifier.size(40.dp),
                    if (failed) signals.red else MaterialTheme.colorScheme.outline,
                )
                Text(if (failed) tr("Launch failed") else tr("Launch ended"), style = MaterialTheme.typography.titleMedium)
                Text(what, color = MaterialTheme.colorScheme.onSurfaceVariant)
                launch.reason?.let { Text(it.userText, textAlign = TextAlign.Center) }
                LaunchRefusal.advice(launch.agent, launch.reason)?.let { Text(it, textAlign = TextAlign.Center) }
                if (launch.changeable) {
                    Button({
                        host.launching.change(id)
                        screens.back()
                    }) { Text(tr("Change the Request")) }
                }
                if (id in host.stopFailures) {
                    Quiet(tr("Denrei couldn't stop what this launch started on the Mac."))
                    LinedButton({ confirming = true }, enabled = !ending && host.online, color = signals.bad) { Text(tr("End Again")) }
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

/** The path with the Mac's home directory as `~`. */
fun shortPath(path: String): String = path.replaceFirst(Regex("^/Users/[^/]+(?=/|$)"), "~")

@Composable
fun EndSessionsSheet(host: HostConnection, onDismiss: () -> Unit) {
    val items = host.ends.byTitle()
    val selected = remember { mutableStateListOf<String>() }
    val errors = remember { mutableStateListOf<String>() }
    var confirming by remember { mutableStateOf(false) }
    var ending by remember { mutableStateOf(false) }
    val scope = rememberCoroutineScope()
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val chosen = items.filter { it.key in selected }
    LaunchedEffect(items) {
        // A row gone (ended elsewhere) leaves the selection.
        selected.retainAll(items.map { it.key })
        if (selected.isEmpty()) confirming = false
    }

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
        bottom = {
            // Rows scroll under it.
            Surface {
                LinedButton(
                    { if (chosen.any { it.asks }) confirming = true else end(chosen) },
                    Modifier.navigationBarsPadding().fillMaxWidth().padding(16.dp), !ending && chosen.isNotEmpty() && host.online,
                    color = signals.bad,
                ) { if (ending) Spinner() else Text(tr("End Selected (%lld)", chosen.size)) }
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
        Confirm(tr("End %lld sessions?", chosen.size), endMessage(chosen), tr("End"), onDismiss = { confirming = false }) { end(chosen) }
    }
}
