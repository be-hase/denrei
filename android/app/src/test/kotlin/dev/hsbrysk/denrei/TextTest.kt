package dev.hsbrysk.denrei

import dev.hsbrysk.denrei.core.SpokenText
import dev.hsbrysk.denrei.model.Agent
import dev.hsbrysk.denrei.model.LaunchSettings
import dev.hsbrysk.denrei.model.SessionExport
import dev.hsbrysk.denrei.model.Shared
import dev.hsbrysk.denrei.model.readsBack
import dev.hsbrysk.denrei.ui.columnWidths
import dev.hsbrysk.denrei.ui.fileLine
import dev.hsbrysk.denrei.ui.modelLabel
import java.time.LocalDate
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

class TextTest {
    @Before
    fun strings() = useStrings()

    @Test
    fun `an input with a key twice doesn't read back`() {
        assertTrue(readsBack("""{"a":1,"b":{"a":2},"c":[{"a":1},{"a":2}]}"""))
        assertTrue(readsBack("""{"a":"{\"a\":1,\"a\":2}"}"""))
        assertFalse(readsBack("""{"a":1,"a":2}"""))
        assertFalse(readsBack("""{"x":[{"a":1,"a":2}]}"""))
        // The same key, written with an escape.
        assertFalse(readsBack("{\"a\":1,\"\\u0061\":2}"))
        assertFalse(readsBack("""{"a":"""))
    }

    @Test
    fun `a link to a file names its line`() {
        assertEquals("", fileLine("src/main.rs"))
        assertEquals("12", fileLine("src/main.rs:12"))
        assertEquals("12", fileLine("/a/b.rs:12:5"))
        assertEquals("7", fileLine("file:///a/b.rs#L7-L9"))
        assertNull(fileLine("https://example.com/a"))
        assertNull(fileLine("mailto:a@example.com"))
        assertNull(fileLine("//example.com/a"))
        assertNull(fileLine("#part"))
    }

    @Test
    fun `a table's wide columns share what the narrow ones leave`() {
        assertEquals(listOf(10, 20, 30), columnWidths(listOf(10, 20, 30), 100))
        assertEquals(listOf(10, 45, 45), columnWidths(listOf(10, 200, 300), 100))
        assertEquals(listOf(0, 0), columnWidths(listOf(5, 5), 0))
    }

    @Test
    fun `a reply is read without its marks`() {
        assertEquals(
            "Title\nDone: ran the tests\none\nCode block, 2 lines.\nThe end",
            SpokenText.of("# Title\n\nDone: **ran** `the tests`\n\n- one\n\n```sh\na\nb\n```\n\n---\nThe end"),
        )
        assertEquals("Code block, 1 line.", SpokenText.of("````\n```\n````"))
        assertTrue(SpokenText.isJapanese("テスト"))
        assertEquals(listOf("ab\ncd", "ef"), SpokenText.parts("ab\ncd\nef", 5))
    }

    @Test
    fun `an exported session's file has a name every system takes`() {
        val day = LocalDate.of(2026, 12, 21)
        assertEquals("shop 2026-12-21.md", SessionExport.fileName("shop", day))
        assertEquals("a-b-c 2026-12-21.md", SessionExport.fileName("a/b:c", day))
        assertEquals("session 2026-12-21.md", SessionExport.fileName("", day))
    }

    @Test
    fun `the chip shows the model that replies when none is set`() {
        assertEquals("Default" to null, modelLabel(LaunchSettings(), null, null, false, Agent.CLAUDE, emptyList()))
        val (name, effort) = modelLabel(LaunchSettings(model = "opus"), null, null, false, Agent.CLAUDE, emptyList())
        assertEquals("opus", name)
        assertNull(effort)
    }

    @Test
    fun `a shared page has its title and its link`() {
        assertEquals("A page\nhttps://example.com", Shared.instruction("A page", "https://example.com"))
        assertEquals("A page https://example.com", Shared.instruction("A page", "A page https://example.com"))
        assertEquals("A page", Shared.instruction("A page", null))
        assertEquals("written\nshared", Shared.appended("written \n", "shared"))
        assertEquals("shared", Shared.appended(" ", "shared"))
        assertEquals("written ", Shared.appended("written ", ""))
    }
}
