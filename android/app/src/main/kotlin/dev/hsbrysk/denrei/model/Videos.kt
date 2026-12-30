package dev.hsbrysk.denrei.model

import android.content.Context
import android.graphics.Bitmap
import android.media.MediaMetadataRetriever
import android.net.Uri
import androidx.annotation.OptIn
import androidx.media3.common.MediaItem
import androidx.media3.common.MimeTypes
import androidx.media3.common.util.UnstableApi
import androidx.media3.effect.Presentation
import androidx.media3.transformer.Composition
import androidx.media3.transformer.DefaultEncoderFactory
import androidx.media3.transformer.EditedMediaItem
import androidx.media3.transformer.EditedMediaItemSequence
import androidx.media3.transformer.Effects
import androidx.media3.transformer.ExportException
import androidx.media3.transformer.ExportResult
import androidx.media3.transformer.InAppMp4Muxer
import androidx.media3.transformer.Transformer
import androidx.media3.transformer.VideoEncoderSettings
import java.io.File
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
import kotlin.math.roundToInt
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext

/** What an MP4 is as it is shown, and its first picture. */
class VideoLook(val width: Int, val height: Int, val millis: Long, val still: Bitmap?) {
    val seconds get() = maxOf(1, (millis / 1000.0).roundToInt())
}

/** Makes a video ready to send (docs/spec/07-ios-app.md#videos). */
@OptIn(UnstableApi::class)
object VideoPreparation {
    /** Longer than this, it would be far past the limit however it is compressed: said at once. */
    private const val LONGEST = 15 * 60_000L
    private const val LONG_SIDE = 1280
    private const val SHORT_SIDE = 720
    private const val BITS_PER_SECOND = 3_000_000
    private const val STILL = 256

    /** Where a video is compressed, and where one is played from before it is sent. */
    private fun made(context: Context) = File(context.cacheDir, "videos")

    fun viewed(context: Context) = File(context.cacheDir, "viewed")

    /** At the app's start: what is left in them from a time it was ended meanwhile. */
    fun tidy(context: Context) = listOf(made(context), viewed(context)).forEach { it.deleteRecursively() }

    private fun unreadable() = Said(say("This video can't be read."))

    private fun tooLarge() = Said(say("Too large to send, even compressed (at most 50 MB)."))

    /** What the video at [uri] is; null when it can't be read. */
    suspend fun look(context: Context, uri: Uri): VideoLook? = look { setDataSource(context, uri) }

    suspend fun look(file: File): VideoLook? = look { setDataSource(file.path) }

    private suspend fun look(open: MediaMetadataRetriever.() -> Unit): VideoLook? = withContext(Dispatchers.IO) {
        val video = MediaMetadataRetriever()
        try {
            video.open()
            fun number(key: Int) = video.extractMetadata(key)?.toLongOrNull()
            val width = number(MediaMetadataRetriever.METADATA_KEY_VIDEO_WIDTH)?.toInt() ?: return@withContext null
            val height = number(MediaMetadataRetriever.METADATA_KEY_VIDEO_HEIGHT)?.toInt() ?: return@withContext null
            val millis = number(MediaMetadataRetriever.METADATA_KEY_DURATION)?.takeIf { it > 0 } ?: return@withContext null
            val turned = (number(MediaMetadataRetriever.METADATA_KEY_VIDEO_ROTATION) ?: 0) % 180 != 0L
            val still = video.getScaledFrameAtTime(0, MediaMetadataRetriever.OPTION_CLOSEST_SYNC, STILL, STILL)
            if (turned) VideoLook(height, width, millis, still) else VideoLook(width, height, millis, still)
        } catch (_: Exception) {
            null
        } finally {
            video.release()
        }
    }

    /**
     * Compresses the video at [uri] to an MP4 of at most 1280x720 (or 720x1280), without its
     * metadata (no location). One at a time. [limit]: the most bytes the Mac takes. [turn] gets its first
     * picture, and returns when it may be compressed. On the main thread, which it doesn't hold.
     */
    suspend fun prepare(context: Context, uri: Uri, limit: Int, turn: suspend (Bitmap?) -> Unit): PreparedImage {
        val look = look(context, uri) ?: throw unreadable()
        if (look.millis > LONGEST) throw tooLarge()
        turn(look.still)
        val made = withContext(Dispatchers.IO) {
            // One at a time: anything here is from a time the app was ended meanwhile.
            val folder = made(context).apply { deleteRecursively(); mkdirs() }
            File(folder, "${UuidV7.make()}.mp4")
        }
        try {
            compress(context, uri, look, made)
            return withContext(Dispatchers.IO) {
                if (made.length() > limit) throw tooLarge()
                // The file goes below: what is mapped of it stays as long as it is used.
                PreparedImage(made.mapped(), Attachment.VIDEO, look.seconds)
            }
        } finally {
            made.delete()
        }
    }

    /** The size [look] is sent in: within the limits, never larger than it is, in even numbers. */
    internal fun size(width: Int, height: Int): Pair<Int, Int> {
        val scale = minOf(1.0, LONG_SIDE.toDouble() / maxOf(width, height), SHORT_SIDE.toDouble() / minOf(width, height))
        fun even(side: Int) = maxOf(2, (side * scale / 2).roundToInt() * 2)
        return even(width) to even(height)
    }

    private suspend fun compress(context: Context, uri: Uri, look: VideoLook, to: File) {
        val (width, height) = size(look.width, look.height)
        val item = EditedMediaItem.Builder(MediaItem.fromUri(uri)).setEffects(
            Effects(emptyList(), listOf(Presentation.createForWidthAndHeight(width, height, Presentation.LAYOUT_SCALE_TO_FIT))),
        ).build()
        // Any screen and any agent can show it: no HDR.
        val whole = Composition.Builder(EditedMediaItemSequence.withAudioAndVideoFrom(listOf(item)))
            .setHdrMode(Composition.HDR_MODE_TONE_MAP_HDR_TO_SDR_USING_OPEN_GL).build()
        suspendCancellableCoroutine { waiting ->
            val transformer = Transformer.Builder(context.applicationContext)
                .setVideoMimeType(MimeTypes.VIDEO_H264).setAudioMimeType(MimeTypes.AUDIO_AAC)
                .setEncoderFactory(
                    DefaultEncoderFactory.Builder(context.applicationContext).setRequestedVideoEncoderSettings(
                        VideoEncoderSettings.Builder().setBitrate(BITS_PER_SECOND).build(),
                    ).build(),
                )
                // Where and when it was taken stays here.
                .setMuxerFactory(InAppMp4Muxer.Factory { it.clear() })
                .setUsePlatformDiagnostics(false)
                .addListener(object : Transformer.Listener {
                    override fun onCompleted(composition: Composition, result: ExportResult) {
                        if (waiting.isActive) waiting.resume(Unit)
                    }

                    override fun onError(composition: Composition, result: ExportResult, exception: ExportException) {
                        if (waiting.isActive) waiting.resumeWithException(unreadable())
                    }
                }).build()
            transformer.start(whole, to.path)
            waiting.invokeOnCancellation { main.launch { transformer.cancel() } }
        }
    }
}
