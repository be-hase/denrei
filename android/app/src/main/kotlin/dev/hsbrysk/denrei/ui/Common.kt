package dev.hsbrysk.denrei.ui

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.DialogWindowProvider
import androidx.core.view.WindowCompat
import androidx.fragment.app.FragmentActivity
import dev.hsbrysk.denrei.AppLock
import dev.hsbrysk.denrei.model.AppModel
import dev.hsbrysk.denrei.model.SessionModel
import dev.hsbrysk.denrei.tr
import kotlinx.coroutines.delay

/** The room at the sides of a session's texts, and of what else is on its screen. */
val sideMargin = 20.dp

/** What every screen uses. */
class Shell(val activity: FragmentActivity, val model: AppModel, val lock: AppLock) {
    val preferences get() = model.preferences
}

val LocalShell = staticCompositionLocalOf<Shell> { error("no shell") }

fun Context.copyText(text: String) {
    getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText("denrei", text))
}

// Dialogs. `null`, or false, is closed.

/** Asks before [action], which stops or loses something with [destructive]. */
@Composable
fun Confirm(
    title: String,
    message: String,
    action: String,
    destructive: Boolean = true,
    onDismiss: () -> Unit,
    onConfirm: () -> Unit,
) = AlertDialog(
    onDismissRequest = onDismiss,
    title = { Text(title) },
    text = if (message.isEmpty()) null else ({ Text(message, Modifier.verticalScroll(rememberScrollState())) }),
    confirmButton = {
        TextButton(
            onClick = {
                onDismiss()
                onConfirm()
            },
            colors = if (destructive) ButtonDefaults.textButtonColors(contentColor = signals.bad) else ButtonDefaults.textButtonColors(),
        ) { Text(action) }
    },
    dismissButton = { TextButton(onDismiss) { Text(tr("Cancel")) } },
)

@Composable
fun Told(title: String?, message: String, onDismiss: () -> Unit) = AlertDialog(
    onDismissRequest = onDismiss,
    title = title?.let { { Text(it) } },
    text = { SelectionContainer { Text(message, Modifier.verticalScroll(rememberScrollState())) } },
    confirmButton = { TextButton(onDismiss) { Text(tr("OK")) } },
)

/** Asks for a session's name. What is written when the lock takes it away is there the next time. */
@Composable
fun AskName(session: SessionModel, onDismiss: () -> Unit, onDone: (String) -> Unit) =
    AskName(remember { session.nameToEdit() }, session::keepName, onDismiss, onDone)

/** Asks for a name, [now] at first. [keep] gets what is written when the lock takes it away, [about] says what goes with it. */
@Composable
fun AskName(now: String, keep: (String) -> Unit, onDismiss: () -> Unit, onDone: (String) -> Unit, about: String? = null) {
    val lock = LocalShell.current.lock
    var text by remember { mutableStateOf(TextFieldValue(now, TextRange(0, now.length))) }
    DisposableEffect(Unit) { onDispose { if (lock.locked) keep(text.text) } }
    val focus = remember { FocusRequester() }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(tr("Rename")) },
        text = {
            OutlinedTextField(
                text, { text = it }, Modifier.fillMaxWidth().focusRequester(focus), label = { Text(tr("Label")) }, singleLine = true,
                supportingText = about?.let { { Text(it) } },
            )
        },
        confirmButton = {
            TextButton({
                onDismiss()
                onDone(text.text)
            }) { Text(tr("Rename")) }
        },
        dismissButton = { TextButton(onDismiss) { Text(tr("Cancel")) } },
    )
    LaunchedEffect(Unit) { focus.requestFocus() }
}

// Screens and sheets

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun Screen(
    title: @Composable () -> Unit,
    onBack: (() -> Unit)?,
    actions: @Composable RowScope.() -> Unit = {},
    close: Boolean = false,
    /** Under the title, where it stays. */
    below: @Composable () -> Unit = {},
    floating: @Composable () -> Unit = {},
    bottom: @Composable () -> Unit = {},
    content: @Composable (PaddingValues) -> Unit,
) = Scaffold(
    topBar = {
        // Rows scroll under it.
        Surface {
            Column {
                TopAppBar(
                    title = title,
                    navigationIcon = {
                        if (onBack != null) {
                            IconButton(onBack) {
                                if (close) {
                                    Icon(Icons.Default.Close, tr("Close"))
                                } else {
                                    Icon(Icons.AutoMirrored.Default.ArrowBack, tr("Back"))
                                }
                            }
                        }
                    },
                    actions = actions,
                )
                below()
            }
        }
    },
    bottomBar = bottom,
    floatingActionButton = floating,
    content = content,
)

/** A page over the whole screen, until it is closed. */
@Composable
fun FullSheet(
    title: String,
    onDismiss: () -> Unit,
    /** False while something is under way that isn't to be closed by accident. */
    dismissable: Boolean = true,
    actions: @Composable RowScope.() -> Unit = {},
    bottom: @Composable () -> Unit = {},
    content: @Composable (PaddingValues) -> Unit,
) = Dialog(
    { if (dismissable) onDismiss() },
    DialogProperties(usePlatformDefaultWidth = false, decorFitsSystemWindows = false, dismissOnClickOutside = false),
) {
    // A window of its own: its status bar is over the page too.
    val window = (LocalView.current.parent as? DialogWindowProvider)?.window
    val dark = isSystemInDarkTheme()
    if (window != null) {
        SideEffect {
            window.setDimAmount(0f)
            WindowCompat.getInsetsController(window, window.decorView).run {
                isAppearanceLightStatusBars = !dark
                isAppearanceLightNavigationBars = !dark
            }
        }
    }
    Surface(Modifier.fillMaxSize()) {
        Screen({ Text(title, maxLines = 1) }, onDismiss, actions, close = true, bottom = bottom, content = content)
    }
}

// Lists

@Composable
fun SectionTitle(text: String, modifier: Modifier = Modifier, above: Dp = 20.dp) = Text(
    text,
    modifier.fillMaxWidth().padding(start = 16.dp, end = 16.dp, top = above, bottom = 6.dp).semantics { heading() },
    color = MaterialTheme.colorScheme.primary, style = MaterialTheme.typography.titleSmall,
)

/** What explains the box above it. */
@Composable
fun Footnote(text: String, modifier: Modifier = Modifier, color: Color = MaterialTheme.colorScheme.onSurfaceVariant) =
    Text(text, modifier.padding(horizontal = 16.dp, vertical = 6.dp), color = color, style = MaterialTheme.typography.bodySmall)

/** Rows that belong together, on a fill of their own. */
@Composable
fun Group(modifier: Modifier = Modifier, around: Dp = 4.dp, content: @Composable ColumnScope.() -> Unit) = Surface(
    modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = around),
    RoundedCornerShape(16.dp), MaterialTheme.colorScheme.surfaceContainer,
) { Column(content = content) }

/** Between two rows of a [Group]: a gap that shows what is behind it. */
@Composable
fun Line() = HorizontalDivider(thickness = 2.dp, color = MaterialTheme.colorScheme.surface)

@Composable
fun ListRow(
    onClick: (() -> Unit)?,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    leading: (@Composable () -> Unit)? = null,
    trailing: (@Composable () -> Unit)? = null,
    content: @Composable ColumnScope.() -> Unit,
) {
    val color = if (enabled) LocalContentColor.current else LocalContentColor.current.copy(alpha = 0.4f)
    CompositionLocalProvider(LocalContentColor provides color) {
        Row(
            modifier.fillMaxWidth()
                .then(if (onClick != null) Modifier.clickable(enabled, role = Role.Button, onClick = onClick) else Modifier)
                .heightIn(min = 52.dp).padding(horizontal = 16.dp, vertical = 10.dp),
            Arrangement.spacedBy(12.dp), Alignment.CenterVertically,
        ) {
            leading?.invoke()
            Column(Modifier.weight(1f), Arrangement.spacedBy(2.dp), content = content)
            trailing?.invoke()
        }
    }
}

/** A row that opens what is picked there, with its value below. */
@Composable
fun ValueRow(title: String, value: String, enabled: Boolean = true, onClick: () -> Unit) = ListRow(
    onClick, enabled = enabled,
) {
    Text(title)
    Quiet(value, maxLines = 1)
}

@Composable
fun PickRow(title: String, about: String?, selected: Boolean, icon: ImageVector? = null, enabled: Boolean = true, onClick: () -> Unit) =
    ListRow(
        onClick, Modifier.semantics { this.selected = selected }, enabled,
        leading = icon?.let { { Icon(it, null, tint = MaterialTheme.colorScheme.onSurfaceVariant) } },
        trailing = { if (selected) Icon(Icons.Default.Check, null, tint = MaterialTheme.colorScheme.primary) },
    ) {
        Text(title)
        about?.let { Text(it, color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodySmall) }
    }

@Composable
fun SwitchRow(title: String, on: Boolean, enabled: Boolean = true, onChange: (Boolean) -> Unit) =
    ListRow(null, Modifier.toggleable(on, enabled, Role.Switch, onValueChange = onChange), enabled, trailing = {
        Switch(
            on, null, enabled = enabled,
            thumbContent = if (on) { { Icon(Icons.Default.Check, null, Modifier.size(SwitchDefaults.IconSize)) } } else null,
        )
    }) { Text(title) }

@Composable
fun MenuItem(text: String, icon: ImageVector? = null, destructive: Boolean = false, enabled: Boolean = true, onClick: () -> Unit) =
    DropdownMenuItem(
        { Text(text, color = if (destructive && enabled) signals.bad else Color.Unspecified) }, onClick, enabled = enabled,
        leadingIcon = icon?.let { { Icon(it, null, tint = if (destructive && enabled) signals.bad else LocalContentColor.current) } },
    )

// Small parts

val Ellipsis = androidx.compose.ui.text.style.TextOverflow.Ellipsis

@Composable
fun Quiet(text: String, modifier: Modifier = Modifier, maxLines: Int = Int.MAX_VALUE) = Text(
    text, modifier, MaterialTheme.colorScheme.onSurfaceVariant, maxLines = maxLines, overflow = Ellipsis,
    style = MaterialTheme.typography.bodySmall,
)

/** A mark and a text beside it. */
@Composable
fun Labeled(icon: ImageVector, text: String, modifier: Modifier = Modifier, color: Color = LocalContentColor.current, tint: Color = color) =
    Row(modifier, Arrangement.spacedBy(10.dp)) {
        Icon(icon, null, Modifier.size(20.dp), tint)
        Text(text, color = color)
    }

/** A warning: a yellow mark, and what it says in the text's own color. */
@Composable
fun Warned(text: String, modifier: Modifier = Modifier, bold: Boolean = false) = Row(modifier, Arrangement.spacedBy(6.dp)) {
    Icon(Icons.Default.Warning, null, Modifier.size(16.dp), signals.attention)
    Text(text, fontWeight = if (bold) FontWeight.Bold else null, style = MaterialTheme.typography.bodySmall)
}

@Composable
fun Spinner(size: Dp = 18.dp, modifier: Modifier = Modifier) = CircularProgressIndicator(modifier.size(size), strokeWidth = 2.dp)

@Composable
fun BigButton(text: String, enabled: Boolean = true, onClick: () -> Unit) =
    Button(onClick, Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp).heightIn(min = 48.dp), enabled) { Text(text) }

/** An outlined button in the app's colors: Material's own grays would read as a button that is off. */
@Composable
fun LinedButton(
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    color: Color = MaterialTheme.colorScheme.primary,
    contentPadding: PaddingValues = ButtonDefaults.ContentPadding,
    content: @Composable RowScope.() -> Unit,
) = OutlinedButton(
    onClick, modifier, enabled, colors = ButtonDefaults.outlinedButtonColors(contentColor = color),
    border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline), contentPadding = contentPadding, content = content,
)

/** A small button of words, large enough to touch. */
@Composable
fun SmallButton(text: String, enabled: Boolean = true, color: Color = MaterialTheme.colorScheme.primary, onClick: () -> Unit) = TextButton(
    onClick, enabled = enabled, contentPadding = PaddingValues(horizontal = 8.dp),
    colors = ButtonDefaults.textButtonColors(contentColor = color),
) { Text(text, style = MaterialTheme.typography.labelLarge) }

@Composable
fun Outlined(modifier: Modifier = Modifier, content: @Composable ColumnScope.() -> Unit) = Surface(
    modifier.fillMaxWidth(), RoundedCornerShape(12.dp), Color.Transparent,
    border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
) { Column(content = content) }

/** Nothing is here: what that means, and what to do. */
@Composable
fun Empty(icon: ImageVector, title: String, text: String, action: @Composable () -> Unit = {}) = Column(
    Modifier.fillMaxWidth().padding(horizontal = 32.dp, vertical = 56.dp),
    Arrangement.spacedBy(12.dp), Alignment.CenterHorizontally,
) {
    Icon(icon, null, Modifier.size(48.dp), MaterialTheme.colorScheme.outline)
    Text(title, style = MaterialTheme.typography.titleLarge)
    Text(
        text, color = MaterialTheme.colorScheme.onSurfaceVariant, textAlign = androidx.compose.ui.text.style.TextAlign.Center,
        style = MaterialTheme.typography.bodyMedium,
    )
    Spacer(Modifier.size(4.dp))
    action()
}

/** The clock, for texts that change with it. */
@Composable
fun now(every: Long): Long {
    var now by remember { mutableLongStateOf(System.currentTimeMillis()) }
    LaunchedEffect(every) {
        while (true) {
            now = System.currentTimeMillis()
            delay(every - now % every)
        }
    }
    return now
}

/** How long ago [since] was, in one unit. */
@Composable
fun Ago(since: Long, modifier: Modifier = Modifier) =
    Text(elapsed(now(60_000) - since), modifier, MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1, style = MaterialTheme.typography.labelSmall)

/** Clickable without the ripple, for what isn't a button to look at. */
@Composable
fun Modifier.tappable(onClick: () -> Unit) = clickable(remember { MutableInteractionSource() }, null, onClick = onClick)

/** Room under the last row too, for a button that floats over it. */
@Composable
fun PaddingValues.above(bottom: Dp): PaddingValues {
    val direction = androidx.compose.ui.platform.LocalLayoutDirection.current
    return PaddingValues(
        calculateLeftPadding(direction), calculateTopPadding(), calculateRightPadding(direction), calculateBottomPadding() + bottom,
    )
}
