package dev.hsbrysk.denrei

import dev.hsbrysk.denrei.model.Attachment
import dev.hsbrysk.denrei.model.CommandResult
import dev.hsbrysk.denrei.model.ImageCache
import dev.hsbrysk.denrei.model.ImageChip
import dev.hsbrysk.denrei.model.ImageDraft
import dev.hsbrysk.denrei.model.PreparedImage
import dev.hsbrysk.denrei.model.Said
import dev.hsbrysk.denrei.model.ServerMessage
import dev.hsbrysk.denrei.model.Transfer
import dev.hsbrysk.denrei.model.Trouble
import dev.hsbrysk.denrei.model.VideoPreparation
import dev.hsbrysk.denrei.model.jsonOf
import dev.hsbrysk.denrei.model.mapped
import dev.hsbrysk.denrei.model.parseObject
import dev.hsbrysk.denrei.model.say
import java.io.File
import java.nio.ByteBuffer
import java.security.MessageDigest
import java.util.Base64
import kotlin.random.Random
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.buildJsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

class VideosTest {
    private val draft = ImageDraft()

    @Before
    fun start() {
        onMain()
        useStrings()
    }

    private fun video(seconds: Int = 24) = PreparedImage(ByteBuffer.wrap(byteArrayOf(1)), Attachment.VIDEO, seconds)

    @Test
    fun `a video is sent within 1280 by 720, in its own shape`() {
        assertEquals(1280 to 720, VideoPreparation.size(3840, 2160))
        assertEquals(720 to 1280, VideoPreparation.size(1080, 1920))
        assertEquals(588 to 1280, VideoPreparation.size(1206, 2622))
        assertEquals(720 to 720, VideoPreparation.size(2000, 2000))
        assertEquals(640 to 360, VideoPreparation.size(640, 360))
        assertEquals(322 to 182, VideoPreparation.size(321, 181))
    }

    @Test
    fun `an instruction takes one video`() {
        draft.addVideo { video() }
        assertEquals(24, draft.chips.single().seconds)
        assertTrue(draft.sendable)
        draft.addVideo { video(3) }
        assertTrue(draft.tooManyVideos)
        assertFalse(draft.sendable)
        draft.remove(draft.chips.last())
        assertTrue(draft.sendable)
    }

    @Test
    fun `one that can't be sent says why, and holds the instruction back`() {
        draft.addVideo { throw Said(say("Too large to send, even compressed (at most 50 MB).")) }
        assertEquals("Too large to send, even compressed (at most 50 MB).", (draft.chips.single().state as ImageChip.State.Failed).why)
        assertFalse(draft.sendable)
    }

    @Test
    fun `the next video waits until the one before it is removed`() {
        val stopped = CompletableDeferred<Unit>()
        var begun = false
        draft.addVideo {
            it(null)
            try {
                awaitCancellation()
            } catch (e: CancellationException) {
                stopped.complete(Unit)
                throw e
            }
        }
        draft.addVideo { it(null); begun = true; video() }
        assertFalse(begun)
        draft.remove(draft.chips.first())
        assertTrue(stopped.isCompleted)
        assertTrue(begun)
        assertTrue(draft.sendable)
    }

    private val bytes = Random(1).nextBytes(300_000)

    private fun sha(of: ByteArray) = MessageDigest.getInstance("SHA-256").digest(of).joinToString("") { "%02x".format(it) }

    @Test
    fun `a video is uploaded from its file, also once that is deleted`() {
        val file = File.createTempFile("denrei", ".mp4").apply { writeBytes(bytes) }
        val video = file.mapped()
        file.delete()
        var got = ByteArray(0)
        var said = ""
        runBlocking {
            Transfer.upload(video, Attachment.VIDEO, { op ->
                val sent = buildJsonObject(op.fields)
                val data = when (op.name) {
                    "attach.begin" -> jsonOf("attachment_id" to "a", "received" to 0).also { said = sent["sha256"].toString().trim('"') }
                    "attach.chunk" -> {
                        got += Base64.getDecoder().decode(sent["data"].toString().trim('"'))
                        jsonOf("received" to got.size)
                    }
                    else -> parseObject("""{"attachment":{"id":"a","mime":"video/mp4","bytes":${got.size},"width":2,"height":2,"seconds":1}}""")
                }
                CommandResult(null, "", true, data = data)
            })
        }
        assertTrue(got.contentEquals(bytes))
        assertEquals(sha(bytes), said)
    }

    @Test
    fun `a video of the Mac's is kept whole or not at all`() {
        val folder = File.createTempFile("denrei", "").apply { delete() }
        val cache = ImageCache(folder)
        fun load(sum: String) = runBlocking {
            cache.store("a", "mac", cache.epoch("mac")) { file ->
                Transfer.download("a", file, { op ->
                    val at = buildJsonObject(op.fields)["offset"]?.toString()?.toInt() ?: 0
                    val piece = Base64.getEncoder().encodeToString(bytes.copyOfRange(at, minOf(at + 131_072, bytes.size)))
                    CommandResult(null, "", true, data = jsonOf("bytes" to bytes.size, "offset" to at, "data" to piece, "sha256" to sum))
                }) { _, _ -> }
            }
        }
        assertTrue(runCatching { load("0") }.exceptionOrNull() is Trouble)
        assertTrue(folder.walk().none { it.isFile })
        load(sha(bytes))
        assertTrue(runBlocking { cache.data("a", "mac") }.contentEquals(bytes))
        assertEquals(1, folder.walk().count { it.isFile })
        folder.deleteRecursively()
    }

    @Test
    fun `one being fetched outlives the cache's limit, and is fetched where it was asked for`() {
        val folder = File.createTempFile("denrei", "").apply { delete() }
        val cache = ImageCache(folder, limit = 10)
        runBlocking {
            val here = Thread.currentThread()
            cache.store("a", "mac", cache.epoch("mac")) { file ->
                assertEquals(here, Thread.currentThread())
                file.writeBytes(ByteArray(8))
                file.setLastModified(System.currentTimeMillis() - 60_000)
                cache.store(ByteBuffer.wrap(ByteArray(9)), "b", "mac", cache.epoch("mac"))
                assertTrue(file.isFile)
                folder.walk().first { it.name == "b" }.setLastModified(System.currentTimeMillis() - 30_000)
                // The last of it arrives.
                file.appendBytes(ByteArray(1))
            }
            assertEquals(9, cache.data("a", "mac")?.size)
            assertNull(cache.data("b", "mac"))
        }
        val left = File(folder, "mac/c.1.part").apply { writeBytes(ByteArray(1)) }
        ImageCache(folder)
        assertFalse(left.exists())
        folder.deleteRecursively()
    }

    @Test
    fun `the Mac says whether it takes videos, and how long one is`() {
        fun welcome(host: String) = (ServerMessage.of("""{"t":"welcome","host":$host}""") as ServerMessage.Welcomed).welcome
        assertEquals(52_428_800, welcome("""{"name":"Desk","video_bytes":52428800}""").videoBytes)
        assertNull(welcome("""{"name":"Desk"}""").videoBytes)
        val sent = """{"id":"a","mime":"video/mp4","bytes":9,"width":720,"height":1280"""
        assertEquals(24, Attachment.of(parseObject("$sent,\"seconds\":24}"))?.seconds)
        assertNull(Attachment.of(parseObject("$sent}"))?.seconds)
    }
}
