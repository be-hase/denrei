package dev.hsbrysk.denrei

import androidx.compose.ui.graphics.Color
import dev.hsbrysk.denrei.ui.CodeColors
import dev.hsbrysk.denrei.ui.CodePalette
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(application = android.app.Application::class, sdk = [35])
class CodeColorsTest {
    private val palette = CodePalette(Color.Red, Color.Green, Color.Blue, Color.Gray, Color.Cyan)

    /** The parts of [code] in [color]. */
    private suspend fun parts(language: String, code: String, color: Color): List<String> {
        val text = CodeColors.color(code, CodeColors.language(language)!!, palette)!!
        assertEquals(code, text.text)
        return text.spanStyles.filter { it.item.color == color }.sortedBy { it.start }.map { code.substring(it.start, it.end) }
    }

    @Test
    fun colorsByLanguage() = runTest {
        val code = "const a = 'x // y' // it's one\nreturn 10"
        assertEquals(listOf("const", "return"), parts("ts", code, palette.keyword))
        assertEquals(listOf("'x // y'"), parts("ts", code, palette.string))
        assertEquals(listOf("// it's one"), parts("ts", code, palette.comment))
        assertEquals(listOf("10"), parts("ts", code, palette.number))
    }

    @Test
    fun takesOnlyTheLanguagesOwnComments() = runTest {
        assertEquals(listOf("# half"), parts("python", "return x // 2 # half", palette.comment))
        assertEquals(listOf("return"), parts("python", "a // 2\nreturn", palette.keyword))
        assertEquals(emptyList<String>(), parts("c", "#include <a.h>", palette.comment))
        assertEquals(listOf("// b"), parts("rust", "#[derive(A)] // b", palette.comment))
    }

    @Test
    fun aLifetimeIsNoString() = runTest {
        assertEquals(listOf("'c'"), parts("rust", "fn f<'a>(x: &'a str) { 'c' }", palette.string))
    }

    @Test
    fun leavesTheRestInOneColor() = runTest {
        for (name in listOf(null, "", "json", "text")) assertNull(CodeColors.language(name))
        assertNull(CodeColors.color("a".repeat(CodeColors.MOST + 1), CodeColors.language("go")!!, palette))
    }
}
