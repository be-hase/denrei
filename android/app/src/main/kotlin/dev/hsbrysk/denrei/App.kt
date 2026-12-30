package dev.hsbrysk.denrei

import android.app.Application
import android.content.Context
import android.content.res.Configuration
import android.os.Build
import androidx.core.content.edit
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.ProcessLifecycleOwner
import dev.hsbrysk.denrei.core.DeviceCore
import dev.hsbrysk.denrei.core.DeviceKeys
import dev.hsbrysk.denrei.core.Discovery
import dev.hsbrysk.denrei.core.HostStore
import dev.hsbrysk.denrei.core.NetworkWatch
import dev.hsbrysk.denrei.core.Service
import dev.hsbrysk.denrei.core.Vault
import dev.hsbrysk.denrei.model.AppModel
import dev.hsbrysk.denrei.model.Attention
import dev.hsbrysk.denrei.model.ImageCache
import dev.hsbrysk.denrei.model.Kept
import dev.hsbrysk.denrei.model.Log
import dev.hsbrysk.denrei.model.Notifications
import dev.hsbrysk.denrei.model.Preferences
import dev.hsbrysk.denrei.model.objects
import dev.hsbrysk.denrei.model.parseObject
import dev.hsbrysk.denrei.model.str
import dev.hsbrysk.denrei.model.strings
import dev.hsbrysk.denrei.model.VideoPreparation
import java.io.File

class App : Application() {
    lateinit var preferences: Preferences
        private set
    lateinit var lock: AppLock
        private set

    /** Null when this device's keys, or the list of Macs, can't be read. */
    var model: AppModel? = null
        private set
    lateinit var attention: Attention
        private set
    private lateinit var discovery: Discovery
    private var push: Push? = null

    override fun onCreate() {
        super.onCreate()
        Strings.load(this)
        VideoPreparation.tidy(this)
        val kept = KeptInPreferences(this)
        preferences = Preferences(kept)
        lock = AppLock(preferences)
        attention = Attention(kept)
        val main = mainExecutor
        model = try {
            val vault = Vault(this)
            val store = HostStore(vault)
            val core = DeviceCore(
                DeviceKeys.load(vault), store, BuildConfig.GATEWAY, BuildConfig.NOTIFY_KEY, BuildConfig.APPLICATION_ID, BuildConfig.VERSION_NAME,
                BuildConfig.VERSION_CODE, main,
            ) { model }
            push = Push.of(this)
            AppModel(
                core, store, kept, ImageCache(File(cacheDir, "attachments")), preferences, attention, "${Build.MANUFACTURER} ${Build.MODEL}",
                Notifications(core, kept, preferences, push),
            )
        } catch (e: Exception) {
            Log.add("cannot start: $e")
            null
        }
        model?.attentionChanged = { AttentionWidget.update(this, attention.shown()) }
        discovery = Discovery(this, main) { model?.services(it) }
        val network = NetworkWatch(this, main) { model?.network(it) }
        ProcessLifecycleOwner.get().lifecycle.addObserver(object : DefaultLifecycleObserver {
            override fun onStart(owner: LifecycleOwner) {
                network.start()
                discovery.start()
                model?.foreground()
            }

            override fun onStop(owner: LifecycleOwner) {
                model?.background()
                discovery.stop()
                model?.servicesStopped()
                network.stop()
            }
        })
    }

    /** Debug builds only: the services of a network the device isn't on, as JSON. */
    fun servicesForTest(json: String) {
        val list = parseObject("{\"list\":$json}")?.objects("list").orEmpty()
        model?.services(list.map { Service(it.str("name").orEmpty(), it.strings("addrs")) })
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        Strings.use(newConfig)
        push?.name()
        AttentionWidget.update(this, attention.shown())
    }
}

private class KeptInPreferences(context: Context) : Kept {
    private val preferences = context.getSharedPreferences("denrei", Context.MODE_PRIVATE)

    override fun get(key: String): String? = preferences.getString(key, null)

    override fun set(key: String, value: String?) = preferences.edit { if (value == null) remove(key) else putString(key, value) }
}
