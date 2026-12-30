package dev.hsbrysk.denrei.model

import java.io.File
import java.io.FileOutputStream
import java.nio.ByteBuffer
import java.security.MessageDigest
import java.util.Base64
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

/** The Mac refused a step of a transfer. */
class TransferRefused(val code: String, val answer: MacText?) : Trouble(answer?.english ?: code) {
    override fun words(asked: JsonElement?) =
        refusal(jsonOf("transfer" to jsonOf("code" to code, "message" to answer?.english, "detail" to answer?.detail)), asked)
}

internal class BadAnswer(what: String) : Trouble("the Mac's answer didn't read as expected ($what)") {
    override fun words(asked: JsonElement?) = refusal(JsonPrimitive("bad_answer"), asked)
}

private class NotIntact : Trouble("the image didn't arrive intact") {
    override fun words(asked: JsonElement?) = refusal(JsonPrimitive("not_intact"), asked)
}

/** Uploading and downloading attachments over a channel (docs/spec/05-protocol.md#attachments). */
object Transfer {
    /** The most bytes in one `attach.chunk`. */
    private const val CHUNK = 131_072

    /** The largest video read from a Mac; how large one sent may be is its own to say ([Welcome.videoBytes]). */
    private const val MAX_VIDEO_BYTES = 52_428_800

    /** The largest image, the most pixels on a side, and the most in one instruction the Mac takes. */
    const val MAX_BYTES = 10_485_760
    const val MAX_SIDE = 8192
    const val MAX_PER_MESSAGE = 6

    /** Off the main thread: a video takes a while. */
    private suspend fun sha256(data: ByteBuffer): String = withContext(Dispatchers.IO) {
        MessageDigest.getInstance("SHA-256").apply { update(data.duplicate()) }.hex()
    }

    private fun MessageDigest.hex() = digest().joinToString("") { "%02x".format(it) }

    private fun answer(r: CommandResult): JsonObject {
        if (!r.ok) throw TransferRefused(r.code ?: "refused", r.message)
        return r.data ?: JsonObject(emptyMap())
    }

    /**
     * Uploads [data]: its attachment. It starts with `attach.begin`, so after a reconnect the same
     * call goes on from what the Mac has. [send] gives a result, ok or not. [began] gets
     * its id, by which the Mac holds the bytes so far, and [progress] how many it has.
     */
    suspend fun upload(
        data: ByteBuffer,
        mime: String,
        send: suspend (Op) -> CommandResult,
        began: (String) -> Unit = {},
        progress: (Int) -> Unit = {},
        pause: suspend (Int) -> Unit = { delay(250L shl it) },
    ): Attachment {
        val sha = sha256(data)
        val size = data.remaining()
        var restarts = 0
        // The Mac said it had more than was sent: asked again with attach.begin, a few times in a
        // row at most (a begin that confirms it starts the count again).
        var claimed: Int? = null
        var claims = 0
        var confirmed = -1
        upload@ while (true) {
            val begin = answer(send(Op.attachBegin(mime, size, sha)))
            val id = begin.str("attachment_id")
            var received = begin.int("received") ?: -1
            if (id == null || received !in 0..size) throw BadAnswer("attach.begin")
            began(id)
            if (claimed != null && received >= claimed && received > confirmed) claims = 0
            confirmed = maxOf(confirmed, received)
            claimed = null
            progress(received)
            var resyncs = 0
            while (received < size) {
                val end = minOf(received + CHUNK, size)
                val piece = piece(data, received, end)
                val r = send(Op.attachChunk(id, received, piece))
                if (!r.ok && r.code == "storage" && restarts < 2) {
                    restarts += 1
                    continue@upload
                }
                received = if (!r.ok && r.code == "bad_offset") {
                    // The Mac has less: on from there, a few times at most.
                    val at = r.data?.int("received")
                    if (at == null || at !in 0 until received || resyncs >= 4) throw BadAnswer("attach.chunk")
                    resyncs += 1
                    at
                } else {
                    val at = answer(r).int("received")
                    if (at == null || at <= received || at > size) throw BadAnswer("attach.chunk")
                    if (at > end) {
                        if (claims >= 2) throw BadAnswer("attach.chunk")
                        claims += 1
                        claimed = at
                        continue@upload
                    }
                    at
                }
                progress(received)
            }
            var waits = 0
            while (true) {
                val ended = send(Op.attachEnd(id))
                if (!ended.ok && ended.code == "busy" && waits < 5) {
                    pause(waits)
                    waits += 1
                    continue
                }
                if (!ended.ok && ended.code in setOf("incomplete", "storage") && restarts < 2) {
                    restarts += 1
                    continue@upload
                }
                return Attachment.of(answer(ended).obj("attachment")) ?: throw BadAnswer("attach.end")
            }
        }
    }

    private suspend fun piece(data: ByteBuffer, from: Int, to: Int): String = withContext(Dispatchers.IO) {
        val bytes = ByteArray(to - from)
        data.duplicate().apply { position(position() + from) }.get(bytes)
        Base64.getEncoder().encodeToString(bytes)
    }

    /** Downloads attachment [id] whole, and checks it against the SHA-256 the Mac gives. */
    suspend fun download(id: String, send: suspend (Op) -> CommandResult): ByteArray {
        var data = ByteArray(0)
        download(id, send, { _, _ -> }) { chunk, at, bytes ->
            if (at == 0) data = ByteArray(bytes)
            chunk.copyInto(data, at)
        }
        return data
    }

    /** The same into [file], for a video. The file isn't to be used when this throws. */
    suspend fun download(id: String, file: File, send: suspend (Op) -> CommandResult, progress: (Int, Int) -> Unit) {
        withContext(Dispatchers.IO) { FileOutputStream(file) }.use { out ->
            download(id, send, progress) { chunk, _, _ -> out.write(chunk) }
        }
    }

    /** [take] gets each piece, where it starts and how many bytes there are in all, off the main thread. */
    private suspend fun download(
        id: String,
        send: suspend (Op) -> CommandResult,
        progress: (Int, Int) -> Unit,
        take: (ByteArray, Int, Int) -> Unit,
    ) {
        val digest = MessageDigest.getInstance("SHA-256")
        var filled = 0
        var all = 0
        var sha = ""
        do {
            val got = answer(send(Op.attachGet(id, filled)))
            val bytes = got.int("bytes") ?: 0
            val chunk = got.str("data")?.let { runCatching { Base64.getDecoder().decode(it) }.getOrNull() }
            if (bytes !in 1..MAX_VIDEO_BYTES || chunk == null || chunk.isEmpty() || (got.int("offset") ?: filled) != filled ||
                filled + chunk.size > bytes || filled > 0 && bytes != all
            ) {
                throw BadAnswer("attach.get")
            }
            if (filled == 0) {
                all = bytes
                sha = got.str("sha256").orEmpty()
            }
            withContext(Dispatchers.IO) {
                take(chunk, filled, bytes)
                digest.update(chunk)
            }
            filled += chunk.size
            progress(filled, bytes)
        } while (filled < all)
        if (digest.hex() != sha.lowercase()) throw NotIntact()
    }
}
