package dev.hsbrysk.denrei.ui

import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.Computer
import androidx.compose.material.icons.filled.Pending
import androidx.compose.material.icons.filled.RadioButtonUnchecked
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material.icons.filled.WifiOff
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import dev.hsbrysk.denrei.model.Activity
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.HostConnection.State
import dev.hsbrysk.denrei.tr

// How a Mac's connection shows (docs/spec/07-ios-app.md#macs). The app connects to every Mac by itself:
// the user is only asked once a try failed.

object ConnectionText {
    fun title(host: HostConnection): String = when (host.shown) {
        State.Online -> when {
            !host.overInternet -> tr("Connected · Local Network")
            host.hub != null -> tr("Connected · Through %@", host.hub!!)
            else -> tr("Connected · Internet")
        }
        State.Connecting -> tr("Connecting…")
        else -> tr("Not Connected")
    }

    /** How one Mac is connected, or how many of several are. */
    fun of(hosts: List<HostConnection>): String {
        hosts.singleOrNull()?.let { return title(it) }
        val (online, away) = hosts.count { it.online } to hosts.count { it.away }
        val connecting = hosts.size - online - away
        return listOfNotNull(
            tr("%lld connected", online).takeIf { online > 0 },
            tr("%lld connecting", connecting).takeIf { connecting > 0 },
            tr("%lld not connected", away).takeIf { away > 0 },
        ).joinToString(" · ")
    }

    /** What goes with the state: which side to update, how far connecting has got, or why it isn't connected. */
    fun detail(host: HostConnection): String? {
        val state = host.shown
        host.outdated?.takeIf { state != State.Online && state != State.Offline }?.let { return host.update(it) }
        return when (state) {
            State.Connecting -> host.note
            is State.Failed -> state.why
            State.Offline -> if (host.localOnly) tr("Local network only") else null
            State.Online -> null
        }
    }
}

/** Green online, blue while connecting, red after a failed try, grey otherwise. */
@Composable
fun stateColor(state: State): Color = when (state) {
    State.Online -> signals.green
    State.Connecting -> MaterialTheme.colorScheme.primary
    is State.Failed -> signals.red
    State.Offline -> MaterialTheme.colorScheme.onSurfaceVariant
}

@Composable
fun pulse(on: Boolean): Float {
    if (!on) return 1f
    val alpha by rememberInfiniteTransition(label = "pulse")
        .animateFloat(1f, 0.3f, infiniteRepeatable(tween(700), RepeatMode.Reverse), label = "alpha")
    return alpha
}

/** The Mac, green while it is online, with a dot in its state's colour that pulses while connecting. */
@Composable
fun HostIcon(host: HostConnection) = Box {
    Icon(
        Icons.Default.Computer, null, Modifier.size(28.dp),
        if (host.shown == State.Online) signals.green else MaterialTheme.colorScheme.onSurfaceVariant,
    )
    val around = MaterialTheme.colorScheme.surfaceContainer
    Box(
        Modifier.align(Alignment.BottomEnd).offset(3.dp, 2.dp).size(13.dp).background(around, CircleShape).border(2.dp, around, CircleShape)
            .padding(2.dp).alpha(pulse(host.shown == State.Connecting)).background(stateColor(host.shown), CircleShape),
    )
}

/** The Mac's state as a dot: green online, blue while connecting, a grey ring otherwise. */
@Composable
fun StateDot(host: HostConnection) {
    val spoken = ConnectionText.title(host)
    val dot = Modifier.size(8.dp).semantics { contentDescription = spoken }
    Box(
        if (host.away) {
            dot.border(1.5.dp, MaterialTheme.colorScheme.onSurfaceVariant, CircleShape)
        } else {
            dot.background(if (host.online) signals.green else MaterialTheme.colorScheme.primary, CircleShape)
        },
    )
}

/**
 * On a Mac's page, and above its sessions, while it isn't online. [named]: it says which Mac, as the
 * screen doesn't. [showsSessions]: those seen before are below it.
 */
@Composable
fun ConnectionCard(host: HostConnection, named: Boolean = false, showsSessions: Boolean = false, showsRoute: Boolean = false) {
    val model = LocalShell.current.model
    val state = host.shown
    Group {
        Column(Modifier.padding(16.dp), Arrangement.spacedBy(12.dp)) {
            Row(Modifier, Arrangement.spacedBy(10.dp), Alignment.CenterVertically) {
                when (state) {
                    State.Connecting -> Spinner()
                    is State.Failed -> Icon(Icons.Default.Warning, null, Modifier.size(20.dp), signals.red)
                    else -> Icon(Icons.Default.WifiOff, null, Modifier.size(20.dp), MaterialTheme.colorScheme.onSurfaceVariant)
                }
                Text(
                    when {
                        state == State.Connecting -> tr("Connecting…")
                        named -> tr("Not connected to %@", host.name)
                        else -> tr("Not Connected")
                    },
                    Modifier.weight(1f),
                    style = MaterialTheme.typography.titleMedium,
                )
                host.connectingSince?.takeIf { state == State.Connecting }?.let { Quiet(Activity.elapsed((now(1000) - it) / 1000)) }
            }
            val progress = host.progress
            if (state == State.Connecting && progress != null) Steps(progress, host.hub)
            // Where the last try failed.
            if (showsRoute) host.route?.let { RouteView(it, host.name) }
            val outdated = host.outdated
            val detail = when {
                outdated != null && state != State.Offline -> host.update(outdated)
                state == State.Connecting -> host.note ?: tr("Looking for the Mac…")
                state is State.Failed -> state.why
                else -> null
            }
            val seen = if (showsSessions && host.away) tr("These are its sessions as this device last saw them.") else null
            for (text in listOfNotNull(detail, seen)) {
                Text(text, color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodyMedium)
            }
            if (host.localOnly) {
                Quiet(tr("This Mac uses the local network only. Join its Wi-Fi, or share this iPhone's connection with it."))
            }
            if (state is State.Failed) Button({ model.connect(host.id) }) { Text(tr("Try Again")) }
        }
    }
}

/** An internet attempt's steps: the offer goes to the Mac, the Mac answers, and the two connect. */
@Composable
private fun Steps(progress: String, hub: String?) {
    val steps = if (hub != null) {
        listOf(tr("Ask %@", hub), tr("%@ answers", hub), tr("Connect through %@", hub))
    } else {
        listOf(tr("Ask the Mac"), tr("The Mac answers"), tr("Connect directly"))
    }
    val current = if (progress == "answered") 2 else 0
    Row(Modifier.fillMaxWidth()) {
        steps.forEachIndexed { i, text ->
            Column(Modifier.weight(1f), Arrangement.spacedBy(4.dp), Alignment.CenterHorizontally) {
                when {
                    i < current -> Icon(Icons.Default.CheckCircle, tr("Done"), tint = signals.green)
                    i == current -> Icon(
                        Icons.Default.Pending, tr("Under way"), Modifier.alpha(pulse(true)),
                        if (progress == "no_answer_yet") signals.attention else MaterialTheme.colorScheme.primary,
                    )
                    else -> Icon(Icons.Default.RadioButtonUnchecked, null, tint = MaterialTheme.colorScheme.outline)
                }
                Text(text, textAlign = TextAlign.Center, style = MaterialTheme.typography.labelSmall)
            }
        }
    }
}
