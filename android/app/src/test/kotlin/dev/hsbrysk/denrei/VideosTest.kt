package dev.hsbrysk.denrei

import dev.hsbrysk.denrei.model.Attachment
import dev.hsbrysk.denrei.model.ImageChip
import dev.hsbrysk.denrei.model.ImageDraft
import dev.hsbrysk.denrei.model.PreparedImage
import dev.hsbrysk.denrei.model.Said
import dev.hsbrysk.denrei.model.ServerMessage
import dev.hsbrysk.denrei.model.VideoPreparation
import dev.hsbrysk.denrei.model.parseObject
import dev.hsbrysk.denrei.model.say
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.awaitCancellation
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

    private fun video(seconds: Int = 24) = PreparedImage(byteArrayOf(1), Attachment.VIDEO, seconds)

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
