package dev.hsbrysk.denrei.ui

import android.text.format.DateFormat
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.PanTool
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material.icons.outlined.Folder
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.boundsInWindow
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import dev.hsbrysk.denrei.model.Agent
import dev.hsbrysk.denrei.model.ApprovalRequest
import dev.hsbrysk.denrei.model.Decision
import dev.hsbrysk.denrei.model.SessionModel
import dev.hsbrysk.denrei.model.indentedJson
import dev.hsbrysk.denrei.model.main
import dev.hsbrysk.denrei.tr
import java.util.Date
import kotlinx.coroutines.launch

/** The open approval, above the composer (docs/spec/07-ios-app.md#approvals). */
@Composable
fun ApprovalCard(
    session: SessionModel,
    approval: ApprovalRequest,
    agent: String,
    project: String,
    /** A decision can reach the Mac, and this is still the open one. */
    actionable: Boolean,
    /** How tall it may be: it scrolls, and with hardly any room opens in a page of its own. */
    room: Dp,
    /** It is a turn's that was started in a terminal at the Mac, where it can be answered too. */
    atMac: Boolean,
    /** Whether the answer was taken up. */
    decide: suspend (String, String?) -> Boolean,
) {
    val state = remember(session, approval) {
        (session.card as? CardState)?.takeIf { it.n == approval.n && it.digest == approval.digest }
            ?: CardState(approval.n, approval.digest).also { session.card = it }
    }
    val uncovered = rememberUncovered()
    val name = tr("Approval for %@: %@", approval.tool, approval.command ?: approval.summary)
    val card = @Composable { modifier: Modifier, capped: Boolean, over: Uncovered ->
        Card(approval, agent, project, actionable, atMac, state, capped, over.covered, modifier) { decision, reason ->
            state.busy = true
            main.launch {
                try {
                    if (decide(decision, reason)) {
                        state.denying = false
                        state.reviewing = false
                    }
                } finally {
                    state.busy = false
                }
            }
        }
    }
    Surface(
        Modifier.fillMaxWidth().padding(horizontal = sideMargin, vertical = 8.dp).semantics { contentDescription = name }
            .onGloballyPositioned { uncovered.bounds = it.boundsInWindow() },
        RoundedCornerShape(16.dp), border = BorderStroke(1.dp, signals.attention.copy(alpha = 0.6f)),
    ) {
        // Not while a reason is being written here: its keyboard takes the room.
        if (room < 220.dp && !state.denying) {
            ListRow({ state.reviewing = true }, leading = { Icon(Icons.Default.PanTool, null, tint = signals.attention) }) {
                Text(tr("Review %@", approval.tool), maxLines = 1, overflow = Ellipsis)
            }
        } else {
            card(Modifier.heightIn(max = maxOf(room, 140.dp)).verticalScroll(rememberScrollState()), true, uncovered)
        }
    }
    if (state.reviewing) {
        FullSheet(tr("Approval"), { state.reviewing = false }) { padding ->
            // In a window of its own.
            val here = rememberUncovered()
            Box(Modifier.onGloballyPositioned { here.bounds = it.boundsInWindow() }) {
                card(Modifier.padding(padding).verticalScroll(rememberScrollState()), false, here)
            }
        }
    }
}

/** What the user has done with one request. An answer under way outlives the screen. */
private class CardState(val n: Long, val digest: String?) {
    var busy by mutableStateOf(false)
    var denying by mutableStateOf(false)
    var reason by mutableStateOf("")
    var input by mutableStateOf(false)
    var reviewing by mutableStateOf(false)
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun Card(
    approval: ApprovalRequest,
    agent: String,
    project: String,
    actionable: Boolean,
    atMac: Boolean,
    state: CardState,
    capped: Boolean,
    /** Another app's window was over it at the last touch, which was dropped. */
    covered: Boolean,
    modifier: Modifier,
    send: (String, String?) -> Unit,
) = Column(modifier.padding(14.dp), Arrangement.spacedBy(8.dp)) {
    Row(Modifier, Arrangement.spacedBy(8.dp), Alignment.CenterVertically) {
        Icon(Icons.Default.PanTool, null, Modifier.size(18.dp), signals.attention)
        Text(approval.tool, Modifier.weight(1f).semantics { heading() }, fontWeight = FontWeight.Bold)
        TimeLeft(approval.waitUntil, atMac)
    }
    if (approval.unseen) Warned(tr("Has characters that don't show. Each is shown by its code, such as ‹U+200B›."))
    if (covered) Warned(tr("Another app is showing over this one. Close it to answer."))
    if (!approval.displayable) {
        Text(approval.summary, style = MaterialTheme.typography.bodyMedium)
        Quiet(tr("This request is too large to show here. Answer it at the Mac."))
        return@Column
    }
    // The whole input too, by default when neither a command nor a diff says all of it.
    val inputFirst = approval.diffPartial || approval.command == null && approval.diff == null
    SelectionContainer(if (capped) Modifier.heightIn(max = 260.dp).verticalScroll(rememberScrollState()) else Modifier) {
        Column(Modifier.fillMaxWidth(), Arrangement.spacedBy(8.dp)) {
            approval.cwd?.let { Where(it, approval.runsOutside(project)) }
            approval.command?.let { Text(it, style = MaterialTheme.typography.bodyMedium.mono) }
            if (approval.diffPartial) {
                Labeled(Icons.Default.Warning, tr("Diff incomplete: it doesn't show the whole change"), tint = signals.attention)
            }
            approval.diff?.let { DiffView(it, approval.diffDetail) }
            if (inputFirst || state.input) Text(approval.input.indentedJson, style = MaterialTheme.typography.bodySmall.mono)
        }
    }
    val session = agent == Agent.CLAUDE && Decision.ALLOW_SESSION in approval.options
    if (session) Quiet(rulesText(approval))
    if (!approval.exact) {
        Warned(
            if (atMac) {
                tr("A number in this request can't be shown exactly as the Mac sent it. Answer it at the Mac, or deny it.")
            } else {
                tr("A number in this request can't be shown exactly as the Mac sent it, so it can only be denied.")
            },
        )
    }
    if (!inputFirst) {
        SmallButton(if (state.input) tr("Hide the full input") else tr("Show the full input")) { state.input = !state.input }
    }
    if (state.denying) {
        OutlinedTextField(
            state.reason, { state.reason = it }, Modifier.fillMaxWidth(), !state.busy, label = { Text(tr("Reason (optional)")) },
            maxLines = 4,
        )
    }
    if (agent == Agent.CODEX) Quiet(tr("Allow applies to this request only."))
    val can = actionable && !state.busy
    val bad = signals.bad
    // In a row, what says no apart from what says yes. What doesn't fit goes under it.
    val inset = PaddingValues(horizontal = 12.dp)
    FlowRow(Modifier.fillMaxWidth(), Arrangement.spacedBy(8.dp, Alignment.End), Arrangement.spacedBy(4.dp)) {
        if (state.denying) {
            LinedButton(
                { state.denying = false }, enabled = !state.busy, color = MaterialTheme.colorScheme.onSurface, contentPadding = inset,
            ) { Text(tr("Cancel")) }
            Spacer(Modifier.weight(1f))
            Button(
                { send(Decision.DENY, state.reason.trim().ifEmpty { null }) }, enabled = can, contentPadding = inset,
                colors = ButtonDefaults.buttonColors(containerColor = signals.red, contentColor = Color.White),
            ) { Text(tr("Deny")) }
        } else {
            if (Decision.DENY in approval.options) {
                LinedButton(
                    { state.denying = true }, enabled = can, contentPadding = inset,
                    color = bad,
                ) { Text(tr("Deny")) }
                Spacer(Modifier.weight(1f))
            }
            if (session) {
                // Not next to a rule that can't be shown exactly.
                LinedButton(
                    { send(Decision.ALLOW_SESSION, null) }, enabled = can && approval.sessionExact, contentPadding = inset,
                ) { Text(tr("Allow for this session")) }
            }
            if (Decision.ALLOW in approval.options) {
                Button({ send(Decision.ALLOW, null) }, enabled = can && approval.exact, contentPadding = inset) { Text(tr("Allow")) }
            }
        }
    }
    if (!actionable) Quiet(tr("Waiting for the Mac before this can be answered…"))
}

@Composable
private fun Where(cwd: String, outside: Boolean) = if (outside) {
    Warned(tr("Runs outside the project, in %@", cwd), bold = true)
} else {
    Row(Modifier, Arrangement.spacedBy(6.dp)) {
        Icon(Icons.Outlined.Folder, null, Modifier.size(16.dp), MaterialTheme.colorScheme.onSurfaceVariant)
        Quiet(tr("In %@", cwd))
    }
}

/** Only the last hour counts down: a wait of days would only show a long number. */
@Composable
private fun TimeLeft(until: Long, atMac: Boolean) {
    val context = LocalContext.current
    val near = until - now(60_000) <= 3_660_000
    val left = until - now(if (near) 1000 else 60_000)
    if (left !in 1..3_600_000) return
    val time = DateFormat.getTimeFormat(context).format(Date(until))
    val spoken = if (atMac) tr("Can be answered only at the Mac from %@", time) else tr("Denied at %@ without an answer", time)
    Quiet(tr("%@ left", "%d:%02d".format(left / 60_000, left / 1000 % 60)), Modifier.semantics { contentDescription = spoken })
}

private fun rulesText(approval: ApprovalRequest): String {
    val said = approval.sessionRules.joinToString("; ")
    return when {
        approval.sessionRulesPartial ->
            tr("Allow for this session would also add rules that masking changed, so they can't be shown in full here: %@. Only this request can be allowed.", said)
        !approval.sessionRulesKnown ->
            tr("Allow for this session would also change rules that can't be shown in full here: %@. Only this request can be allowed.", said)
        else -> tr("Allow for this session also applies, until the session ends: %@", said)
    }
}
