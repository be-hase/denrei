package dev.hsbrysk.denrei.ui

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily

// Both apps have the same colors: the blue of the app's icon (the iPhone's accent color), and for the
// rest what the iPhone's app shows, iOS's own. How things are laid out and drawn is Material's.

private val BLUE = Color(0xFF2B5BE8)
private val BRIGHT_BLUE = Color(0xFF3B7DFF)

/** Also behind white text, in light and dark. */
val YELLOW = Color(0xFFB88200)
private val BRIGHT_YELLOW = Color(0xFFFFC53D)

/** For what Android draws. */
val brand = BLUE.toArgb()

/** The colors with a meaning of their own. */
@Immutable
data class Signals(
    /** Legible as small text on the page, as the iPhone's `TextColors`. */
    val good: Color,
    val bad: Color,
    /**
     * For the mark of what waits for the user's answer, and of a warning ([Warned]), which its shape
     * tells apart: text beside it has the color of any other text.
     */
    val attention: Color,
    /** For a mark, a dot or a border, or behind white text: too light for text on a light page. */
    val green: Color,
    val red: Color,
    val addedLine: Color,
    val removedLine: Color,
    val hunkLine: Color,
    /** Behind an instruction. */
    val bubble: Color,
    val faint: Color,
    val code: CodePalette,
)

private val lightSignals = Signals(
    good = Color(0xFF12732E), bad = Color(0xFFC7171C), attention = YELLOW,
    green = Color(0xFF34C759), red = Color(0xFFFF383C),
    addedLine = Color(0x2634C759), removedLine = Color(0x26FF383C), hunkLine = BLUE.copy(alpha = 0.08f),
    bubble = BLUE.copy(alpha = 0.15f), faint = Color(0x1F000000),
    code = CodePalette(
        keyword = Color(0xFFAA0D91), string = Color(0xFFC41A16), number = Color(0xFF1C00CF), comment = Color(0xFF007400),
        annotation = Color(0xFF643820),
    ),
)

private val darkSignals = Signals(
    good = Color(0xFF30D158), bad = Color(0xFFFF7870), attention = BRIGHT_YELLOW,
    green = Color(0xFF30D158), red = Color(0xFFFF4245),
    addedLine = Color(0x2630D158), removedLine = Color(0x26FF4245), hunkLine = BRIGHT_BLUE.copy(alpha = 0.08f),
    bubble = BRIGHT_BLUE.copy(alpha = 0.32f), faint = Color(0x1FFFFFFF),
    code = CodePalette(
        keyword = Color(0xFFFC5FA3), string = Color(0xFFFC6A5D), number = Color(0xFF41A1C0), comment = Color(0xFF7F8C98),
        annotation = Color(0xFFFC5FA3),
    ),
)

private val LocalSignals = staticCompositionLocalOf { lightSignals }

val signals: Signals @Composable get() = LocalSignals.current

// `surfaceVariant` is no other surface's color: Material picks a text's color by the color behind it,
// and would make the text on such a surface gray.

private val light = lightColorScheme(
    primary = BLUE, onPrimary = Color.White,
    primaryContainer = Color(0xFFDDE5FF), onPrimaryContainer = Color(0xFF0A2A87),
    secondary = Color(0xFF8A8A8E), secondaryContainer = Color(0xFFDFE6FC), onSecondaryContainer = BLUE,
    tertiary = YELLOW,
    background = Color.White, onBackground = Color.Black, surface = Color.White, onSurface = Color.Black,
    surfaceVariant = Color(0xFFE8E8ED), onSurfaceVariant = Color(0xFF8A8A8E),
    surfaceContainerLowest = Color.White, surfaceContainerLow = Color(0xFFF4F4F5), surfaceContainer = Color(0xFFEFEFF0),
    surfaceContainerHigh = Color(0xFFF2F2F7), surfaceContainerHighest = Color(0xFFE9E9EB),
    outline = Color(0xFFC5C5C7), outlineVariant = Color(0xFFE8E8E8), error = Color(0xFFC7171C),
    inverseSurface = Color(0xFF2C2C2E), inverseOnSurface = Color.White, surfaceTint = Color.Transparent,
)

private val dark = darkColorScheme(
    primary = BRIGHT_BLUE, onPrimary = Color.White,
    primaryContainer = Color(0xFF24408F), onPrimaryContainer = Color(0xFFDDE5FF),
    secondary = Color(0xFF8D8D93), secondaryContainer = Color(0xFF1B2A4C), onSecondaryContainer = BRIGHT_BLUE,
    tertiary = BRIGHT_YELLOW,
    background = Color.Black, onBackground = Color.White, surface = Color.Black, onSurface = Color.White,
    surfaceVariant = Color(0xFF27272A), onSurfaceVariant = Color(0xFF8D8D93),
    surfaceContainerLowest = Color.Black, surfaceContainerLow = Color(0xFF151517), surfaceContainer = Color(0xFF1C1C1F),
    surfaceContainerHigh = Color(0xFF1C1C1E), surfaceContainerHighest = Color(0xFF262629),
    outline = Color(0xFF464649), outlineVariant = Color(0xFF2A2A2C), error = Color(0xFFFF7870),
    inverseSurface = Color(0xFFE5E5EA), inverseOnSurface = Color.Black, surfaceTint = Color.Transparent,
)

@Composable
fun DenreiTheme(isDark: Boolean = isSystemInDarkTheme(), content: @Composable () -> Unit) {
    CompositionLocalProvider(LocalSignals provides if (isDark) darkSignals else lightSignals) {
        MaterialTheme(if (isDark) dark else light, typography = Typography(), content = content)
    }
}

val TextStyle.mono get() = copy(fontFamily = FontFamily.Monospace)
