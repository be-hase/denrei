package dev.hsbrysk.denrei

import dev.hsbrysk.denrei.core.Safe
import dev.hsbrysk.denrei.model.Core
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.ImageCache
import dev.hsbrysk.denrei.model.Kept
import dev.hsbrysk.denrei.model.ServerMessage
import dev.hsbrysk.denrei.model.jsonOf
import java.io.File
import java.util.Locale
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import kotlinx.coroutines.test.setMain
import kotlinx.serialization.json.JsonNull

/** The models run on the main thread: here, on the test's own. */
@OptIn(ExperimentalCoroutinesApi::class)
fun onMain() = Dispatchers.setMain(UnconfinedTestDispatcher())

fun useStrings(locale: Locale = Locale.ENGLISH) = Strings.load(File(System.getProperty("denrei.strings")!!).readText(), locale)

class KeptInMemory : Kept {
    private val values = mutableMapOf<String, String>()

    override fun get(key: String) = values[key]

    override fun set(key: String, value: String?) {
        if (value == null) values.remove(key) else values[key] = value
    }
}

class SafeInMemory : Safe {
    val files = mutableMapOf<String, ByteArray>()
    var broken = false

    override fun read(name: String) = files[name]

    override fun write(name: String, data: ByteArray) {
        if (broken) error("full")
        files[name] = data
    }
}

/** A core that takes every command and answers nothing. */
val silentCore = object : Core {
    override fun call(what: String, vararg fields: Pair<String, Any?>) = JsonNull
}

fun host(id: String = "h1", core: Core = silentCore) = HostConnection(
    jsonOf("id" to id, "name" to "Mac $id"), core, KeptInMemory(), ImageCache(File(System.getProperty("java.io.tmpdir"), "denrei-test")),
).also { it.event("state", """{"state":"online"}""") }

fun HostConnection.says(json: String) = message(ServerMessage.of(json) ?: error("not a message: $json"), json)
