package dev.hsbrysk.denrei.ui

import android.net.Uri
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.Chat
import androidx.compose.material.icons.automirrored.outlined.Chat
import androidx.compose.material.icons.filled.Computer
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.outlined.Computer
import androidx.compose.material.icons.outlined.Settings
import androidx.compose.material3.Badge
import androidx.compose.material3.BadgedBox
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.NavigationBarItemDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.navigation.NavBackStackEntry
import androidx.navigation.NavHostController
import androidx.navigation.compose.NavHost
import androidx.navigation.compose.composable
import androidx.navigation.compose.rememberNavController
import dev.hsbrysk.denrei.model.AppModel
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.RecentDirectory
import dev.hsbrysk.denrei.model.Tab
import dev.hsbrysk.denrei.tr

/** Where the app's screens lead. The tabs are one place, [HOME]; a session, a launch and a Mac open above it. */
class Screens(
    private val nav: NavHostController,
    private val model: AppModel,
    /** Opens the sheet that pairs a Mac. */
    val pair: () -> Unit,
    /** Opens New Session on a Mac, with a directory picked if one is given. */
    val newSession: (HostConnection, RecentDirectory?) -> Unit,
) {
    fun back() {
        // Twice in a row, it would leave an empty screen.
        if (nav.previousBackStackEntry != null) nav.popBackStack()
    }

    fun tab(tab: Tab) {
        model.tab = tab
        nav.popBackStack(HOME, false)
    }

    fun mac(host: HostConnection) = above("mac/${Uri.encode(host.id)}")

    fun session(host: HostConnection, id: String) = ofSessions("session/${Uri.encode(host.id)}/${Uri.encode(id)}")

    fun launch(host: HostConnection, id: String) = ofSessions("launch/${Uri.encode(host.id)}/${Uri.encode(id)}")

    /** Whether that session's screen is the one shown. */
    fun shows(host: HostConnection, session: String): Boolean {
        val entry = nav.currentBackStackEntry ?: return false
        if (entry.text("host") != host.id) return false
        val id = entry.text("id")
        return id == session || host.launches[id]?.session == session
    }

    /** Back from it is the list of sessions, wherever it was opened. */
    private fun ofSessions(route: String) {
        model.tab = Tab.SESSIONS
        above(route)
    }

    /** In place of what was open there. */
    private fun above(route: String) = nav.navigate(route) {
        popUpTo(HOME)
        launchSingleTop = true
    }

    companion object {
        const val HOME = "home"
    }
}

@Composable
fun Navigation(locked: Boolean, lockScreen: @Composable () -> Unit) {
    val shell = LocalShell.current
    val model = shell.model
    val nav = rememberNavController()
    var pairing by rememberSaveable { mutableStateOf(false) }
    // Outlives the lock, which takes the sheet away.
    val written = remember(pairing) { PairingWritten() }
    /** The Mac New Session is open for. */
    var starting by rememberSaveable { mutableStateOf<String?>(null) }
    val screens = remember(nav, model) {
        Screens(nav, model, { pairing = true }) { host, recent ->
            val form = host.newSession(shell.preferences)
            recent?.let(form::place)
            starting = host.id
        }
    }
    // The controller keeps where the user was.
    val screensState = rememberSaveableStateHolder()
    if (locked) return lockScreen()
    // And each screen what it had open.
    screensState.SaveableStateProvider("screens") { Destinations(nav, screens) }
    LaunchedEffect(model.pendingLink) { if (model.pendingLink != null) pairing = true }
    OpensSession(screens, pairing) { starting = null }
    // The request of a launch that failed is to be changed.
    val changes = model.hosts.firstOrNull { it.launching.changeRequest }
    LaunchedEffect(changes) {
        changes?.launching?.changeSeen()
        changes?.let { screens.newSession(it, null) }
    }
    if (pairing) PairSheet(written) { pairing = false }
    model.host(starting)?.let { host ->
        NewSessionSheet(host, { starting = it.id }, { screens.launch(host, it) }, { screens.session(host, it) }) { starting = null }
    }
    model.shared?.let { ShareSheet(it) { model.shared = null } }
}

/** Opens a session named from elsewhere once it is listed; until then, the list shows. [closes]: New Session, which would cover it. */
@Composable
private fun OpensSession(screens: Screens, pairing: Boolean, closes: () -> Unit) {
    val model = LocalShell.current.model
    val target = model.openSession
    val session = model.opens
    LaunchedEffect(target, session, pairing) {
        if (target == null || pairing) return@LaunchedEffect
        closes()
        if (session == null) return@LaunchedEffect screens.tab(Tab.SESSIONS)
        model.opened()
        screens.session(session.host, session.id)
    }
}

@Composable
private fun Destinations(nav: NavHostController, screens: Screens) {
    NavHost(nav, Screens.HOME) {
        composable(Screens.HOME) { Home(screens) }
        composable("mac/{host}") { entry ->
            Host(entry, screens) { MacScreen(it, screens) }
        }
        composable("session/{host}/{id}") { entry ->
            Host(entry, screens) { host ->
                val session = host.sessions[entry.text("id")]
                if (session != null) SessionScreen(host, session, screens) else Gone(host, screens)
            }
        }
        composable("launch/{host}/{id}") { entry ->
            Host(entry, screens) { LaunchScreen(it, entry.text("id"), screens) }
        }
    }
}

/** The tab in front. Each keeps where it was scrolled to, and what it had open. */
@Composable
private fun Home(screens: Screens) {
    val model = LocalShell.current.model
    val tabs = rememberSaveableStateHolder()
    val tab = model.tab
    BackHandler(tab != Tab.SESSIONS) { model.tab = Tab.SESSIONS }
    tabs.SaveableStateProvider(tab.name) {
        when (tab) {
            Tab.SESSIONS -> SessionsScreen(screens)
            Tab.MACS -> MacsScreen(screens)
            Tab.SETTINGS -> SettingsScreen(screens)
        }
    }
}

/** The bar of the tabs. Sessions says how many of them need the user, on any Mac. */
@Composable
fun Tabs(screens: Screens) {
    val model = LocalShell.current.model
    NavigationBar {
        for (tab in Tab.entries) {
            val selected = tab == model.tab
            val waiting = if (tab == Tab.SESSIONS) model.hosts.sumOf { it.needsAttention } else 0
            NavigationBarItem(
                selected, { screens.tab(tab) },
                icon = {
                    BadgedBox({
                        if (waiting > 0) {
                            val spoken = tr("%lld sessions need you", waiting)
                            Badge(Modifier.semantics { contentDescription = spoken }, YELLOW, Color.White) { Text("$waiting") }
                        }
                    }) {
                        Icon(
                            when (tab) {
                                Tab.SESSIONS -> if (selected) Icons.AutoMirrored.Filled.Chat else Icons.AutoMirrored.Outlined.Chat
                                Tab.MACS -> if (selected) Icons.Filled.Computer else Icons.Outlined.Computer
                                Tab.SETTINGS -> if (selected) Icons.Filled.Settings else Icons.Outlined.Settings
                            },
                            null,
                        )
                    }
                },
                label = {
                    Text(
                        when (tab) {
                            Tab.SESSIONS -> tr("Sessions")
                            Tab.MACS -> tr("Macs")
                            Tab.SETTINGS -> tr("Settings")
                        },
                    )
                },
                colors = NavigationBarItemDefaults.colors(selectedTextColor = MaterialTheme.colorScheme.primary),
            )
        }
    }
}

private fun NavBackStackEntry.text(name: String) = arguments?.getString(name).orEmpty()

@Composable
private fun Host(entry: NavBackStackEntry, screens: Screens, content: @Composable (HostConnection) -> Unit) {
    val host = LocalShell.current.model.host(entry.text("host"))
    // Forgotten, here or at the Mac.
    if (host == null) return LaunchedEffect(Unit) { screens.back() }
    content(host)
}

/** The app was started again: the session comes once the Mac is connected, if it still has it. */
@Composable
private fun Gone(host: HostConnection, screens: Screens) {
    if (host.caughtUp) LaunchedEffect(Unit) { screens.back() }
    Screen({ Text(host.name) }, screens::back) { padding -> Column(Modifier.padding(padding)) { ConnectionCard(host) } }
}
