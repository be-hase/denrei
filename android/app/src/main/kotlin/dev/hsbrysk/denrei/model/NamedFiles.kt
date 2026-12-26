package dev.hsbrysk.denrei.model

import java.io.ByteArrayOutputStream
import java.util.Base64
import kotlinx.serialization.json.JsonObject

/** A file on the Mac that a reply names: a page or an image (docs/spec/05-protocol.md#files-a-reply-names). */
data class NamedFile(
    /** Absolute. */
    val path: String,
    val mime: String,
    /** Its size when the reply was written. */
    val bytes: Long,
) {
    val name get() = path.substringAfterLast('/')

    val page get() = mime == "text/html" || mime == "image/svg+xml"

    val image get() = mime in IMAGES

    companion object {
        private val IMAGES = setOf("image/png", "image/jpeg", "image/gif", "image/webp", "image/heic")

        fun of(o: JsonObject): NamedFile? {
            val path = o.some("path") ?: return null
            return NamedFile(path, o.str("mime").orEmpty(), o.long("bytes") ?: 0)
        }
    }
}

/** The files a reply names that this app can open, and the event that says so. */
data class ReplyFiles(val session: String, val seq: Long, val files: List<NamedFile>) {
    companion object {
        fun of(session: String, seq: Long, files: List<NamedFile>): ReplyFiles? =
            files.filter { it.page || it.image }.takeIf { it.isNotEmpty() }?.let { ReplyFiles(session, seq, it) }
    }
}

/** A file as fetched. */
class FileData(val data: ByteArray, val mime: String)

/** Fetching the files that a reply names, part by part (`file.get`). */
object FileTransfer {
    /** The largest file the Mac gives. */
    private const val MAX_BYTES = 20 * 1024 * 1024
    private const val RESTARTS = 3

    /**
     * The file at [path], which [reply] names, whole; with [asset], the one a page at [path] needs,
     * by its path from the page's directory. One that changes on the way is read again from its
     * start, a few times at most.
     */
    suspend fun download(reply: ReplyFiles, path: String, asset: String?, send: suspend (Op) -> CommandResult): FileData {
        repeat(RESTARTS + 1) { attempt(reply, path, asset, send)?.let { return it } }
        throw BadAnswer("file.get")
    }

    /** Null: it changed on the way. */
    private suspend fun attempt(reply: ReplyFiles, path: String, asset: String?, send: suspend (Op) -> CommandResult): FileData? {
        val data = ByteArrayOutputStream()
        var version: String? = null
        while (true) {
            val r = send(Op.fileGet(reply.session, reply.seq, path, asset, data.size()))
            // Shorter than what is here already.
            if (!r.ok && r.code == "bad_offset" && data.size() > 0) return null
            if (!r.ok) throw TransferRefused(r.code ?: "refused", r.message)
            val bytes = r.data?.int("bytes")
            val part = r.data?.str("data")?.let { runCatching { Base64.getDecoder().decode(it) }.getOrNull() }
            val of = r.data?.str("version")
            if (bytes == null || bytes !in 0..MAX_BYTES || part == null || of == null) throw BadAnswer("file.get")
            if (version != null && version != of) return null
            version = of
            data.write(part)
            if (data.size() == bytes) return FileData(data.toByteArray(), r.data.str("mime").orEmpty())
            if (data.size() > bytes || part.isEmpty()) throw BadAnswer("file.get")
        }
    }
}
