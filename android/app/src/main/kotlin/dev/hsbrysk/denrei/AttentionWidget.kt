package dev.hsbrysk.denrei

import android.app.PendingIntent
import android.appwidget.AppWidgetManager
import android.appwidget.AppWidgetProvider
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.os.Build
import android.text.format.DateUtils
import android.view.View
import android.widget.RemoteViews
import dev.hsbrysk.denrei.model.Attention

/** The Home Screen widget: how many sessions need the user, as the app last saw them. */
class AttentionWidget : AppWidgetProvider() {
    override fun onUpdate(context: Context, manager: AppWidgetManager, ids: IntArray) {
        val shown = (context.applicationContext as App).attention.shown()
        manager.updateAppWidget(ids, views(context, shown))
    }

    companion object {
        /** Shows what the app has just seen, or the language it has just been given. */
        fun update(context: Context, shown: Attention.Shown) {
            val manager = AppWidgetManager.getInstance(context) ?: return
            val ids = manager.getAppWidgetIds(ComponentName(context, AttentionWidget::class.java))
            if (ids.isNotEmpty()) manager.updateAppWidget(ids, views(context, shown))
        }

        internal fun views(context: Context, shown: Attention.Shown) = RemoteViews(context.packageName, R.layout.attention).apply {
            fun line(id: Int, text: String?) {
                setTextViewText(id, text)
                setViewVisibility(id, if (text.isNullOrEmpty()) View.GONE else View.VISIBLE)
            }
            if (shown.seen == null) {
                line(R.id.title, tr("Unavailable"))
                line(R.id.count, null)
                line(R.id.name, tr("Open Denrei to update."))
                line(R.id.seen, null)
            } else {
                line(R.id.title, if (shown.count == 0) tr("All clear") else tr("Needs you"))
                line(R.id.count, "${shown.count}")
                line(R.id.name, shown.first?.name)
                line(
                    R.id.seen,
                    // The day too: nothing updates it until the app sees the sessions again.
                    DateUtils.formatDateTime(
                        context, shown.seen, DateUtils.FORMAT_SHOW_TIME or DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_NUMERIC_DATE,
                    ),
                )
            }
            // The mark alone has the color.
            setTextViewCompoundDrawablesRelative(R.id.title, if (shown.count > 0) R.drawable.ic_needs_you else 0, 0, 0, 0)
            val color = if (shown.count > 0) R.color.widget_text else R.color.widget_quiet
            // By its name, for the Home Screen to look up as it does the background: the app may be dark
            // where the device is light.
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                setColor(R.id.title, "setTextColor", color)
            } else {
                setTextColor(R.id.title, context.getColor(color))
            }
            setOnClickPendingIntent(R.id.widget, open(context, shown))
        }

        /** The app, at the session when only one needs the user. */
        private fun open(context: Context, shown: Attention.Shown): PendingIntent {
            val intent = Intent(context, MainActivity::class.java)
            shown.first?.takeIf { shown.count == 1 }?.let {
                intent.putExtra(MainActivity.HOST, it.host).putExtra(MainActivity.SESSION, it.session)
            }
            return PendingIntent.getActivity(context, 0, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        }
    }
}
