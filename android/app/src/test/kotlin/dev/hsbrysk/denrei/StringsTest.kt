package dev.hsbrysk.denrei

import java.io.File
import java.util.Locale
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class StringsTest {
    private val table = Json.parseToJsonElement(File(System.getProperty("denrei.strings")!!).readText()).jsonObject

    /** The texts the code names, here and in the core, as they are after their escapes. */
    private fun used(): Set<String> {
        val text = """"((?:[^"\\]|\\.)*)""""
        val call = Regex("""\b(?:tr|say)\(\s*$text""")
        val here = File(System.getProperty("denrei.sources")!!).walk().filter { it.extension == "kt" }
            .flatMap { file -> call.findAll(file.readText()).map { it.groupValues[1] } }
        val core = File(System.getProperty("denrei.core")!!)
        // `code = "text";` is a line of its table of the Mac's texts.
        val code = Regex("""\n\s+\w+\s*=\s*$text;""")
        val there = core.walk().filter { it.extension == "rs" }
            .flatMap { file -> file.readText().let { call.findAll(it) + code.findAll(it) }.map { it.groupValues[1] } }
        return (here + there)
            .map { Json.parseToJsonElement("\"${it.replace("\\$", "$").replace("\\'", "'")}\"").let { text -> (text as JsonPrimitive).content } }
            .toSet()
    }

    private fun forms(text: Any?): List<String> = when (text) {
        is JsonPrimitive -> listOf(text.content)
        is JsonObject -> text.values.map { (it as JsonPrimitive).content }
        else -> emptyList()
    }

    @Test
    fun `every text in the code has a Japanese one`() {
        val used = used()
        assertTrue("found ${used.size}", used.size > 300)
        assertEquals(emptyList<String>(), used.filter { forms((table[it] as? JsonObject)?.get("ja")).isEmpty() })
    }

    @Test
    fun `a translation has the holes of its key`() {
        // By number, as a text may name one twice.
        fun holes(text: String) = Regex("%(?:(\\d+)\\$)?(@|lld)").findAll(text)
            .mapIndexed { i, hole -> (hole.groupValues[1].toIntOrNull() ?: (i + 1)) to hole.groupValues[2] }.toSet()
        for (key in used()) {
            for (form in forms((table[key] as? JsonObject)?.get("ja"))) assertEquals(key, holes(key), holes(form))
        }
    }

    @Test
    fun `an Android text doesn't speak of an iPhone`() {
        useStrings()
        val shown = used().filter { "iPhone" in Strings.text(it, emptyArray()) || "Face ID" in Strings.text(it, emptyArray()) }
        assertEquals(emptyList<String>(), shown)
    }

    @Test
    fun `holes are filled in the order the language puts them`() {
        Strings.load("""{"%@ of %@":{"ja":"%2${'$'}@の%1${'$'}@"},"%lld left":{"en":{"one":"%lld is left","other":"%lld are left"}}}""", Locale.JAPANESE)
        assertEquals("BのA", tr("%@ of %@", "A", "B"))
        Strings.load("""{"%lld left":{"en":{"one":"%lld is left","other":"%lld are left"}}}""", Locale.ENGLISH)
        assertEquals("1 is left", tr("%lld left", 1))
        assertEquals("2 are left", tr("%lld left", 2))
        // What a hole is filled with isn't read for holes again.
        assertEquals("%@ and b", tr("%@ and %@", "%@", "b"))
    }
}
