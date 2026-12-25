package dev.hsbrysk.denrei.ui

import android.net.Uri
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.navigation.NavBackStackEntry
import androidx.navigation.NavGraph.Companion.findStartDestination
import androidx.navigation.NavHostController
import androidx.navigation.compose.NavHost
import androidx.navigation.compose.composable
import androidx.navigation.compose.rememberNavController
import dev.hsbrysk.denrei.model.HostConnection

/** Where the app's screens lead. */
class Screens(private val nav: NavHostController) {
    fun back() {
        // Twice in a row on the list, it would leave an empty screen.
        if (nav.previousBackStackEntry != null) nav.popBackStack()
    }

    /** A Mac's sessions, from the list. */
    fun host(id: String) = nav.navigate("host/${Uri.encode(id)}") {
        popUpTo(nav.graph.findStartDestination().id)
        launchSingleTop = true
    }

    fun session(host: HostConnection, id: String) = above(host, "session/${Uri.encode(host.id)}/${Uri.encode(id)}")

    fun launch(host: HostConnection, id: String) = above(host, "launch/${Uri.encode(host.id)}/${Uri.encode(id)}")

    /** Whether that session's screen is the one shown. */
    fun shows(host: HostConnection, session: String): Boolean {
        val entry = nav.currentBackStackEntry ?: return false
        if (entry.text("host") != host.id) return false
        val id = entry.text("id")
        return id == session || host.launches[id]?.session == session
    }

    /** In place of what the Mac's sessions had open. */
    private fun above(host: HostConnection, route: String) = nav.navigate(route) {
        popUpTo("host/${Uri.encode(host.id)}")
        launchSingleTop = true
    }

    fun settings() = nav.navigate("settings") { launchSingleTop = true }
}

@Composable
fun Navigation(locked: Boolean, lockScreen: @Composable () -> Unit) {
    val model = LocalShell.current.model
    val nav = rememberNavController()
    val screens = remember(nav) { Screens(nav) }
    var pairing by rememberSaveable { mutableStateOf(false) }
    var openedSingle by rememberSaveable { mutableStateOf(false) }
    // The controller keeps where the user was.
    if (locked) return lockScreen()

    NavHost(nav, "hosts") {
        composable("hosts") { HostsScreen(screens) { pairing = true } }
        composable("settings") { SettingsScreen(screens) }
        composable("host/{host}") { entry ->
            Host(entry, screens) { SessionsScreen(it, screens) }
        }
        composable("session/{host}/{id}") { entry ->
            Host(entry, screens) { host ->
                val session = host.sessions[entry.text("id")]
                if (session != null) SessionScreen(host, session, screens) else Gone(host.online, screens)
            }
        }
        composable("launch/{host}/{id}") { entry ->
            Host(entry, screens) { LaunchScreen(it, entry.text("id"), screens) }
        }
    }
    LaunchedEffect(model.pendingLink) { if (model.pendingLink != null) pairing = true }
    LaunchedEffect(model.openHost, pairing) {
        // A Mac to show: one just paired, or a session named from outside.
        val id = model.openHost?.takeIf { !pairing } ?: return@LaunchedEffect
        model.openHost = null
        screens.host(id)
    }
    LaunchedEffect(Unit) {
        if (!openedSingle) {
            openedSingle = true
            model.hosts.singleOrNull()?.let { if (model.openHost == null && !pairing) screens.host(it.id) }
        }
    }
    if (pairing) PairSheet { pairing = false }
    model.shared?.let { ShareSheet(it) { model.shared = null } }
}

private fun NavBackStackEntry.text(name: String) = arguments?.getString(name).orEmpty()

@Composable
private fun Host(entry: NavBackStackEntry, screens: Screens, content: @Composable (HostConnection) -> Unit) {
    val host = LocalShell.current.model.host(entry.text("host"))
    // Forgotten, here or at the Mac.
    if (host != null) content(host) else LaunchedEffect(Unit) { screens.back() }
}

/** The app was started again: the session comes once the Mac is connected, if it still has it. */
@Composable
private fun Gone(online: Boolean, screens: Screens) {
    if (online) LaunchedEffect(Unit) { screens.back() } else Screen({}, screens::back) {}
}
