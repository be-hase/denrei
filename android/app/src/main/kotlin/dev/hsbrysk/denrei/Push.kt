package dev.hsbrysk.denrei

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import com.google.firebase.FirebaseApp
import com.google.firebase.FirebaseOptions
import com.google.firebase.messaging.FirebaseMessaging
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage
import dev.hsbrysk.denrei.model.Log
import dev.hsbrysk.denrei.model.Notice
import dev.hsbrysk.denrei.model.Notifications
import dev.hsbrysk.denrei.model.NotifySystem
import dev.hsbrysk.denrei.ui.brand
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking

/** Notifications in Android and FCM (docs/spec/10-android-app.md#notifications). */
class Push private constructor(private val context: Context) : NotifySystem {
    private val manager = context.getSystemService(NotificationManager::class.java)

    init {
        name()
    }

    /** The channels, which the user sees in Android's settings: one for each kind. */
    fun name() {
        for ((group, name) in listOf(Notifications.ANSWER to tr("When work waits for you"), Notifications.DONE to tr("When work is finished"))) {
            manager.createNotificationChannel(NotificationChannel(group, name, NotificationManager.IMPORTANCE_HIGH))
        }
    }

    override val shows get() = manager.areNotificationsEnabled()
    override val asks
        get() = Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED

    override fun register(on: Boolean, done: (Boolean) -> Unit) {
        val messaging = FirebaseMessaging.getInstance()
        (if (on) messaging.register() else messaging.unregister()).addOnCompleteListener(context.mainExecutor) {
            it.exception?.let { e -> Log.add("cannot ${if (on) "register with" else "leave"} FCM: $e") }
            done(it.isSuccessful)
        }
    }

    override fun show(notice: Notice) {
        val opens = Intent(context, MainActivity::class.java).setIdentifier(notice.tag)
            .putExtra(MainActivity.HOST, notice.host).putExtra(MainActivity.SESSION, notice.session)
        val about = Bundle().apply {
            putString(MainActivity.HOST, notice.host)
            putString(MainActivity.SESSION, notice.session)
        }
        val builder = Notification.Builder(context, notice.group).setSmallIcon(R.drawable.ic_notification).setColor(brand)
            .setContentTitle(notice.title).setContentText(notice.text).setAutoCancel(true).addExtras(about)
            .setContentIntent(PendingIntent.getActivity(context, 0, opens, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT))
        // Silent: one alerts only for the rest of its group, which there isn't.
        if (notice.silent) builder.setGroup(SILENT).setGroupAlertBehavior(Notification.GROUP_ALERT_SUMMARY)
        manager.notify(notice.tag, 0, builder.build())
    }

    override fun shown(host: String, session: String?): List<String> = manager.activeNotifications.filter {
        val about = it.notification.extras
        it.tag != null && about.getString(MainActivity.HOST) == host && (session == null || about.getString(MainActivity.SESSION) == session)
    }.map { it.tag }

    override fun remove(tag: String) = manager.cancel(tag, 0)

    companion object {
        private const val SILENT = "silent"

        /** Null in a build without the gateway's key and a Firebase project. */
        fun of(context: Context): Push? {
            if (BuildConfig.NOTIFY_KEY.isEmpty()) return null
            FirebaseApp.initializeApp(
                context,
                FirebaseOptions.Builder().setProjectId(BuildConfig.FIREBASE_PROJECT).setGcmSenderId(BuildConfig.FIREBASE_SENDER)
                    .setApplicationId(BuildConfig.FIREBASE_APP).setApiKey(BuildConfig.FIREBASE_KEY).build(),
            )
            return Push(context)
        }
    }
}

/** What FCM delivers, also while the app doesn't run: Android starts it for this. */
class PushService : FirebaseMessagingService() {
    private val notifications get() = (application as App).model?.notifications

    override fun onRegistered(installationId: String) = runBlocking(Dispatchers.Main) { notifications?.registered(installationId) ?: Unit }

    /** Shown before it returns: the app may be stopped after. */
    override fun onMessageReceived(message: RemoteMessage) {
        val data = message.data
        val host = data["host"] ?: return
        val sealed = data["message"] ?: return
        runBlocking(Dispatchers.Main) { notifications?.arrived(host, sealed, data["replaces"].orEmpty()) }
    }
}
