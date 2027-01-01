package dev.hsbrysk.denrei

import android.app.UiModeManager
import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.os.Build
import android.os.Bundle
import android.view.WindowManager
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Lock
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.fragment.app.FragmentActivity
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import dev.hsbrysk.denrei.model.Appearance
import dev.hsbrysk.denrei.model.Log
import dev.hsbrysk.denrei.model.Shared
import dev.hsbrysk.denrei.ui.AskAboutNotifications
import dev.hsbrysk.denrei.ui.DenreiTheme
import dev.hsbrysk.denrei.ui.LocalShell
import dev.hsbrysk.denrei.ui.Navigation
import dev.hsbrysk.denrei.ui.Shell
import kotlinx.coroutines.launch

/** The app's one activity. (The biometric prompt takes a [FragmentActivity].) */
class MainActivity : FragmentActivity() {
    private val app get() = application as App

    /** Before Android 12, the appearance chosen is this activity's own ([show]). */
    override fun attachBaseContext(base: Context) {
        super.attachBaseContext(base)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) return
        val night = when ((base.applicationContext as App).preferences.appearance) {
            Appearance.SYSTEM -> return
            Appearance.LIGHT -> Configuration.UI_MODE_NIGHT_NO
            Appearance.DARK -> Configuration.UI_MODE_NIGHT_YES
        }
        // Only what it sets is changed.
        applyOverrideConfiguration(Configuration().apply { uiMode = night })
    }

    /** Shows the app as [appearance] says: the activity is made anew for it. */
    fun show(appearance: Appearance) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return recreate()
        // Android keeps it, for the screen it shows as the app starts too.
        getSystemService(UiModeManager::class.java).setApplicationNightMode(
            when (appearance) {
                Appearance.SYSTEM -> UiModeManager.MODE_NIGHT_AUTO
                Appearance.LIGHT -> UiModeManager.MODE_NIGHT_NO
                Appearance.DARK -> UiModeManager.MODE_NIGHT_YES
            },
        )
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        // Made again (turned, or brought back), it was opened with the same intent before.
        if (savedInstanceState == null) opened(intent)
        setContent { DenreiTheme { Surface(Modifier.fillMaxSize()) { Content() } } }
    }

    override fun onStart() {
        super.onStart()
        app.lock.returned()
    }

    override fun onStop() {
        super.onStop()
        // Made anew at once, for another language say, it wasn't left.
        if (!isChangingConfigurations) app.lock.left()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        opened(intent)
    }

    /** Another app may have written it: what can't be read, the first look at an extra included, opens nothing. */
    private fun opened(intent: Intent) {
        runCatching { open(intent) }.onFailure { Log.add("cannot read what to open: $it") }
    }

    private fun open(intent: Intent) {
        val model = app.model ?: return
        if (intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0) return
        // An emulator doesn't see the Mac's network (scripts/android-emulator.py).
        if (BuildConfig.DEBUG) intent.getStringExtra("denrei.services")?.let(app::servicesForTest)
        val session = intent.getStringExtra(SESSION)
        val host = intent.getStringExtra(HOST)
        if (host != null && session != null) model.openSession(host, session)
        Shared.of(intent, packageName)?.let(model::share)
        val link = intent.data ?: return
        // Asked about before anything is sent (PairSheet).
        if (link.scheme == "denrei" && link.host == "pair") model.pendingLink = link.toString()
    }

    /** With the lock on, the screen of recent apps doesn't show the sessions. */
    private fun hide(on: Boolean) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            setRecentsScreenshotEnabled(!on)
        } else if (on) {
            window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        } else {
            window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
        }
    }

    @Composable
    private fun Content() {
        val model = app.model
        if (model == null) {
            Problem(
                tr("Denrei can't start"),
                tr("This device's key or its list of Macs can't be read. To start over, clear Denrei's storage in Android's settings, then pair again."),
            )
            return
        }
        val lock = app.lock
        LaunchedEffect(model.preferences.appLock) { hide(model.preferences.appLock) }
        CompositionLocalProvider(LocalShell provides remember { Shell(this, model, lock) }) {
            // Dialogs and sheets are the screens' own: nothing stays above the lock screen.
            Navigation(lock.locked) { LockScreen(lock) }
            if (!lock.locked) AskAboutNotifications(model.notifications)
        }
    }

    @Composable
    private fun LockScreen(lock: AppLock) {
        LaunchedEffect(Unit) {
            repeatOnLifecycle(Lifecycle.State.RESUMED) { if (lock.asks) lock.unlock(this@MainActivity) }
        }
        Column(
            Modifier.fillMaxSize().padding(32.dp), Arrangement.spacedBy(16.dp, Alignment.CenterVertically),
            Alignment.CenterHorizontally,
        ) {
            Icon(Icons.Default.Lock, null, Modifier.size(40.dp), MaterialTheme.colorScheme.onSurfaceVariant)
            Text(tr("Denrei is locked"), style = MaterialTheme.typography.titleLarge)
            Button({ lifecycleScope.launch { lock.unlock(this@MainActivity) } }) { Text(tr("Unlock")) }
        }
    }

    @Composable
    private fun Problem(title: String, text: String) = Column(
        Modifier.fillMaxSize().padding(32.dp), Arrangement.spacedBy(12.dp, Alignment.CenterVertically), Alignment.CenterHorizontally,
    ) {
        Text(title, style = MaterialTheme.typography.titleLarge)
        Text(text, textAlign = TextAlign.Center)
    }

    companion object {
        /** The session the widget or a notification opens, and its Mac. */
        const val HOST = "denrei.host"
        const val SESSION = "denrei.session"
    }
}
