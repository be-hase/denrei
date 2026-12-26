package dev.hsbrysk.denrei.model

import dev.hsbrysk.denrei.tr
import java.security.MessageDigest
import java.util.Base64
import kotlinx.coroutines.delay
import kotlinx.serialization.json.JsonObject

/** The Mac refused a step of a transfer. */
class TransferRefused(val code: String, val answer: MacText?) : Trouble(answer?.english ?: code) {
    override val said: String
        get() = when (code) {
            "limit" -> tr("The Mac holds no more images for now (this device's unsent images, or all it keeps, are at their limit). Send or remove some, or wait: the Mac lets images that aren't sent go an hour after their upload.")
            "checksum" -> tr("The image didn't arrive intact. Send again.")
            "bad_image" -> tr("The Mac couldn't read this image.")
            "not_found" -> tr("The Mac no longer has this upload. Send again to upload it anew.")
            "incomplete" -> tr("The upload didn't complete. Send again.")
            "busy" -> tr("The Mac is busy checking other images. Send again shortly.")
            "storage" -> tr("The Mac couldn't keep the upload. Send again.")
            else -> tr("The Mac refused the image: %@", answer?.userText ?: code)
        }
}

internal class BadAnswer(what: String) : Trouble("the Mac's answer didn't read as expected ($what)") {
    override val said get() = tr("The Mac's answer couldn't be read.")
}

private class NotIntact : Trouble("the image didn't arrive intact") {
    override val said get() = tr("The image didn't arrive intact.")
}

/** Uploading and downloading attachments over a channel (docs/spec/05-protocol.md#attachments). */
object Transfer {
    /** The most bytes in one `attach.chunk`. */
    private const val CHUNK = 131_072

    /** The largest file, the most pixels on a side, and the most in one instruction the Mac takes. */
    const val MAX_BYTES = 10_485_760
    const val MAX_SIDE = 8192
    const val MAX_PER_MESSAGE = 6

    fun sha256(data: ByteArray): String =
        MessageDigest.getInstance("SHA-256").digest(data).joinToString("") { "%02x".format(it) }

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
        data: ByteArray,
        mime: String,
        send: suspend (Op) -> CommandResult,
        began: (String) -> Unit = {},
        progress: (Int) -> Unit = {},
        pause: suspend (Int) -> Unit = { delay(250L shl it) },
    ): Attachment {
        val sha = sha256(data)
        var restarts = 0
        // The Mac said it had more than was sent: asked again with attach.begin, a few times in a
        // row at most (a begin that confirms it starts the count again).
        var claimed: Int? = null
        var claims = 0
        var confirmed = -1
        upload@ while (true) {
            val begin = answer(send(Op.attachBegin(mime, data.size, sha)))
            val id = begin.str("attachment_id")
            var received = begin.int("received") ?: -1
            if (id == null || received !in 0..data.size) throw BadAnswer("attach.begin")
            began(id)
            if (claimed != null && received >= claimed && received > confirmed) claims = 0
            confirmed = maxOf(confirmed, received)
            claimed = null
            progress(received)
            var resyncs = 0
            while (received < data.size) {
                val end = minOf(received + CHUNK, data.size)
                val piece = Base64.getEncoder().encodeToString(data.copyOfRange(received, end))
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
                    if (at == null || at <= received || at > data.size) throw BadAnswer("attach.chunk")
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

    /** Downloads attachment [id] whole, and checks it against the SHA-256 the Mac gives. */
    suspend fun download(id: String, send: suspend (Op) -> CommandResult): ByteArray {
        var data = ByteArray(0)
        var filled = 0
        var sha = ""
        do {
            val got = answer(send(Op.attachGet(id, filled)))
            val bytes = got.int("bytes") ?: 0
            val chunk = got.str("data")?.let { runCatching { Base64.getDecoder().decode(it) }.getOrNull() }
            if (bytes !in 1..MAX_BYTES || chunk == null || chunk.isEmpty() || (got.int("offset") ?: filled) != filled ||
                filled + chunk.size > bytes || filled > 0 && bytes != data.size
            ) {
                throw BadAnswer("attach.get")
            }
            if (filled == 0) {
                data = ByteArray(bytes)
                sha = got.str("sha256").orEmpty()
            }
            chunk.copyInto(data, filled)
            filled += chunk.size
        } while (filled < data.size)
        if (sha256(data) != sha.lowercase()) throw NotIntact()
        return data
    }
}
