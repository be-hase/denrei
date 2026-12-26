package dev.hsbrysk.denrei.ui

import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Computer
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextOverflow.Companion.Ellipsis
import androidx.compose.ui.unit.dp
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.Section
import dev.hsbrysk.denrei.model.SessionModel
import dev.hsbrysk.denrei.model.Shared
import dev.hsbrysk.denrei.model.readImage
import dev.hsbrysk.denrei.model.section
import dev.hsbrysk.denrei.tr

/** Which session something shared from another app is for. It goes in the composer there, to be sent. */
@Composable
fun ShareSheet(shared: Shared, onDismiss: () -> Unit) {
    val model = LocalShell.current.model
    val resolver = LocalContext.current.contentResolver
    fun choose(host: HostConnection, session: SessionModel) {
        session.draft = Shared.appended(session.draft, shared.text)
        shared.images.take(session.images.remaining).forEach { uri ->
            session.images.add(model.preferences.images) { resolver.openInputStream(uri)?.use { it.readImage() } }
        }
        if (!host.online) model.connect(host.id)
        model.openHost = host.id
        model.openSession = host.id to session.id
        onDismiss()
    }
    FullSheet(tr("Send to a Session"), onDismiss) { padding ->
        LazyColumn(Modifier.fillMaxSize(), contentPadding = padding) {
            item("shared") {
                Group {
                    if (shared.text.isNotEmpty()) {
                        Text(shared.text, Modifier.padding(16.dp), maxLines = 4, overflow = Ellipsis)
                    }
                    if (shared.images.isNotEmpty()) Quiet(tr("%lld images", shared.images.size), Modifier.padding(16.dp))
                }
            }
            if (model.hosts.isEmpty()) {
                item("empty") {
                    Empty(
                        Icons.Default.Computer, tr("No Macs yet"),
                        tr("Choose Pair a New Device in the Denrei menu on your Mac, then scan its QR code."),
                    )
                }
            }
            for (host in model.hosts) {
                item("host-${host.id}") { SectionTitle(host.name) }
                val sessions = host.sessions.values.filter { it.summary.section != Section.ENDED }.sortedByDescending { it.lastActivity }
                if (!host.online) {
                    item("away-${host.id}") {
                        Group {
                            Quiet(ConnectionText.title(host), Modifier.padding(16.dp))
                            if (!model.connects(host)) Row(Modifier.padding(start = 16.dp, bottom = 10.dp)) { RowConnectionButton(host) }
                        }
                    }
                }
                when {
                    sessions.isNotEmpty() -> items(sessions, { "${host.id}-${it.id}" }) { session ->
                        Group {
                            ListRow({ choose(host, session) }, leading = { AgentIcon(session.summary.agent, Modifier.size(22.dp)) }) {
                                Text(session.title, maxLines = 1, overflow = Ellipsis)
                            }
                        }
                    }
                    host.caughtUp -> item("none-${host.id}") { Footnote(tr("This Mac has no session that hasn't ended.")) }
                }
            }
        }
    }
}
