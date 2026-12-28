package dev.hsbrysk.denrei.core

import dev.hsbrysk.denrei.model.Core
import dev.hsbrysk.denrei.model.Log
import dev.hsbrysk.denrei.model.ServerMessage
import dev.hsbrysk.denrei.model.jsonOf
import dev.hsbrysk.denrei.model.parseObject
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URI
import java.util.Base64
import java.util.concurrent.Executor
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject

/** What the core says, on the main thread, in its order. */
interface CoreEvents {
    /** The core stored new details of a Mac. */
    fun stored(record: JsonObject)

    /** [link]: the number of the link it comes from, 0 for none. */
    fun event(link: Long, host: String, kind: String, json: String)

    /** [json]: the message as it came. */
    fun message(link: Long, host: String, message: ServerMessage, json: String)
}

/** The core in Rust, with what it asks of Android. */
class DeviceCore(
    private val keys: DeviceKeys,
    private val store: HostStore,
    private val gateway: String,
    /** The gateway's notification key; empty in a build without notifications. */
    notifyKey: String,
    app: String,
    version: String,
    build: Int,
    private val main: Executor,
    private val events: () -> CoreEvents?,
) : Core {
    private val device: Long

    init {
        val b64 = Base64.getUrlEncoder().withoutPadding()
        val setup = jsonOf(
            "version" to version, "build" to build, "gateway" to gateway.ifEmpty { null }, "rtc" to JsonObject(emptyMap()),
            "sign_key" to b64.encodeToString(keys.signKey), "box_secret" to b64.encodeToString(keys.boxSecret),
            "hosts" to store.hosts,
            "notify" to notifyKey.ifEmpty { null }?.let {
                jsonOf("gateway_key" to it, "secret" to b64.encodeToString(keys.notifySecret), "service" to "fcm", "app" to app)
            },
        )
        device = Native.create(Face(), setup.toString().toByteArray())
    }

    override fun call(what: String, vararg fields: Pair<String, Any?>): JsonElement {
        val command = jsonOf("do" to what, *fields).toString().toByteArray()
        return Json.parseToJsonElement(Native.call(device, command).decodeToString())
    }

    /** Called on the core's threads. */
    private inner class Face : Platform {
        override fun post(url: ByteArray, body: ByteArray): ByteArray = try {
            post(url.decodeToString(), body)
        } catch (e: IOException) {
            jsonOf("error" to e.toString())
        }.toString().toByteArray()

        override fun store(host: ByteArray): Boolean {
            val record = parseObject(host.decodeToString()) ?: return false
            if (!store.store(record)) return false
            main.execute { events()?.stored(record) }
            return true
        }

        override fun event(link: ByteArray, host: ByteArray, kind: ByteArray, json: ByteArray) {
            val number = link.decodeToString().toLong()
            val id = host.decodeToString()
            val name = kind.decodeToString()
            val text = json.decodeToString()
            if (name == "msg" || name == "welcome") {
                val message = ServerMessage.of(text) ?: return
                main.execute { events()?.message(number, id, message, text) }
            } else {
                main.execute { events()?.event(number, id, name, text) }
            }
        }

        override fun log(line: ByteArray) = Log.add(line.decodeToString())

        override fun sign(message: ByteArray): ByteArray? = try {
            keys.sign(message)
        } catch (e: Exception) {
            Log.add("cannot sign: $e")
            null
        }
    }

    private companion object {
        const val TIMEOUT = 20_000

        /** Far more than the gateway answers with. */
        const val MOST = 1 shl 20

        fun post(url: String, body: ByteArray): JsonObject {
            val http = URI(url).toURL().openConnection() as HttpURLConnection
            try {
                http.requestMethod = "POST"
                http.connectTimeout = TIMEOUT
                http.readTimeout = TIMEOUT
                http.instanceFollowRedirects = false
                http.useCaches = false
                http.doOutput = true
                http.setRequestProperty("Content-Type", "application/json")
                http.setFixedLengthStreamingMode(body.size)
                http.outputStream.use { it.write(body) }
                val status = http.responseCode
                val answer = (if (status < 400) http.inputStream else http.errorStream)?.use { input ->
                    val out = ByteArray(MOST)
                    var read = 0
                    while (read < MOST) {
                        val n = input.read(out, read, MOST - read)
                        if (n < 0) break
                        read += n
                    }
                    out.decodeToString(0, read)
                }
                return jsonOf(
                    "status" to status, "retry_after" to http.getHeaderField("Retry-After")?.trim()?.toLongOrNull()?.takeIf { it >= 0 },
                    "body" to answer.orEmpty(),
                )
            } finally {
                http.disconnect()
            }
        }
    }
}
