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
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily

/** The colours with a meaning of their own, legible as text on the page. */
@Immutable
data class Signals(
    val good: Color,
    val bad: Color,
    val warning: Color,
    val addedLine: Color,
    val removedLine: Color,
    val hunkLine: Color,
    /** Behind an instruction. */
    val bubble: Color,
    val faint: Color,
    val code: CodePalette,
)

private val lightSignals = Signals(
    good = Color(0xFF1B7A33), bad = Color(0xFFC02617), warning = Color(0xFF9A5200),
    addedLine = Color(0x2634C759), removedLine = Color(0x26FF3B30), hunkLine = Color(0x142B5BE8),
    bubble = Color(0x262B5BE8), faint = Color(0x0F000000),
    code = CodePalette(
        keyword = Color(0xFFAA0D91), string = Color(0xFFC41A16), number = Color(0xFF1C00CF), comment = Color(0xFF007400),
        annotation = Color(0xFF643820),
    ),
)

private val darkSignals = Signals(
    good = Color(0xFF4CD471), bad = Color(0xFFFF7A70), warning = Color(0xFFFFB454),
    addedLine = Color(0x3334C759), removedLine = Color(0x33FF453A), hunkLine = Color(0x1F8FB0FF),
    bubble = Color(0x522B5BE8), faint = Color(0x1AFFFFFF),
    code = CodePalette(
        keyword = Color(0xFFFC5FA3), string = Color(0xFFFC6A5D), number = Color(0xFF41A1C0), comment = Color(0xFF7F8C98),
        annotation = Color(0xFFFC5FA3),
    ),
)

private val LocalSignals = staticCompositionLocalOf { lightSignals }

val signals: Signals @Composable get() = LocalSignals.current

private val light = lightColorScheme(
    primary = Color(0xFF2B5BE8), onPrimary = Color.White,
    primaryContainer = Color(0xFFDDE5FF), onPrimaryContainer = Color(0xFF0A2A87),
    secondary = Color(0xFF555B6E), secondaryContainer = Color(0xFFE6E8F0), onSecondaryContainer = Color(0xFF1B1F2B),
    tertiary = Color(0xFF9A5200),
    background = Color.White, onBackground = Color(0xFF14161B), surface = Color.White, onSurface = Color(0xFF14161B),
    surfaceVariant = Color(0xFFF0F1F5), onSurfaceVariant = Color(0xFF5C616E),
    surfaceContainerLowest = Color.White, surfaceContainerLow = Color(0xFFF7F7FA), surfaceContainer = Color(0xFFF2F3F6),
    surfaceContainerHigh = Color(0xFFECEDF2), surfaceContainerHighest = Color(0xFFE6E7ED),
    outline = Color(0xFF9195A1), outlineVariant = Color(0xFFDADCE3), error = Color(0xFFC02617), surfaceTint = Color.Transparent,
)

private val dark = darkColorScheme(
    primary = Color(0xFF8FB0FF), onPrimary = Color(0xFF05226F),
    primaryContainer = Color(0xFF24408F), onPrimaryContainer = Color(0xFFDDE5FF),
    secondary = Color(0xFFBFC4D4), secondaryContainer = Color(0xFF2E323D), onSecondaryContainer = Color(0xFFE2E5EF),
    tertiary = Color(0xFFFFB454),
    background = Color.Black, onBackground = Color(0xFFECEDF1), surface = Color.Black, onSurface = Color(0xFFECEDF1),
    surfaceVariant = Color(0xFF22242A), onSurfaceVariant = Color(0xFFA3A8B5),
    surfaceContainerLowest = Color.Black, surfaceContainerLow = Color(0xFF121317), surfaceContainer = Color(0xFF17181D),
    surfaceContainerHigh = Color(0xFF1F2026), surfaceContainerHighest = Color(0xFF292B32),
    outline = Color(0xFF767B88), outlineVariant = Color(0xFF33363F), error = Color(0xFFFF7A70), surfaceTint = Color.Transparent,
)

@Composable
fun DenreiTheme(content: @Composable () -> Unit) {
    val isDark = isSystemInDarkTheme()
    CompositionLocalProvider(LocalSignals provides if (isDark) darkSignals else lightSignals) {
        MaterialTheme(if (isDark) dark else light, typography = Typography(), content = content)
    }
}

val TextStyle.mono get() = copy(fontFamily = FontFamily.Monospace)
