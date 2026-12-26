package dev.hsbrysk.denrei.ui

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import dev.hsbrysk.denrei.model.CommandsState
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.SessionModel
import dev.hsbrysk.denrei.model.SlashCommand
import dev.hsbrysk.denrei.model.SlashPalette
import dev.hsbrysk.denrei.model.takesSettingsAnytime
import dev.hsbrysk.denrei.tr

/** Above the composer while a command's name is typed: those that match, by section. Choosing doesn't send. */
@Composable
fun Palette(session: SessionModel, host: HostConnection, query: String, room: Dp, choose: (SlashCommand) -> Unit) {
    val agent = session.summary.agent
    val sections = SlashPalette.sections(session.paletteCommands, query, agent)
    val note = when (val state = session.commandsState) {
        CommandsState.Loading -> tr("Loading commands…")
        CommandsState.NotLoaded -> if (host.online) tr("Loading commands…") else tr("Connect to the Mac to see commands")
        // With an earlier list, that shows on.
        is CommandsState.Failed -> tr("The commands couldn't be loaded: %@", state.why).takeIf { session.commandsMissing }
        else -> null
    }
    Surface(
        Modifier.fillMaxWidth().padding(horizontal = sideMargin).padding(bottom = 6.dp), RoundedCornerShape(18.dp),
        MaterialTheme.colorScheme.surfaceContainerLow, shadowElevation = 6.dp,
    ) {
        LazyColumn(Modifier.heightIn(max = minOf(room, 290.dp)), contentPadding = PaddingValues(bottom = 8.dp)) {
            for ((title, commands) in sections) {
                item(title) { SectionTitle(title, Modifier.padding(top = 0.dp)) }
                items(commands, { it.name }) { Row(it, agent, query, session.takesSettingsAnytime, choose) }
            }
            if (note != null || sections.isEmpty()) {
                item("note") { Quiet(note ?: tr("No command matches"), Modifier.padding(16.dp)) }
            }
        }
    }
}

@Composable
private fun Row(command: SlashCommand, agent: String, query: String, inPlace: Boolean, choose: (SlashCommand) -> Unit) {
    val runs = command.run != SlashCommand.Run.NONE
    Column(
        Modifier.fillMaxWidth().clickable(runs) { choose(command) }.padding(horizontal = 16.dp, vertical = 8.dp),
        Arrangement.spacedBy(2.dp),
    ) {
        Row(Modifier.alpha(if (runs) 1f else 0.45f), Arrangement.spacedBy(8.dp), Alignment.CenterVertically) {
            Text(
                highlighted(command.written(agent), query, MaterialTheme.colorScheme.primary), Modifier.weight(1f),
                fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.MiddleEllipsis,
                style = MaterialTheme.typography.bodyMedium.mono,
            )
            command.tag?.let { Quiet(it, maxLines = 1) }
        }
        command.about(agent, inPlace).takeIf { it.isNotEmpty() }?.let { Quiet(it, maxLines = 2) }
    }
}

/** The sigil and the part typed, in the accent colour. */
private fun highlighted(written: String, query: String, color: Color) = buildAnnotatedString {
    append(written)
    addStyle(SpanStyle(color), 0, 1)
    val at = if (query.isEmpty()) -1 else written.indexOf(query, 1, true)
    if (at > 0) addStyle(SpanStyle(color), at, at + query.length)
}
