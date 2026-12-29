package dev.hsbrysk.denrei.ui

import android.Manifest
import android.content.ActivityNotFoundException
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.net.Uri
import android.util.Base64
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.core.animate
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.gestures.rememberTransformableState
import androidx.compose.foundation.gestures.transformable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.ContentPaste
import androidx.compose.material.icons.filled.Image
import androidx.compose.material.icons.filled.PhotoCamera
import androidx.compose.material.icons.filled.PhotoLibrary
import androidx.compose.material.icons.filled.Terminal
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.blur
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.DialogWindowProvider
import androidx.core.content.FileProvider
import dev.hsbrysk.denrei.model.Attachment
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.ImageChip
import dev.hsbrysk.denrei.model.ImageDraft
import dev.hsbrysk.denrei.model.ImagePreparation
import dev.hsbrysk.denrei.model.Transfer
import dev.hsbrysk.denrei.model.Trouble
import dev.hsbrysk.denrei.model.readImage
import dev.hsbrysk.denrei.model.said
import dev.hsbrysk.denrei.model.words
import dev.hsbrysk.denrei.tr
import java.io.File
import java.text.NumberFormat
import kotlin.math.abs
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonPrimitive

/** The +: a menu with Commands, Photos, Camera, and Paste while the clipboard has an image. */
@Composable
fun AddImages(draft: ImageDraft, enabled: Boolean = true, commands: (() -> Unit)? = null) {
    val context = LocalContext.current
    val preferences = LocalShell.current.preferences
    val resolver = context.contentResolver
    var open by remember { mutableStateOf(false) }
    var photo by rememberSaveable { mutableStateOf<String?>(null) }
    val add = { uri: Uri -> draft.add(preferences.images) { resolver.openInputStream(uri)?.use { it.readImage() } } }
    val several = rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia(Transfer.MAX_PER_MESSAGE)) { picked ->
        picked.take(draft.remaining).forEach { add(it) }
    }
    val one = rememberLauncherForActivityResult(ActivityResultContracts.PickVisualMedia()) { it?.let(add) }
    val camera = rememberLauncherForActivityResult(ActivityResultContracts.TakePicture()) { taken ->
        val file = photo?.let(::File) ?: return@rememberLauncherForActivityResult
        photo = null
        if (taken) draft.add(preferences.images) { try { file.inputStream().use { it.readImage() } } finally { file.delete() } } else file.delete()
    }
    var refused by remember { mutableStateOf(false) }

    fun takePhoto() {
        val file = File(File(context.cacheDir, "photos").apply { mkdirs() }, "${System.currentTimeMillis()}.jpg")
        photo = file.path
        try {
            camera.launch(FileProvider.getUriForFile(context, "${context.packageName}.files", file))
        } catch (_: ActivityNotFoundException) {
            photo = null
        }
    }
    // The camera app asks for it too, as this app has a scanner that uses the camera itself.
    val permission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { if (it) takePhoto() else refused = true }
    if (refused) Told(null, tr("Denrei can't use the camera. Allow it in Android's settings.")) { refused = false }
    val full = draft.remaining == 0
    Box {
        IconButton({ open = true }, enabled = enabled) {
            Icon(Icons.Default.Add, tr("Add"), tint = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        DropdownMenu(open, { open = false }) {
            if (commands != null) {
                MenuItem(tr("Commands"), Icons.Default.Terminal) {
                    open = false
                    commands()
                }
            }
            MenuItem(tr("Photos"), Icons.Default.PhotoLibrary, enabled = !full) {
                open = false
                val images = PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly)
                if (draft.remaining > 1) several.launch(images) else one.launch(images)
            }
            if (hasCamera()) {
                MenuItem(tr("Camera"), Icons.Default.PhotoCamera, enabled = !full) {
                    open = false
                    val granted = context.checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED
                    if (granted) takePhoto() else permission.launch(Manifest.permission.CAMERA)
                }
            }
            // Asked without reading what it holds.
            val clipboard = context.getSystemService(android.content.ClipboardManager::class.java)
            if (clipboard.primaryClipDescription?.hasMimeType("image/*") == true) {
                MenuItem(tr("Paste"), Icons.Default.ContentPaste, enabled = !full) {
                    open = false
                    clipboard.primaryClip?.let { clip -> (0 until clip.itemCount).mapNotNull { clip.getItemAt(it).uri }.take(draft.remaining).forEach { add(it) } }
                }
            }
            if (full) Footnote(tr("Up to %lld images", Transfer.MAX_PER_MESSAGE))
        }
    }
}

/** The images of an instruction before it is sent: removable, with how each is doing. */
@Composable
fun ImageChips(draft: ImageDraft, locked: Boolean) {
    if (draft.isEmpty) return
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Row(Modifier.horizontalScroll(rememberScrollState()).padding(vertical = 8.dp), Arrangement.spacedBy(8.dp)) {
            draft.chips.forEach { Chip(it, locked) { draft.remove(it) } }
        }
        if (draft.tooMany) {
            Problem(tr("An instruction takes up to %lld images. Remove some to send it.", Transfer.MAX_PER_MESSAGE))
        }
        draft.chips.forEach { chip -> (chip.state as? ImageChip.State.Failed)?.let { Problem(it.why) } }
    }
}

@Composable
private fun Problem(text: String) = Text(text, color = signals.bad, style = MaterialTheme.typography.bodySmall)

@Composable
private fun Chip(chip: ImageChip, locked: Boolean, remove: () -> Unit) {
    val state = chip.state
    val name = tr("Image to send")
    val spoken = when (state) {
        ImageChip.State.Preparing -> tr("Getting ready")
        is ImageChip.State.Uploading ->
            tr("Uploading, %@", NumberFormat.getPercentInstance().format(state.received.toDouble() / maxOf(state.of, 1)))
        is ImageChip.State.Failed -> tr("Failed: %@", state.why)
        else -> tr("Ready")
    }
    Box {
        Box(
            Modifier.size(68.dp).clip(RoundedCornerShape(12.dp)).background(MaterialTheme.colorScheme.surfaceContainerHighest).semantics {
                contentDescription = name
                stateDescription = spoken
            },
            Alignment.Center,
        ) {
            chip.preview?.let { Image(it.asImageBitmap(), null, Modifier.fillMaxSize(), contentScale = ContentScale.Crop) }
            when (state) {
                ImageChip.State.Preparing -> Spinner(24.dp)
                is ImageChip.State.Uploading -> CircularProgressIndicator(
                    { state.received.toFloat() / maxOf(state.of, 1) }, Modifier.background(MaterialTheme.colorScheme.surface, CircleShape).padding(4.dp).size(24.dp),
                    strokeWidth = 3.dp,
                )
                is ImageChip.State.Failed -> Icon(
                    Icons.Default.Warning, null, Modifier.background(MaterialTheme.colorScheme.surface, CircleShape).padding(6.dp).size(20.dp),
                    signals.red,
                )
                else -> {}
            }
        }
        if (!locked) {
            IconButton(
                remove, Modifier.align(Alignment.TopEnd).size(28.dp).padding(3.dp),
                colors = IconButtonDefaults.iconButtonColors(Color.Black.copy(alpha = 0.6f), Color.White),
            ) { Icon(Icons.Default.Close, tr("Remove image"), Modifier.size(14.dp)) }
        }
    }
}

/** Images in the timeline: the Mac's preview at once; opened, the full image. */
@Composable
fun Thumbnails(attachments: List<Attachment>, host: HostConnection) {
    var viewing by remember { mutableStateOf<Attachment?>(null) }
    Row(Modifier.horizontalScroll(rememberScrollState()), Arrangement.spacedBy(6.dp)) {
        for (attachment in attachments) {
            val spoken = tr("Image, %lld by %lld", attachment.width, attachment.height)
            Box(
                Modifier.size(96.dp).clip(RoundedCornerShape(12.dp)).background(MaterialTheme.colorScheme.surfaceContainerHighest)
                    .clickable { viewing = attachment }.semantics { contentDescription = spoken },
                Alignment.Center,
            ) {
                val thumb = thumbnail(attachment)
                if (thumb != null) {
                    Image(thumb.asImageBitmap(), null, Modifier.fillMaxSize(), contentScale = ContentScale.Crop)
                } else {
                    Icon(Icons.Default.Image, null, tint = MaterialTheme.colorScheme.outline)
                }
            }
        }
    }
    viewing?.let {
        val images = attachments.map { one ->
            ViewedImage(one.id, tr("Image, %lld by %lld", one.width, one.height), { thumbnail(one) }) { host.image(one.id) }
        }
        ImageViewer(images, attachments.indexOf(it)) { viewing = null }
    }
}

@Composable
private fun thumbnail(attachment: Attachment): Bitmap? = remember(attachment.id, attachment.thumb) {
    runCatching { ImagePreparation.small(Base64.decode(attachment.thumb, Base64.DEFAULT), 400) }.getOrNull()
}

/** An image to open, called [name], as [fetch] gets it (from the cache, or the Mac), and [preview] until then. */
class ViewedImage(
    val id: String, val name: String, val preview: @Composable () -> Bitmap? = { null }, val fetch: suspend () -> ByteArray,
)

/** Images on the whole screen, one at a time from [first] on: a swipe to the side goes to the next, one down closes. */
@Composable
fun ImageViewer(images: List<ViewedImage>, first: Int, onDismiss: () -> Unit) {
    Dialog(onDismiss, DialogProperties(usePlatformDefaultWidth = false, decorFitsSystemWindows = false)) {
        // What is behind shows as it is once the image is pulled away.
        val window = (LocalView.current.parent as? DialogWindowProvider)?.window
        SideEffect { window?.setDimAmount(0f) }
        val pages = rememberPagerState(first) { images.size }
        val scope = rememberCoroutineScope()
        val density = LocalDensity.current
        val far = with(density) { 120.dp.toPx() }
        val fast = with(density) { 800.dp.toPx() }
        var height by remember { mutableIntStateOf(1) }
        var pulled by remember { mutableFloatStateOf(0f) }
        var settling by remember { mutableStateOf<Job?>(null) }
        var zoomed by remember { mutableStateOf(false) }
        Box(
            Modifier.fillMaxSize().onSizeChanged { height = it.height }
                .drawBehind { drawRect(Color.Black, alpha = 1f - (pulled / height).coerceIn(0f, 1f)) }
                .draggable(
                    rememberDraggableState { pulled = (pulled + it).coerceAtLeast(0f) },
                    Orientation.Vertical, enabled = !zoomed,
                    onDragStarted = { settling?.cancel() },
                    onDragStopped = { speed ->
                        val closes = pulled > 0f && (speed > fast || pulled > far && speed > -fast)
                        settling = scope.launch {
                            animate(pulled, if (closes) height.toFloat() else 0f, animationSpec = tween(150)) { at, _ -> pulled = at }
                            if (closes) onDismiss()
                        }
                    },
                ),
        ) {
            HorizontalPager(
                pages, Modifier.fillMaxSize().graphicsLayer { translationY = pulled },
                beyondViewportPageCount = 1, key = { images[it].id },
            ) { at ->
                ImagePage(images[at], at == pages.settledPage, abs(at - pages.currentPage) <= 1) { zoomed = it }
            }
            if (pulled == 0f) {
                IconButton(
                    onDismiss, Modifier.align(Alignment.TopStart).padding(top = 40.dp, start = 8.dp),
                    colors = IconButtonDefaults.iconButtonColors(Color.Black.copy(alpha = 0.5f), Color.White),
                ) { Icon(Icons.Default.Close, tr("Close")) }
                if (images.size > 1) {
                    Text(
                        "${pages.currentPage + 1} / ${images.size}",
                        Modifier.align(Alignment.TopCenter).padding(top = 48.dp)
                            .background(Color.Black.copy(alpha = 0.5f), CircleShape).padding(horizontal = 12.dp, vertical = 6.dp),
                        color = Color.White, style = MaterialTheme.typography.labelLarge,
                    )
                }
            }
        }
    }
}

/**
 * One image, zoomable. [current] is whether it is the one shown: swiped away, it goes back to its
 * whole size. [near] is whether it is that one or next to it: only these are held in memory.
 */
@Composable
private fun ImagePage(viewed: ViewedImage, current: Boolean, near: Boolean, onZoomed: (Boolean) -> Unit) {
    var image by remember { mutableStateOf<Bitmap?>(null) }
    var error by remember { mutableStateOf<String?>(null) }
    var scale by remember { mutableFloatStateOf(1f) }
    var offset by remember { mutableStateOf(Offset.Zero) }
    var size by remember { mutableStateOf(IntSize.Zero) }
    LaunchedEffect(viewed.id, near) {
        if (!near) image = null
        if (!near || image != null) return@LaunchedEffect
        error = null
        try {
            val data = viewed.fetch()
            image = withContext(Dispatchers.Default) { ImagePreparation.small(data, Transfer.MAX_SIDE) }
            if (image == null) error = tr("This image can't be read.")
        } catch (e: Trouble) {
            error = e.words(JsonPrimitive("image")).said()
        }
    }
    LaunchedEffect(current) {
        if (!current) {
            scale = 1f
            offset = Offset.Zero
        }
    }
    LaunchedEffect(current, scale > 1f) { if (current) onZoomed(scale > 1f) }

    /** How far the image can move to each side before its edge comes in. */
    fun room(): Offset {
        val shown = image ?: return Offset.Zero
        val fit = minOf(size.width / shown.width.toFloat(), size.height / shown.height.toFloat())
        return Offset(
            ((shown.width * fit * scale - size.width) / 2).coerceAtLeast(0f),
            ((shown.height * fit * scale - size.height) / 2).coerceAtLeast(0f),
        )
    }
    val moves = rememberTransformableState { zoom, pan, _ ->
        if (image == null) return@rememberTransformableState
        scale = (scale * zoom).coerceIn(1f, 6f)
        val room = room()
        offset = Offset((offset.x + pan.x).coerceIn(-room.x, room.x), (offset.y + pan.y).coerceIn(-room.y, room.y))
    }
    Box(
        Modifier.fillMaxSize().onSizeChanged { size = it }.pointerInput(Unit) {
            detectTapGestures(onDoubleTap = {
                if (image == null) return@detectTapGestures
                scale = if (scale > 1f) 1f else 3f
                offset = Offset.Zero
            })
        }.transformable(moves, canPan = { pan ->
            // At its edge, a swipe to the side goes on to the next image.
            val room = room().x
            scale > 1f && (abs(pan.y) > abs(pan.x) || if (pan.x > 0) offset.x < room else offset.x > -room)
        }),
        Alignment.Center,
    ) {
        val full = image
        val why = error
        if (full != null) {
            Image(
                full.asImageBitmap(), viewed.name,
                Modifier.fillMaxSize().graphicsLayer(scale, scale, translationX = offset.x, translationY = offset.y),
            )
        } else if (why != null) {
            Column(Modifier.padding(32.dp), horizontalAlignment = Alignment.CenterHorizontally) {
                Text(tr("Couldn't open the image"), color = Color.White, style = MaterialTheme.typography.titleMedium)
                Text(why, color = Color.LightGray)
            }
        } else {
            viewed.preview()?.let { Image(it.asImageBitmap(), null, Modifier.fillMaxSize().blur(4.dp), contentScale = ContentScale.Fit) }
            CircularProgressIndicator(color = Color.White)
        }
    }
}
