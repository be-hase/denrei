package dev.hsbrysk.denrei.core

import dev.hsbrysk.denrei.model.Log
import dev.hsbrysk.denrei.model.jsonOf
import dev.hsbrysk.denrei.model.parseObject
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import java.lang.ref.PhantomReference
import java.lang.ref.ReferenceQueue

/**
 * The sessions of one Mac: what the core in Rust makes of the Mac's messages and of what the user
 * does (`daemon/crates/denrei-app`). It answers with `{"answer", "changes"}`, what is to be shown
 * that wasn't, or null when it couldn't read it. On the main thread.
 */
class SessionCore {
    private val sessions = Native.open()

    init {
        held += Held(this, sessions)
        // Those of the Macs forgotten since, once no screen and no answer still to come has them.
        while (true) {
            val unused = gone.poll() as? Held ?: break
            held -= unused
            Native.close(unused.sessions)
        }
    }

    private class Held(core: SessionCore, val sessions: Long) : PhantomReference<SessionCore>(core, gone)

    /** The Mac's message [json]. [images]: those in the composer of the session it is about, each with its upload's id. */
    fun said(json: String, images: List<Pair<String, String?>> = emptyList()): JsonObject? {
        val composer = if (images.isEmpty()) {
            ""
        } else {
            """"images":${JsonArray(images.map { (id, upload) -> JsonArray(listOf(JsonPrimitive(id), JsonPrimitive(upload))) })},"""
        }
        return tell("""{"now":${System.currentTimeMillis()},$composer"message":$json}""")
    }

    /** What the user did in session [s], or the app for them: `Do` in the core. */
    fun did(s: String, what: String, vararg fields: Pair<String, Any?>): JsonObject? =
        tell(jsonOf("now" to System.currentTimeMillis(), "s" to s, "do" to jsonOf(what to jsonOf(*fields))).toString())

    /** What the user or the app did about the Mac's launches: `HostDo` in the core. */
    fun did(what: String, fields: JsonObject): JsonObject? =
        tell(jsonOf("now" to System.currentTimeMillis(), "launches" to jsonOf(what to fields)).toString())

    /** ...or in New Session, [form]: `FormDo` there. [images]: those it has, by their own ids. */
    fun form(form: Long, what: JsonObject, images: List<String>): JsonObject? =
        tell(jsonOf("now" to System.currentTimeMillis(), "form" to jsonOf("n" to form, "images" to images, "do" to what)).toString())

    /** ...or in the Resume sheet, [form]: `ResumeDo` there. */
    fun resume(form: Long, what: JsonObject): JsonObject? =
        tell(jsonOf("now" to System.currentTimeMillis(), "resume" to jsonOf("n" to form, "do" to what)).toString())

    /**
     * What the app knows of the Mac beside its messages: the agents whose conversations it resumes, what
     * it takes for each agent, and what each runs with when nothing is chosen (`Mac` in the core).
     */
    fun knows(online: Boolean, resumes: Set<String>, catalogs: JsonObject, defaults: JsonArray): JsonObject? {
        val mac = jsonOf("online" to online, "resumes" to resumes, "catalogs" to catalogs, "defaults" to defaults)
        return tell(jsonOf("now" to System.currentTimeMillis(), "mac" to mac).toString())
    }

    private fun tell(call: String): JsonObject? = try {
        parseObject(Native.tell(sessions, call.toByteArray()).decodeToString())
    } catch (e: RuntimeException) {
        Log.add("the core passed over a call: ${e.message}")
        null
    }

    companion object {
        private val gone = ReferenceQueue<SessionCore>()
        private val held = mutableSetOf<Held>()

        /** What the `detail` of a text of the Mac's says, for the app to translate. */
        fun text(detail: JsonObject): JsonElement = ask("text", detail)

        /** What the core says to a question that is about no Mac: `Question` there. */
        fun ask(what: String, with: JsonObject): JsonElement =
            Json.parseToJsonElement(Native.ask(jsonOf(what to with).toString().toByteArray()).decodeToString())
    }
}
