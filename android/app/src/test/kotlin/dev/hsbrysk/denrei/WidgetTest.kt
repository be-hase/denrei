package dev.hsbrysk.denrei

import android.app.Application
import android.content.Context
import android.content.res.Configuration
import android.widget.FrameLayout
import android.widget.TextView
import dev.hsbrysk.denrei.model.Attention
import org.junit.Assert.assertEquals
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(application = Application::class)
class WidgetTest {
    @Before
    fun strings() = useStrings()

    private fun context(night: Int): Context = RuntimeEnvironment.getApplication().run {
        createConfigurationContext(Configuration(resources.configuration).apply { uiMode = uiMode and Configuration.UI_MODE_NIGHT_MASK.inv() or night })
    }

    @Test
    fun `its title has the color of the Home Screen's look, not of the app's`() {
        val (light, dark) = context(Configuration.UI_MODE_NIGHT_NO) to context(Configuration.UI_MODE_NIGHT_YES)
        for ((app, home) in listOf(dark to light, light to dark)) {
            for ((count, color) in listOf(0 to R.color.widget_quiet, 1 to R.color.widget_text)) {
                val shown = AttentionWidget.views(app, Attention.Shown(count, null, 0)).apply(home, FrameLayout(home))
                assertEquals(home.getColor(color), shown.findViewById<TextView>(R.id.title).currentTextColor)
            }
        }
    }
}
