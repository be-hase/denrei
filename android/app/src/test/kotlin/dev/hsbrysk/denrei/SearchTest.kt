package dev.hsbrysk.denrei

import dev.hsbrysk.denrei.model.PastConversation
import dev.hsbrysk.denrei.model.found
import org.junit.Assert.assertEquals
import org.junit.Before
import org.junit.Test

/** The search among past conversations, as the iPhone's app has it (`ResumeTests.swift`). */
class SearchTest {
    @Before
    fun strings() = useStrings()

    @Test
    fun `past conversations are found by the words of their titles`() {
        val all = listOf("today" to "Fix the login", "yesterday" to "Café menu", "earlier" to "ログインを直す", "unknown" to null)
            .map { (id, title) -> PastConversation(id, title, null, available = true, atMac = false, mac = null, use = null) }
        fun ids(query: String) = all.found(query).map { it.id }
        assertEquals(all.map { it.id }, ids(" "))
        assertEquals(listOf("today"), ids(" LOGIN "))
        assertEquals(listOf("today"), ids("login fix"))
        assertEquals(listOf("today"), ids("ＬＯＧＩＮ"))
        assertEquals(listOf("yesterday"), ids("cafe"))
        assertEquals(listOf("earlier"), ids("ログイン"))
        assertEquals(listOf("unknown"), ids("untitled"))
        assertEquals(emptyList<String>(), ids("nothing like it"))
    }
}
