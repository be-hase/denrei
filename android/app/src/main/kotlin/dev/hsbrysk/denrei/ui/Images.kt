package dev.hsbrysk.denrei.ui

import android.Manifest
import android.content.ActivityNotFoundException
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.icu.text.MeasureFormat
import android.icu.util.Measure
import android.icu.util.MeasureUnit
import android.net.Uri
import android.util.Base64
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.annotation.OptIn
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
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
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
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Terminal
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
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
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalConfiguration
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
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.util.UnstableApi
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.ui.compose.SURFACE_TYPE_TEXTURE_VIEW
import androidx.media3.ui.compose.material3.Player as VideoPlayer
import androidx.media3.ui.compose.material3.PlayerDefaults
import dev.hsbrysk.denrei.model.Attachment
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.ImageChip
import dev.hsbrysk.denrei.model.ImageDraft
import dev.hsbrysk.denrei.model.ImagePreparation
import dev.hsbrysk.denrei.model.Transfer
import dev.hsbrysk.denrei.model.Trouble
import dev.hsbrysk.denrei.model.VideoPreparation
import dev.hsbrysk.denrei.model.readImage
import dev.hsbrysk.denrei.model.said
import dev.hsbrysk.denrei.model.words
import dev.hsbrysk.denrei.tr
import dev.hsbrysk.denrei.model.write
import java.io.File
import java.io.IOException
import java.text.NumberFormat
import java.util.UUID
import kotlin.math.abs
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonPrimitive

/**
 * The +: a menu with Commands, Photos, Camera, and Paste while the clipboard has an image.
 * [videoBytes]: the most the Mac takes of a video; null: images only.
 */
@Composable
fun AddImages(draft: ImageDraft, videoBytes: Int?, enabled: Boolean = true, commands: (() -> Unit)? = null) {
    val context = LocalContext.current
    val preferences = LocalShell.current.preferences
    val resolver = context.contentResolver
    var open by remember { mutableStateOf(false) }
    var photo by rememberSaveable { mutableStateOf<String?>(null) }
    val add = { uri: Uri -> draft.add(preferences.images) { resolver.openInputStream(uri)?.use { it.readImage() } } }
    val picked = { uri: Uri ->
        if (videoBytes != null && resolver.getType(uri)?.startsWith("video/") == true) {
            draft.addVideo { turn -> VideoPreparation.prepare(context, uri, videoBytes, turn) }
        } else {
            add(uri)
        }
    }
    val several = rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia(Transfer.MAX_PER_MESSAGE)) { uris ->
        uris.take(draft.remaining).forEach { picked(it) }
    }
    val one = rememberLauncherForActivityResult(ActivityResultContracts.PickVisualMedia()) { it?.let(picked) }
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
            MenuItem(if (videoBytes == null) tr("Photos") else tr("Photos and Videos"), Icons.Default.PhotoLibrary, enabled = !full) {
                open = false
                val images = PickVisualMediaRequest(
                    if (videoBytes == null) ActivityResultContracts.PickVisualMedia.ImageOnly else ActivityResultContracts.PickVisualMedia.ImageAndVideo,
                )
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
            if (full) {
                Footnote(
                    if (videoBytes == null) tr("Up to %lld images", Transfer.MAX_PER_MESSAGE) else tr("Up to %lld images and videos", Transfer.MAX_PER_MESSAGE),
                )
            }
        }
    }
}

/** The images and video of an instruction before it is sent: removable, with how each is doing. One tapped opens. */
@Composable
fun ImageChips(draft: ImageDraft, host: HostConnection, locked: Boolean) {
    if (draft.isEmpty) return
    val context = LocalContext.current
    var viewing by remember { mutableStateOf<ImageChip?>(null) }
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Row(Modifier.horizontalScroll(rememberScrollState()).padding(vertical = 8.dp), Arrangement.spacedBy(8.dp)) {
            draft.chips.forEach { Chip(it, locked, { viewing = it }) { draft.remove(it) } }
        }
        if (draft.tooMany) {
            Problem(
                if (draft.hasVideo) {
                    tr("An instruction takes up to %lld images and videos. Remove some to send it.", Transfer.MAX_PER_MESSAGE)
                } else {
                    tr("An instruction takes up to %lld images. Remove some to send it.", Transfer.MAX_PER_MESSAGE)
                },
            )
        }
        if (draft.tooManyVideos) Problem(tr("An instruction takes one video. Remove the others to send it."))
        draft.chips.forEach { chip -> (chip.state as? ImageChip.State.Failed)?.let { Problem(it.why) } }
    }
    viewing?.let { first ->
        val shown = draft.chips.filter { it.usable }
        val files = VideoPreparation.viewed(context)
        DisposableEffect(Unit) { onDispose { files.deleteRecursively() } }
        if (first in shown) ImageViewer(shown.map { viewed(it, host, files) }, shown.indexOf(first)) { viewing = null }
        else LaunchedEffect(Unit) { viewing = null }
    }
}

/** What a chip will be sent as: as it is here, or as the Mac has it. A player plays a file, kept in [files]. */
@Composable
private fun viewed(chip: ImageChip, host: HostConnection, files: File): ViewedImage {
    val video: suspend ((Float) -> Unit) -> File = { progress ->
        when (val data = chip.prepared?.data) {
            null -> host.video(chip.uploadedId.orEmpty(), progress)
            else -> File(files, "${UUID.randomUUID()}.mp4").also { file ->
                try {
                    withContext(Dispatchers.IO) {
                        files.mkdirs()
                        file.write(data)
                    }
                } catch (e: Exception) {
                    // Closed meanwhile, or no room: a part of it, or all, may be written.
                    file.delete()
                    throw e
                }
            }
        }
    }
    val name = if (chip.video) tr("Video to send") else tr("Image to send")
    return ViewedImage(chip.id, name, { chip.preview }, if (chip.video) video else null) { chip.prepared?.bytes() ?: host.image(chip.uploadedId.orEmpty()) }
}

@Composable
private fun Problem(text: String) = Text(text, color = signals.bad, style = MaterialTheme.typography.bodySmall)

@Composable
private fun Chip(chip: ImageChip, locked: Boolean, view: () -> Unit, remove: () -> Unit) {
    val state = chip.state
    val name = if (chip.video) tr("Video to send") else tr("Image to send")
    val spoken = when (state) {
        ImageChip.State.Preparing -> tr("Getting ready")
        is ImageChip.State.Uploading ->
            tr("Uploading, %@", NumberFormat.getPercentInstance().format(state.received.toDouble() / maxOf(state.of, 1)))
        is ImageChip.State.Failed -> tr("Failed: %@", state.why)
        else -> tr("Ready")
    }
    Box {
        Box(
            Modifier.size(68.dp).clip(RoundedCornerShape(12.dp)).background(MaterialTheme.colorScheme.surfaceContainerHighest)
                .clickable(chip.usable, onClick = view).semantics {
                    contentDescription = name
                    stateDescription = spoken
                },
            Alignment.Center,
        ) {
            chip.preview?.let { Image(it.asImageBitmap(), null, Modifier.fillMaxSize(), contentScale = ContentScale.Crop) }
            when (state) {
                ImageChip.State.Preparing -> Underway(null)
                is ImageChip.State.Uploading -> Underway(state.received.toFloat() / maxOf(state.of, 1))
                is ImageChip.State.Failed -> Icon(
                    Icons.Default.Warning, null, Modifier.background(MaterialTheme.colorScheme.surface, CircleShape).padding(6.dp).size(20.dp),
                    signals.red,
                )
                else -> {}
            }
            chip.seconds?.let { VideoLength(it, Modifier.align(Alignment.BottomCenter)) }
        }
        if (!locked) {
            IconButton(
                remove, Modifier.align(Alignment.TopEnd).size(32.dp).padding(3.dp),
                colors = IconButtonDefaults.iconButtonColors(Color.Black.copy(alpha = 0.6f), Color.White),
            ) { Icon(Icons.Default.Close, if (chip.video) tr("Remove video") else tr("Remove image"), Modifier.size(17.dp)) }
        }
    }
}

/** Over a picture that is being prepared, or uploaded: [done] of it, 0 to 1. */
@Composable
internal fun Underway(done: Float?) = Box(Modifier.fillMaxSize().background(Color.Black.copy(alpha = 0.4f)), Alignment.Center) {
    val track = Color.White.copy(alpha = 0.35f)
    if (done == null) {
        CircularProgressIndicator(Modifier.size(24.dp), Color.White, strokeWidth = 3.dp, trackColor = track)
    } else {
        CircularProgressIndicator({ done }, Modifier.size(24.dp), Color.White, strokeWidth = 3.dp, trackColor = track, gapSize = 0.dp)
    }
}

/** Marks a video, with how long it is, at the foot of its picture. */
@Composable
private fun VideoLength(seconds: Int, modifier: Modifier) = Row(
    modifier.fillMaxWidth().background(Brush.verticalGradient(listOf(Color.Transparent, Color.Black.copy(alpha = 0.75f))))
        .padding(start = 4.dp, end = 6.dp, top = 12.dp, bottom = 3.dp),
    Arrangement.SpaceBetween, Alignment.CenterVertically,
) {
    Icon(Icons.Default.PlayArrow, null, Modifier.size(14.dp), Color.White)
    // The picture doesn't grow with the text size, so this grows little.
    val size = MaterialTheme.typography.labelSmall.fontSize
    val scale = LocalDensity.current.fontScale
    Text(
        "${seconds / 60}:${"%02d".format(seconds % 60)}", color = Color.White, maxLines = 1,
        style = MaterialTheme.typography.labelSmall.copy(fontSize = size * (minOf(scale, 1.3f) / scale)),
    )
}

/** What it is, for TalkBack. */
@Composable
private fun spoken(attachment: Attachment): String {
    val seconds = attachment.seconds ?: return tr("Image, %lld by %lld", attachment.width, attachment.height)
    val units = MeasureFormat.getInstance(LocalConfiguration.current.locales[0], MeasureFormat.FormatWidth.WIDE)
    val parts = listOfNotNull((seconds / 60).takeIf { it > 0 }?.let { Measure(it, MeasureUnit.MINUTE) }, Measure(seconds % 60, MeasureUnit.SECOND))
    return tr("Video, %@", units.formatMeasures(*parts.toTypedArray()))
}

/** Images and videos in the timeline: the Mac's preview at once; opened, the full image. */
@Composable
fun Thumbnails(attachments: List<Attachment>, host: HostConnection) {
    var viewing by remember { mutableStateOf<Attachment?>(null) }
    Row(Modifier.horizontalScroll(rememberScrollState()), Arrangement.spacedBy(6.dp)) {
        for (attachment in attachments) {
            val spoken = spoken(attachment)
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
                attachment.seconds?.let { VideoLength(it, Modifier.align(Alignment.BottomCenter)) }
            }
        }
    }
    viewing?.let {
        val images = attachments.map { one ->
            val video = one.seconds?.let { _ -> suspend { progress: (Float) -> Unit -> host.video(one.id, progress) } }
            ViewedImage(one.id, spoken(one), { thumbnail(one) }, video) { host.image(one.id) }
        }
        ImageViewer(images, attachments.indexOf(it)) { viewing = null }
    }
}

@Composable
private fun thumbnail(attachment: Attachment): Bitmap? = remember(attachment.id, attachment.thumb) {
    runCatching { ImagePreparation.small(Base64.decode(attachment.thumb, Base64.DEFAULT), 400) }.getOrNull()
}

/** An image to open, called [name], as [fetch] gets it (from the cache, or the Mac), and [preview] until then. A video is a file, as [video] gets it. */
class ViewedImage(
    val id: String, val name: String, val preview: @Composable () -> Bitmap? = { null },
    val video: (suspend (progress: (Float) -> Unit) -> File)? = null, val fetch: suspend () -> ByteArray,
)

/** Images and videos on the whole screen, one at a time from [first] on: a swipe to the side goes to the next, one down closes. */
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
                val image = images[at]
                if (image.video != null) {
                    VideoPage(image, image.video, at == pages.settledPage) { zoomed = false }
                } else {
                    ImagePage(image, at == pages.settledPage, abs(at - pages.currentPage) <= 1) { zoomed = it }
                }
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

@Composable
private fun NotOpened(what: String, why: String) = Column(Modifier.padding(32.dp), horizontalAlignment = Alignment.CenterHorizontally) {
    Text(what, color = Color.White, style = MaterialTheme.typography.titleMedium)
    Text(why, color = Color.LightGray)
}

/**
 * One video, played once all of it is here. A tap shows the controls, or hides them; they go by
 * themselves while it plays, and come back at its end.
 */
@OptIn(UnstableApi::class)
@Composable
private fun VideoPage(viewed: ViewedImage, fetch: suspend ((Float) -> Unit) -> File, current: Boolean, onShown: () -> Unit) {
    val context = LocalContext.current
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    var player by remember { mutableStateOf<ExoPlayer?>(null) }
    var here by remember { mutableFloatStateOf(0f) }
    var error by remember { mutableStateOf<String?>(null) }
    var controls by remember { mutableStateOf(false) }
    var playing by remember { mutableStateOf(false) }
    // Fetched when it is shown, not before: it may be large.
    LaunchedEffect(viewed.id, current) {
        if (!current) player?.pause()
        if (!current) return@LaunchedEffect
        onShown()
        // Not with the app away meanwhile.
        fun seen() = lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)
        player?.let {
            if (seen()) it.play()
            return@LaunchedEffect
        }
        error = null
        try {
            val file = fetch { here = it }
            player = ExoPlayer.Builder(context).setUsePlatformDiagnostics(false).build().apply {
                setMediaItem(MediaItem.fromUri(Uri.fromFile(file)))
                playWhenReady = seen()
                addListener(object : Player.Listener {
                    override fun onIsPlayingChanged(isPlaying: Boolean) {
                        playing = isPlaying
                    }

                    override fun onPlaybackStateChanged(state: Int) {
                        if (state == Player.STATE_ENDED) controls = true
                    }

                    // Shown again, it is fetched again, from the Mac.
                    override fun onPlayerError(failure: PlaybackException) {
                        player?.release()
                        player = null
                        file.delete()
                        error = tr("This video can't be read.")
                    }
                })
                prepare()
            }
        } catch (_: IOException) {
            error = tr("This video can't be read.")
        } catch (e: Trouble) {
            error = e.words(JsonPrimitive("image")).said()
        }
    }
    DisposableEffect(viewed.id) { onDispose { player?.release() } }
    LifecycleEventEffect(Lifecycle.Event.ON_STOP) { player?.pause() }
    LaunchedEffect(controls, playing) {
        if (!controls || !playing) return@LaunchedEffect
        delay(3_000)
        controls = false
    }
    Box(
        Modifier.fillMaxSize().semantics { contentDescription = viewed.name }
            .clickable(remember { MutableInteractionSource() }, null) { controls = !controls },
        Alignment.Center,
    ) {
        val why = error
        if (player != null) {
            // Over black, also in the light theme.
            DenreiTheme(isDark = true) {
                CompositionLocalProvider(LocalContentColor provides Color.White) {
                    VideoPlayer(
                        player, Modifier.fillMaxSize(),
                        // Drawn as part of the page, which moves.
                        surfaceType = SURFACE_TYPE_TEXTURE_VIEW, showControls = controls, topControls = null,
                        centerControls = { it, shown ->
                            PlayerDefaults.CenterControls(it, shown, Modifier.fillMaxWidth(), backSecondary = {}, back = {}, forward = {}, forwardSecondary = {})
                        },
                        bottomControls = { it, shown -> PlayerDefaults.BottomControls(it, shown, Modifier.navigationBarsPadding()) },
                    )
                }
            }
        } else if (why != null) {
            NotOpened(tr("Couldn't open the video"), why)
        } else {
            viewed.preview()?.let { Image(it.asImageBitmap(), null, Modifier.fillMaxSize().blur(4.dp), contentScale = ContentScale.Fit) }
            CircularProgressIndicator({ here }, color = Color.White, trackColor = Color.White.copy(alpha = 0.3f))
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
            NotOpened(tr("Couldn't open the image"), why)
        } else {
            viewed.preview()?.let { Image(it.asImageBitmap(), null, Modifier.fillMaxSize().blur(4.dp), contentScale = ContentScale.Fit) }
            CircularProgressIndicator(color = Color.White)
        }
    }
}
