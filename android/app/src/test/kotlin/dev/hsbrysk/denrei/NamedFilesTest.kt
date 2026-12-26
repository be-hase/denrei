package dev.hsbrysk.denrei

import dev.hsbrysk.denrei.model.CommandResult
import dev.hsbrysk.denrei.model.FileTransfer
import dev.hsbrysk.denrei.model.NamedFile
import dev.hsbrysk.denrei.model.Op
import dev.hsbrysk.denrei.model.ReplyFiles
import dev.hsbrysk.denrei.model.TransferRefused
import dev.hsbrysk.denrei.model.Trouble
import dev.hsbrysk.denrei.model.int
import java.util.Base64
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test

class NamedFilesTest {
    private val reply = ReplyFiles("claude:a", 3, listOf(NamedFile("/a.html", "text/html", 25)))
    private val asked = mutableListOf<Int>()

    private fun bytes(n: Int, seed: Int = 0) = ByteArray(n) { (it + seed).toByte() }

    /** Fetches a file of a Mac where, before the n-th request, it changes to what [now] gives. */
    private fun fetch(now: (Int) -> ByteArray) = runBlocking {
        FileTransfer.download(reply, "/a.html", null) { op: Op ->
            val file = now(asked.size)
            val offset = buildJsonObject(op.fields).int("offset") ?: 0
            asked += offset
            if (offset > 0 && offset >= file.size) return@download CommandResult(null, "", false, "bad_offset")
            val part = file.copyOfRange(offset, minOf(offset + 10, file.size))
            CommandResult(null, "", true, data = buildJsonObject {
                put("mime", "text/html")
                put("bytes", file.size)
                put("version", file.contentHashCode().toString())
                put("data", Base64.getEncoder().encodeToString(part))
            })
        }.data
    }

    @Test
    fun `a file comes in parts`() {
        assertArrayEquals(bytes(25), fetch { bytes(25) })
        assertEquals(listOf(0, 10, 20), asked)
        assertEquals(0, fetch { bytes(0) }.size)
    }

    @Test
    fun `a file that changes is read again`() {
        assertArrayEquals(bytes(25, 7), fetch { if (it < 2) bytes(25) else bytes(25, 7) })
        asked.clear()
        assertArrayEquals(bytes(5, 7), fetch { if (it < 1) bytes(25) else bytes(5, 7) })
        asked.clear()
        assertThrows(Trouble::class.java) { fetch { bytes(25, it) } }
    }

    @Test
    fun `a refusal says why`() {
        val e = assertThrows(TransferRefused::class.java) {
            runBlocking { FileTransfer.download(reply, "/a.html", null) { CommandResult(null, "", false, "not_found") } }
        }
        assertEquals("not_found", e.code)
    }
}
