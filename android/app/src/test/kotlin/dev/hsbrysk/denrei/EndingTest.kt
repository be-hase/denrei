package dev.hsbrysk.denrei

import android.app.Application
import dev.hsbrysk.denrei.model.EndItem
import dev.hsbrysk.denrei.model.Op
import dev.hsbrysk.denrei.model.byTitle
import java.util.Locale
import kotlinx.serialization.json.JsonObject
import org.junit.Assert.assertEquals
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

/** With Android's own collator, which the JVM lacks. */
@RunWith(RobolectricTestRunner::class)
@Config(application = Application::class, sdk = [35])
class EndingTest {
    /** In the order of the iPhone's app (`EndItem.sorted`). Which script comes first is the system's to say. */
    private val lists = listOf(
        listOf("9", "010", "api", "API", "Café", "cafe b", "Fix 1", "fix 2", "Fix 10", "v0.2.9", "v0.2.12"),
        listOf("9", "010", "アイコン", "あとで", "ログイン", "修正 2", "修正 10"),
    )

    @Test
    fun `sessions to end are listed by title, 2 before 10`() {
        for (locale in listOf(Locale.JAPANESE, Locale.ENGLISH)) for (titles in lists) {
            useStrings(locale)
            val items = titles.map { EndItem(it, Op.sessionEnd(it, null), it, false, null, JsonObject(emptyMap())) }
            assertEquals(titles, items.reversed().byTitle().map { it.title })
        }
        useStrings()
    }
}
