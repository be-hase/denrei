package dev.hsbrysk.denrei

import dev.hsbrysk.denrei.core.HostStore
import dev.hsbrysk.denrei.model.jsonOf
import dev.hsbrysk.denrei.model.str
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

class HostStoreTest {
    @Before
    fun main() = onMain()

    private val safe = SafeInMemory()
    private fun mac(id: String, name: String = id) = jsonOf("id" to id, "name" to name)
    private fun HostStore.names() = hosts.map { it.str("name") }

    @Test
    fun `only the Mac being added joins the list`() {
        val store = HostStore(safe)
        assertTrue(store.store(mac("a")))
        assertEquals(emptyList<String>(), store.names())
        store.adding("a") { store.store(mac("a")) }
        store.store(mac("a", "renamed"))
        assertEquals(listOf("renamed"), HostStore(safe).names())
    }

    @Test
    fun `a forgotten Mac is told until it is, or for 30 days`() {
        var now = 0L
        val store = HostStore(safe) { now }
        store.adding("a") { store.store(mac("a")) }
        store.forget("a", tell = true)
        assertEquals(emptyList<String>(), store.names())
        // The core's last word on it doesn't bring it back.
        store.store(mac("a"))
        assertEquals(listOf("a"), HostStore(safe) { now }.untold.map { it.id })
        now = HostStore.LIFETIME
        assertEquals(emptyList<String>(), HostStore(safe) { now }.untold.map { it.id })
        store.told("a")
        assertEquals(emptyList<HostStore.Untold>(), store.untold)
    }

    @Test
    fun `paired again, it isn't told any more`() {
        val store = HostStore(safe)
        store.adding("a") { store.store(mac("a")) }
        store.forget("a", tell = true)
        store.adding("a") { store.store(mac("a")) }
        assertEquals(0, store.untold.size)
        assertEquals(listOf("a"), store.names())
    }

    @Test
    fun `told of an earlier pairing, it is still to be told of the later one`() {
        val store = HostStore(safe)
        fun paired(enrollment: Long) = jsonOf("id" to "a", "name" to "a", "enrollment" to enrollment)
        store.tell(paired(1))
        store.tell(paired(2))
        store.told("a", 1)
        assertEquals(listOf("a"), HostStore(safe).untold.map { it.id })
        store.told("a", 2)
        assertEquals(0, HostStore(safe).untold.size)
    }

    @Test
    fun `nothing changes when it can't be written`() {
        val store = HostStore(safe)
        store.adding("a") { store.store(mac("a")) }
        safe.broken = true
        assertFalse(store.forget("a", tell = true))
        assertEquals(listOf("a"), store.names())
        assertEquals(0, store.untold.size)
    }

    @Test
    fun `a list that can't be read isn't taken for an empty one`() {
        safe.files["hosts"] = "{".toByteArray()
        assertThrows(IllegalStateException::class.java) { HostStore(safe) }
    }
}
