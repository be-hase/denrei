package dev.hsbrysk.denrei.ui

import android.util.LruCache
import androidx.compose.runtime.Immutable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import dev.snipme.highlights.Highlights
import dev.snipme.highlights.model.PhraseLocation
import dev.snipme.highlights.model.SyntaxLanguage
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/** What the parts of a program are written in: Xcode's colours, as on the iPhone. */
@Immutable
data class CodePalette(val keyword: Color, val string: Color, val number: Color, val comment: Color, val annotation: Color)

/** Colours code by its language, on the phone, with the Highlights library. */
object CodeColors {
    /** Longer code is shown in one colour, as on the iPhone. */
    const val MOST = 8_000

    /** Where the work is done: long code takes too much of a frame. */
    internal var on: CoroutineDispatcher = Dispatchers.Default

    private data class Block(val code: String, val language: SyntaxLanguage, val palette: CodePalette)

    // A block is made anew each time it is scrolled to.
    private val colored = LruCache<Block, AnnotatedString>(200)

    /** The languages whose comments begin with `#`. In the others it is something else, as `//` is in these. */
    private val hashed = setOf(
        SyntaxLanguage.COFFEESCRIPT, SyntaxLanguage.PERL, SyntaxLanguage.PYTHON, SyntaxLanguage.RUBY, SyntaxLanguage.SHELL,
    )

    private val lifetime = Regex("'(?=[A-Za-z_][A-Za-z0-9_]*(?!['A-Za-z0-9_]))")

    /** The language a Markdown block names. None is guessed for one it doesn't name. */
    fun language(name: String?): SyntaxLanguage? = when (name?.lowercase()) {
        "c", "h" -> SyntaxLanguage.C
        "cpp", "c++", "cc", "cxx", "hpp" -> SyntaxLanguage.CPP
        "dart" -> SyntaxLanguage.DART
        "java" -> SyntaxLanguage.JAVA
        "kotlin", "kt", "kts" -> SyntaxLanguage.KOTLIN
        "rust", "rs" -> SyntaxLanguage.RUST
        "csharp", "cs", "c#" -> SyntaxLanguage.CSHARP
        "coffeescript", "coffee" -> SyntaxLanguage.COFFEESCRIPT
        "javascript", "js", "jsx", "mjs", "cjs" -> SyntaxLanguage.JAVASCRIPT
        "perl", "pl" -> SyntaxLanguage.PERL
        "python", "py" -> SyntaxLanguage.PYTHON
        "ruby", "rb" -> SyntaxLanguage.RUBY
        "shell", "sh", "bash", "zsh" -> SyntaxLanguage.SHELL
        "swift" -> SyntaxLanguage.SWIFT
        "typescript", "ts", "tsx", "mts", "cts" -> SyntaxLanguage.TYPESCRIPT
        "go", "golang" -> SyntaxLanguage.GO
        "php" -> SyntaxLanguage.PHP
        else -> null
    }

    /** [code] as it was coloured before. */
    fun known(code: String, language: SyntaxLanguage, palette: CodePalette): AnnotatedString? = colored.get(Block(code, language, palette))

    /** [code] in colours; null where it stays in one. */
    suspend fun color(code: String, language: SyntaxLanguage, palette: CodePalette): AnnotatedString? =
        known(code, language, palette) ?: if (code.length > MOST) null else withContext(on) { made(code, language, palette) }

    private fun made(code: String, language: SyntaxLanguage, palette: CodePalette): AnnotatedString {
        val parts = Highlights.Builder(plain(code, language), language).build().getCodeStructure()
        return buildAnnotatedString {
            append(code)
            fun paint(color: Color, places: Set<PhraseLocation>) = places.forEach { addStyle(SpanStyle(color), it.start, it.end) }
            paint(palette.keyword, parts.keywords)
            paint(palette.number, parts.literals)
            paint(palette.annotation, parts.annotations)
            paint(palette.string, parts.strings)
            paint(palette.comment, parts.comments + parts.multilineComments)
        }.also { colored.put(Block(code, language, palette), it) }
    }

    /** The library takes every language's comments for comments: blanks in place of what isn't one here. */
    private fun plain(code: String, language: SyntaxLanguage) = when (language) {
        SyntaxLanguage.PHP -> code
        in hashed -> code.replace("//", "  ").replace("/*", "  ")
        // A lifetime's quote begins no string.
        SyntaxLanguage.RUST -> code.replace('#', ' ').replace(lifetime, " ")
        else -> code.replace('#', ' ')
    }
}
