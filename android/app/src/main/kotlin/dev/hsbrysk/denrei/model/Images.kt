package dev.hsbrysk.denrei.model

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.ImageDecoder
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.io.InputStream
import java.lang.ref.WeakReference
import java.nio.ByteBuffer
import java.nio.channels.FileChannel
import java.util.UUID
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonPrimitive

// Images sent with an instruction, and those the timeline shows (docs/spec/07-ios-app.md#images).

/**
 * An image or a video ready to upload: JPEG, PNG or MP4, upright, within the size limits, with no
 * metadata. [seconds]: how long a video is. A video's [data] is its file, mapped: several, waiting
 * in as many sessions, wouldn't fit in the app's memory.
 */
class PreparedImage(val data: ByteBuffer, val mime: String, val seconds: Int? = null) {
    constructor(data: ByteArray, mime: String) : this(ByteBuffer.wrap(data), mime)

    val size get() = data.remaining()

    /** All of it in memory: for an image. */
    fun bytes() = ByteArray(size).also { data.duplicate().get(it) }
}

/** The file as it is now, not read into memory. It stays readable when the file is deleted. */
fun File.mapped(): ByteBuffer = FileInputStream(this).use { it.channel.map(FileChannel.MapMode.READ_ONLY, 0, length()) }

/** Writes all of [data], which may be a mapped file. */
fun File.write(data: ByteBuffer) = FileOutputStream(this).use { out ->
    val left = data.duplicate()
    while (left.hasRemaining()) out.channel.write(left)
}

object ImagePreparation {
    enum class Format(val text: String) {
        /** PNG for one with transparency, or a lossless one that is smaller so; otherwise JPEG. */
        AUTOMATIC("automatic"),
        JPEG("jpeg"),
        PNG("png"),
    }

    const val LONG_EDGE = 2048
    private const val QUALITY = 85

    /** Takes a while: off the main thread. */
    fun prepare(source: ByteArray, longEdge: Int, format: Format): PreparedImage {
        var lossless = false
        val image = try {
            // The decoder turns it upright.
            ImageDecoder.decodeBitmap(ImageDecoder.createSource(ByteBuffer.wrap(source))) { decoder, info, _ ->
                lossless = info.mimeType !in setOf("image/jpeg", "image/heic", "image/heif", "image/avif")
                val (w, h) = info.size.width to info.size.height
                val scale = minOf(longEdge, Transfer.MAX_SIDE).toDouble() / maxOf(w, h)
                if (scale < 1) decoder.setTargetSize(maxOf(1, (w * scale).toInt()), maxOf(1, (h * scale).toInt()))
                decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
            }
        } catch (_: Exception) {
            throw Said(say("This image can't be read."))
        }
        val transparent = image.hasAlpha() && seesThrough(image)
        val prepared = when {
            format == Format.PNG || format == Format.AUTOMATIC && transparent -> png(image)
            else -> {
                val jpeg = PreparedImage(encoded(if (transparent) onWhite(image) else image, Bitmap.CompressFormat.JPEG), "image/jpeg")
                // A screenshot or a drawing may be smaller as PNG.
                if (format == Format.AUTOMATIC && lossless) png(image).takeIf { it.size < jpeg.size } ?: jpeg else jpeg
            }
        }
        if (prepared.size > Transfer.MAX_BYTES) throw Said(say("Too large to send, even made smaller (at most 10 MB)."))
        return prepared
    }

    private fun png(image: Bitmap) = PreparedImage(encoded(image, Bitmap.CompressFormat.PNG), "image/png")

    private fun encoded(image: Bitmap, format: Bitmap.CompressFormat): ByteArray =
        ByteArrayOutputStream().also { image.compress(format, QUALITY, it) }.toByteArray()

    private fun seesThrough(image: Bitmap): Boolean {
        val row = IntArray(image.width)
        return (0 until image.height).any { y ->
            image.getPixels(row, 0, image.width, 0, y, image.width, 1)
            row.any { Color.alpha(it) != 255 }
        }
    }

    private fun onWhite(image: Bitmap): Bitmap = Bitmap.createBitmap(image.width, image.height, Bitmap.Config.ARGB_8888).also {
        Canvas(it).apply {
            drawColor(Color.WHITE)
            drawBitmap(image, 0f, 0f, null)
        }
    }

    /** A small copy of [data], no smaller than [edge] on its long side; null when it can't be read. */
    fun small(data: ByteArray, edge: Int): Bitmap? {
        val size = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeByteArray(data, 0, data.size, size)
        var sample = 1
        while (maxOf(size.outWidth, size.outHeight) / (sample * 2) >= edge) sample *= 2
        return BitmapFactory.decodeByteArray(data, 0, data.size, BitmapFactory.Options().apply { inSampleSize = sample })
    }
}

/** All of an image's file; one far larger than any image isn't read whole. */
fun InputStream.readImage(): ByteArray {
    val out = ByteArrayOutputStream()
    val buffer = ByteArray(1 shl 16)
    while (true) {
        val n = read(buffer)
        if (n < 0) return out.toByteArray()
        if (out.size() + n > MOST_READ) throw Said(say("Too large to send, even made smaller (at most 10 MB)."))
        out.write(buffer, 0, n)
    }
}

private const val MOST_READ = 64 shl 20

/** How images are prepared, as the settings say. */
data class ImageSettings(
    val longEdge: Int = ImagePreparation.LONG_EDGE,
    val format: ImagePreparation.Format = ImagePreparation.Format.AUTOMATIC,
)

/** One image or [video] in the composer: prepared, then uploaded when the instruction is sent. */
class ImageChip(video: Boolean = false) {
    sealed interface State {
        data object Preparing : State

        data object Ready : State

        /** Bytes the Mac has, of all. */
        data class Uploading(val received: Int, val of: Int) : State

        data object Uploaded : State

        data class Failed(private val said: JsonElement) : State {
            val why: String get() = said.said()
        }
    }

    val id = UuidV7.make()
    var video by mutableStateOf(video)
        internal set

    /** How long the video is. */
    val seconds get() = prepared?.seconds

    /** Its preparing, stopped when it is removed. */
    internal var work: Job? = null
    var state by mutableStateOf<State>(State.Preparing)
        internal set
    var preview by mutableStateOf<Bitmap?>(null)
        internal set
    internal var prepared by mutableStateOf<PreparedImage?>(null)

    /** The upload, once the Mac has all of it. */
    internal var attachment: String? = null

    /** The upload as far as it got, which the Mac holds. */
    internal var begun: String? = null

    /** The upload of a request not answered: its bytes are on the Mac. */
    internal var kept by mutableStateOf<String?>(null)

    /** Its upload was cut off by the connection: taken up again once connected. */
    internal var interrupted = false

    val uploadedId get() = attachment ?: kept
    val usable get() = prepared != null || kept != null

    /** The Mac no longer takes the upload: uploaded again next. */
    internal fun forgetUpload() {
        attachment = null
        begun = null
        if (kept != null && prepared == null) {
            state = State.Failed(say("The Mac no longer has this image. Remove it and add it again."))
        }
        kept = null
        if (prepared != null) state = State.Ready
    }
}

/**
 * The images and the video of one instruction. It holds more than one takes when more are given to it, so that
 * none is lost, and isn't sent until some are removed.
 */
class ImageDraft {
    private val list = mutableStateListOf<ImageChip>()
    val chips: List<ImageChip> get() = list

    /** The Mac uploads went to: uploads given up are discarded there. */
    private var uploadedTo: HostConnection? = null
    private var resuming: Job? = null

    init {
        all.removeAll { it.get() == null }
        all += WeakReference(this)
    }

    val remaining get() = maxOf(0, Transfer.MAX_PER_MESSAGE - list.size)
    val isEmpty get() = list.isEmpty()

    /** Each image's own id and its upload's, as the core knows them. */
    val known get() = JsonArray(list.map { JsonArray(listOf(JsonPrimitive(it.id), JsonPrimitive(it.uploadedId))) })
    val busy get() = list.any { it.state is ImageChip.State.Preparing || it.state is ImageChip.State.Uploading }
    val tooMany get() = list.size > Transfer.MAX_PER_MESSAGE

    /** One instruction takes one video. */
    val tooManyVideos get() = list.count { it.video } > 1
    val hasVideo get() = list.any { it.video }
    val sendable get() = !busy && !tooMany && !tooManyVideos && list.all { it.usable }

    /** What [upload] gave: the ids to send, and the chips they came from. */
    class Uploaded(val ids: List<String>, internal val chips: Set<String>)

    /** Reads an image with [load] and prepares it. Its chip holds the instruction back meanwhile. */
    fun add(settings: ImageSettings, load: suspend () -> ByteArray?) {
        val chip = ImageChip()
        list += chip
        main.launch {
            try {
                val (image, preview) = withContext(Dispatchers.Default) {
                    preparing.withPermit {
                        val data = try {
                            load()
                        } catch (e: Said) {
                            throw e
                        } catch (_: Exception) {
                            null
                        } ?: throw Said(say("This image can't be read."))
                        val image = ImagePreparation.prepare(data, settings.longEdge, settings.format)
                        image to ImagePreparation.small(image.bytes(), PREVIEW)
                    }
                }
                chip.prepared = image
                chip.preview = preview
                chip.state = ImageChip.State.Ready
            } catch (e: Exception) {
                chip.state = ImageChip.State.Failed(e.words())
            }
        }
    }

    /**
     * Prepares a video with [prepare], which gives its first picture and then waits for its turn:
     * an instruction takes one video, so the next is compressed once those before it are removed.
     */
    fun addVideo(prepare: suspend (turn: suspend (Bitmap?) -> Unit) -> PreparedImage) {
        val chip = ImageChip(video = true)
        list += chip
        chip.work = main.launch {
            var working = false
            try {
                chip.prepared = prepare { still ->
                    chip.preview = still
                    fun first() = all.any { draft -> draft.get()?.list?.firstOrNull { it.video } === chip }
                    while (!working) {
                        moved.first { first() }
                        compressing.acquire()
                        // Another draft may have taken it meanwhile, after a video of its own.
                        if (first()) working = true else compressing.release()
                    }
                }
                chip.state = ImageChip.State.Ready
            } catch (e: CancellationException) {
                throw e
            } catch (e: Trouble) {
                chip.state = ImageChip.State.Failed(e.words())
            } catch (_: Exception) {
                chip.state = ImageChip.State.Failed(say("This video can't be read."))
            } finally {
                if (working) compressing.release()
            }
        }
    }

    /** The uploads of an unanswered request, back in an empty draft: sent as they are, by id. */
    fun keep(ids: List<String>, host: HostConnection) {
        if (isEmpty) ids.forEach { addKept(it, host) }
    }

    /**
     * The images of an instruction the Mac took and then dropped, back in the draft, also past
     * what an instruction takes: uploaded anew when it is sent again.
     */
    fun putBack(ids: List<String>, host: HostConnection) {
        val gone = ids.filter { id -> list.none { it.uploadedId == id } }
        gone.forEach { addKept(it, host) }
        forgetUploads(ids)
    }

    private fun addKept(id: String, host: HostConnection) {
        val chip = ImageChip()
        chip.kept = id
        chip.state = ImageChip.State.Uploaded
        list += chip
        main.launch {
            val file = host.cache.file(id, host.id) ?: return@launch
            val video = withContext(Dispatchers.IO) { runCatching { file.mapped() }.getOrNull()?.takeIf(::isVideo) }
            if (video != null) {
                val look = VideoPreparation.look(file) ?: return@launch
                chip.video = true
                chip.preview = look.still
                chip.prepared = PreparedImage(video, Attachment.VIDEO, look.seconds)
                if (chip.kept == null && chip.state is ImageChip.State.Failed) chip.state = ImageChip.State.Ready
                return@launch
            }
            val data = host.cache.data(id, host.id) ?: return@launch
            chip.preview = withContext(Dispatchers.Default) { ImagePreparation.small(data, PREVIEW) } ?: return@launch
            // The cache holds what was uploaded: a PNG or a JPEG.
            chip.prepared = PreparedImage(data, if (data[0] == 0x89.toByte()) "image/png" else "image/jpeg")
            // Refused meanwhile: it can be uploaded again now.
            if (chip.kept == null && chip.state is ImageChip.State.Failed) chip.state = ImageChip.State.Ready
        }
    }

    /** `ftyp`: an MP4. */
    private fun isVideo(data: ByteBuffer) = data.remaining() > 8 && data.getInt(4) == 0x66747970

    /** Its images, or those of [ids], for another draft: they stay as they are, uploads included. */
    fun handOver(ids: Set<String>? = null): List<ImageChip> =
        list.filter { ids == null || it.id in ids }.also {
            list.removeAll(it)
            moved.value += 1
        }

    /** All of them, for a draft of another Mac: an upload is on its own Mac only. */
    fun handOverToAnotherMac(): List<ImageChip> {
        resuming?.cancel()
        forgetUploads()
        return handOver()
    }

    fun take(given: List<ImageChip>, host: HostConnection) {
        if (given.isEmpty()) return
        uploadedTo = host
        list += given.filter { it !in list }
        moved.value += 1
    }

    /** Removed before it was sent: its upload is discarded on the Mac. */
    fun remove(chip: ImageChip) {
        list -= chip
        moved.value += 1
        chip.work?.cancel()
        letGo(listOf(chip), emptySet())
    }

    /** Given up, but for the uploads in [keeping]: a request that may be sent again has them. */
    fun clear(keeping: Set<String> = emptySet()) {
        val gone = handOver()
        gone.forEach { it.work?.cancel() }
        letGo(gone, keeping)
    }

    /** The chips sent go; any added meanwhile stay. */
    fun clear(sent: Uploaded) {
        list.removeAll { it.id in sent.chips }
        moved.value += 1
    }

    private fun letGo(gone: List<ImageChip>, keeping: Set<String>) {
        val host = uploadedTo ?: return
        // An upload that another draft holds stays.
        fun held(id: String) = all.any { draft -> draft.get()?.list.orEmpty().any { it.uploadedId == id || it.begun == id } }
        val ids = gone.mapNotNull { it.attachment ?: it.begun }.filter { it !in keeping && !held(it) }
        if (ids.isEmpty()) return
        gone.filter { (it.attachment ?: it.begun) in ids }.forEach { it.forgetUpload() }
        main.launch {
            // One under way may come back with an id given up here: the Mac gives the same bytes
            // the same upload.
            while (uploading > 0) delay(200)
            for (id in ids.filterNot(::held)) {
                // Not reached: the Mac lets it go an hour after its upload.
                runCatching { host.send(Op.attachDiscard(id)) }
                host.cache.evict(id, host.id)
            }
        }
    }

    /** Uploads cut off by the connection, taken up again. Nothing is sent. */
    fun resume(host: HostConnection) {
        val cut = list.filter { it.interrupted }
        if (busy || resuming?.isActive == true || cut.isEmpty()) return
        resuming = main.launch { runCatching { upload(cut, host) } }
    }

    /**
     * Uploads those not uploaded yet, one at a time: their ids, in order, each once. A chip that
     * can't be uploaded says why, and this throws.
     */
    suspend fun upload(host: HostConnection): Uploaded {
        resuming?.join()
        return upload(list.toList(), host)
    }

    private suspend fun upload(sending: List<ImageChip>, host: HostConnection): Uploaded {
        uploadedTo = host
        val ids = linkedSetOf<String>()
        for (chip in sending) {
            val known = chip.uploadedId
            if (known != null) {
                ids += known
                continue
            }
            val image = chip.prepared ?: throw Said(say("An image isn't ready to send."))
            chip.state = ImageChip.State.Uploading(0, image.size)
            chip.interrupted = false
            uploading += 1
            try {
                val id = host.upload(image, { chip.begun = it }) { chip.state = ImageChip.State.Uploading(it, image.size) }.id
                chip.attachment = id
                chip.state = ImageChip.State.Uploaded
                ids += id
            } catch (e: CancellationException) {
                chip.state = ImageChip.State.Ready
                throw e
            } catch (e: Exception) {
                chip.interrupted = e is ConnectionFailed
                val why = e.words(JsonPrimitive("upload"))
                chip.state = ImageChip.State.Failed(why)
                throw NotUploaded(why)
            } finally {
                uploading -= 1
            }
        }
        return Uploaded(ids.toList(), sending.map { it.id }.toSet())
    }

    /** The Mac refused the instruction's attachments: each is uploaded again when it is sent again. */
    fun forgetUploads(ids: List<String>? = null) =
        list.filter { ids == null || it.uploadedId in ids }.forEach { it.forgetUpload() }

    companion object {
        private const val PREVIEW = 160

        /** Each image being prepared takes a lot of memory. */
        private val preparing = Semaphore(2)

        /** And so does a video. */
        private val compressing = Semaphore(1)

        /** Counts up when a draft loses or gets images: a video may have its turn. */
        private val moved = MutableStateFlow(0)
        private val all = mutableListOf<WeakReference<ImageDraft>>()

        /** Uploads under way in any draft. */
        private var uploading = 0
    }
}

/** An image couldn't be uploaded, and its chip says why. */
class NotUploaded(why: JsonElement) : Said(why)

/**
 * Full images and videos by host and attachment id, the least recently used let go past [limit] bytes. In the
 * app's cache, a folder for each Mac: an id names an image on its Mac only.
 */
class ImageCache(private val directory: File, private val limit: Long = 200L * 1024 * 1024) {
    private val lock = Any()

    /** Moves on when a host is forgotten: a transfer begun before stores nothing. */
    private val epochs = mutableMapOf<String, Int>()

    init {
        // Left from a time the app was ended while it wrote them.
        directory.walk().filter { it.name.endsWith(PART) }.forEach { it.delete() }
    }

    private fun folder(host: String) = File(directory, host.filter { it.isLetterOrDigit() || it in "-_" })

    private fun place(id: String, host: String): File? =
        if (id.length in 1..64 && id.all { it in 'a'..'z' || it in 'A'..'Z' || it in '0'..'9' }) File(folder(host), id) else null

    fun epoch(host: String): Int = synchronized(lock) { epochs[host] ?: 0 }

    suspend fun data(id: String, host: String): ByteArray? = withContext(Dispatchers.IO) {
        file(id, host)?.let { runCatching { it.readBytes() }.getOrNull() }?.takeIf { it.isNotEmpty() }
    }

    /** Where it is kept, if it is. */
    suspend fun file(id: String, host: String): File? = withContext(Dispatchers.IO) {
        synchronized(lock) {
            val file = place(id, host)?.takeIf { it.isFile } ?: return@synchronized null
            if (file.lastModified() < System.currentTimeMillis() - MAX_AGE) {
                file.delete()
                return@synchronized null
            }
            // Used: the newest.
            file.setLastModified(System.currentTimeMillis())
            file
        }
    }

    suspend fun store(data: ByteBuffer, id: String, host: String, epoch: Int) =
        store(id, host, epoch) { withContext(Dispatchers.IO) { it.write(data) } }

    /**
     * Keeps what [write] puts in the file it is given; it runs where this was called. Nothing stays of
     * one that fails, or whose host is forgotten meanwhile.
     */
    suspend fun store(id: String, host: String, epoch: Int, write: suspend (File) -> Unit) {
        val file = place(id, host) ?: return
        val part = File(folder(host), "$id.${UUID.randomUUID()}$PART")
        try {
            withContext(Dispatchers.IO) { synchronized(lock) { if (epoch == (epochs[host] ?: 0)) folder(host).mkdirs() } }
            write(part)
            withContext(Dispatchers.IO) {
                synchronized(lock) {
                    if (epoch == (epochs[host] ?: 0)) part.renameTo(file)
                    trim()
                }
            }
        } catch (_: IOException) {
            // No room, or the host is forgotten.
        } finally {
            withContext(NonCancellable + Dispatchers.IO) { part.delete() }
        }
    }

    suspend fun evict(id: String, host: String): Unit = withContext(Dispatchers.IO) {
        synchronized(lock) { place(id, host)?.delete() }
    }

    fun forget(host: String) {
        synchronized(lock) { epochs[host] = (epochs[host] ?: 0) + 1 }
        main.launch(Dispatchers.IO) { synchronized(lock) { folder(host).deleteRecursively() } }
    }

    private fun trim() {
        val oldest = System.currentTimeMillis() - MAX_AGE
        val (old, files) = directory.walk().filter { it.isFile }.partition { it.lastModified() < oldest }
        old.forEach { it.delete() }
        // One that is still being written is let be.
        val whole = files.filterNot { it.name.endsWith(PART) }
        var total = whole.sumOf { it.length() }
        for (file in whole.sortedBy { it.lastModified() }) {
            if (total <= limit) break
            total -= file.length()
            file.delete()
        }
    }

    private companion object {
        const val PART = ".part"

        /** An image not shown or sent for this long goes, whatever the room. */
        const val MAX_AGE = 7L * 24 * 3600 * 1000
    }
}
