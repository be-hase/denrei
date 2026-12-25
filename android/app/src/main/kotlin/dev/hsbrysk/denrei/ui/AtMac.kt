package dev.hsbrysk.denrei.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Computer
import androidx.compose.material.icons.outlined.Archive
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import dev.hsbrysk.denrei.model.AtMac
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.Op
import dev.hsbrysk.denrei.model.OpeningAtMac
import dev.hsbrysk.denrei.model.SessionModel
import dev.hsbrysk.denrei.model.TakeOver
import dev.hsbrysk.denrei.model.Trouble
import dev.hsbrysk.denrei.model.atMac
import dev.hsbrysk.denrei.model.atMacLabel
import dev.hsbrysk.denrei.model.commandAtMac
import dev.hsbrysk.denrei.model.main
import dev.hsbrysk.denrei.model.openingAtMac
import dev.hsbrysk.denrei.model.userText
import dev.hsbrysk.denrei.tr
import kotlinx.coroutines.launch

// Above the composer while something at the Mac has the conversation
// (docs/spec/07-ios-app.md#opening-it-at-the-mac).

@Composable
private fun Banner(icon: ImageVector, title: String, lines: List<String>, action: @Composable () -> Unit) = Surface(
    Modifier.fillMaxWidth().padding(start = 16.dp, end = 16.dp, top = 8.dp), RoundedCornerShape(16.dp), MaterialTheme.colorScheme.surfaceContainer,
) {
    Column(Modifier.padding(horizontal = 14.dp, vertical = 10.dp), Arrangement.spacedBy(8.dp)) {
        Row(Modifier, Arrangement.spacedBy(10.dp)) {
            Icon(icon, null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(title, style = MaterialTheme.typography.titleSmall)
                lines.forEach { Quiet(it) }
            }
        }
        Box(Modifier.align(Alignment.End)) { action() }
    }
}

private fun about(mac: AtMac?, queued: Boolean): String = when {
    mac == null -> tr("What you send here is delivered once it's closed there.")
    mac.place == "claude_app" -> when (mac.state) {
        "background" -> tr("Something still runs or is scheduled there. What you send here is delivered once that is over.")
        AtMac.WAITING -> tr("The Claude app waits for your answer. What you send here is delivered once it's done.")
        else -> tr("The Claude app is answering. What you send here is delivered once it's done.")
    }
    mac.place == "other" -> tr("Another program has it open. What you send here is delivered once it's closed there.")
    mac.place != "terminal" -> tr("What you send here is delivered once it's closed there.")
    mac.state == "suspended" -> tr("It's suspended in the terminal (Ctrl-Z). To continue here, bring it back with fg and close it there.")
    mac.hold == null -> tr("It can't be closed from here. It may be open in more than one terminal. Close it there to continue here.")
    mac.whenIdle -> tr("The terminal at the Mac is closed then, and what you send here is delivered.")
    mac.state == "idle" && mac.scheduled && !queued ->
        tr("To continue here, it is closed in the terminal at the Mac. Anything typed there but not sent is lost. What is scheduled in it runs again once you send something here.")
    mac.state == "idle" -> tr("To continue here, it is closed in the terminal at the Mac. Anything typed there but not sent is lost.")
    mac.state == AtMac.WAITING ->
        tr("It waits for your answer in the terminal. What you send here is queued, and delivered once the conversation is closed there.")
    mac.state == "background" ->
        tr("Something it started still runs there. What you send here is queued, and delivered once the conversation is closed in the terminal.")
    mac.state == AtMac.BUSY -> tr("What you send here is queued, and delivered once the conversation is closed in the terminal.")
    else -> tr("What you send here is delivered once it's closed there.")
}

/** What it does at the Mac, what the instructions sent here wait for, and Continue Here. */
@Composable
fun AtMacBanner(host: HostConnection, session: SessionModel) {
    val mac = session.atMac
    var sending by remember { mutableStateOf(false) }
    var asking by remember { mutableStateOf<AtMac?>(null) }
    var error by remember { mutableStateOf<String?>(null) }

    fun take(how: TakeOver, cancel: Boolean = false) {
        if (sending) return
        sending = true
        main.launch {
            try {
                host.send(Op.sessionTakeOver(session.id, how, cancel))
            } catch (e: Trouble) {
                error = e.userText
            } finally {
                sending = false
            }
        }
    }
    val title = when {
        mac?.whenIdle == true && mac.state != "suspended" -> tr("Continues Here Once the Mac Is Done")
        mac?.place == "claude_app" && mac.state == "background" -> tr("Open in the Claude App")
        else -> atMacLabel(mac)
    }
    Banner(Icons.Default.Computer, title, listOf(about(mac, session.summary.queue > 0))) {
        val hold = mac?.hold.orEmpty()
        when {
            mac == null || mac.hold == null && !mac.whenIdle -> {}
            sending || mac.closing -> Spinner()
            mac.whenIdle -> OutlinedButton({ take(TakeOver(hold), true) }, enabled = host.online) { Text(tr("Cancel")) }
            mac.state == "idle" -> Button({ take(TakeOver(hold)) }, enabled = host.online) { Text(tr("Continue Here")) }
            else -> Button({ asking = mac }, enabled = host.online) { Text(tr("Continue Here…")) }
        }
    }
    asking?.let { TakeOverQuestion(it, { asking = null }) { how -> take(how) } }
    error?.let { Told(tr("Couldn't do that"), it) { error = null } }
}

/** The session's Codex thread is archived: it goes on once it is taken out of the archive. */
@Composable
fun ArchivedBanner(host: HostConnection, session: SessionModel) {
    var sending by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    val lines = listOfNotNull(tr("To go on, unarchive it. It's back in the list at the Mac too then."), error)
    Banner(Icons.Outlined.Archive, tr("Archived"), lines) {
        if (sending) return@Banner Spinner()
        Button({
            sending = true
            error = null
            main.launch {
                try {
                    host.send(Op.sessionUnarchive(session.id))
                } catch (e: Trouble) {
                    error = e.userText
                } finally {
                    sending = false
                }
            }
        }, enabled = host.online) { Text(tr("Unarchive")) }
    }
}

/** Another Codex at the Mac has it: it goes on here in a copy, with what the composer has. */
@Composable
fun ElsewhereBanner(host: HostConnection, session: SessionModel, mac: AtMac, dictating: Boolean) {
    val app = mac.app
    val lines = listOfNotNull(
        // Why, before what can be done about it.
        if (app != null) {
            tr("Because of a limit in Codex, nothing can be sent from here while it's open in the %@ app.", app)
        } else {
            tr("Because of a limit in Codex, nothing can be sent from here while it's open in another Codex.")
        },
        when {
            // Quitting the app would stop what runs there.
            mac.working -> tr("To go on now, continue in a copy. The turn that is running won't be in it.")
            app != null -> tr("To go on, quit the %@ app on the Mac, or continue in a copy.", app)
            else -> tr("To go on, close it on the Mac, or continue in a copy.")
        },
        if (session.draft.isNotBlank() || !session.images.isEmpty) tr("What you've written is sent to the copy.") else null,
    )
    Banner(Icons.Default.Computer, atMacLabel(mac), lines) {
        if (session.copy.starting) {
            Spinner()
        } else {
            // While dictating, the words would miss the copy.
            Button({ host.continueInCopy(session) }, enabled = host.online && session.images.sendable && !dictating) {
                Text(tr("Continue in a Copy"))
            }
        }
    }
}

/** The command that opens the conversation in a terminal at the Mac. Once there is none, it closes. */
@Composable
fun OpenOnMacSheet(host: HostConnection, session: SessionModel, onDismiss: () -> Unit) {
    val context = LocalContext.current
    val command = session.commandAtMac(host)
    var copied by remember { mutableStateOf(false) }
    if (command == null) return LaunchedEffect(Unit) { onDismiss() }
    FullSheet(tr("Open on Mac"), onDismiss) { padding ->
        Column(Modifier.padding(padding).verticalScroll(rememberScrollState()).padding(16.dp), Arrangement.spacedBy(16.dp)) {
            Text(
                when (session.openingAtMac(host)) {
                    OpeningAtMac.THERE -> tr("Run this in a terminal on the Mac to continue this session there:")
                    OpeningAtMac.BESIDES ->
                        tr("Run this in a terminal on the Mac to open this session there too. You can go on using it here:")
                    OpeningAtMac.ONCE_ENDED ->
                        tr("Codex can't run this session in two places. End it here first, then run this in a terminal on the Mac:")
                },
            )
            Surface(Modifier.fillMaxWidth(), RoundedCornerShape(12.dp), MaterialTheme.colorScheme.surfaceContainer) {
                SelectionContainer { Text(command, Modifier.padding(12.dp), style = MaterialTheme.typography.bodyLarge.mono) }
            }
            Button({
                context.copyText(command)
                copied = true
            }) { Text(if (copied) tr("Copied") else tr("Copy")) }
            // `denrei resume`, which the denrei menu on the Mac runs too.
            if (command.startsWith("denrei resume ")) {
                Quiet(tr("Or choose it under Conversations from your iPhone in the denrei menu on the Mac."))
            }
        }
    }
}
