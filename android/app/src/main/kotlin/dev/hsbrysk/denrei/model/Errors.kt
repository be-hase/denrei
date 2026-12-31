package dev.hsbrysk.denrei.model

import dev.hsbrysk.denrei.core.SessionCore
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

/** An error with words for the user. Its message is for the log. */
abstract class Trouble(message: String) : Exception(message) {
    /**
     * What the user is told, for the app to translate when it shows it ([said]). [asked]: what didn't
     * work, as one error reads differently for each (`Asked` in the core).
     */
    abstract fun words(asked: JsonElement? = null): JsonElement
}

fun Throwable.words(asked: JsonElement? = null): JsonElement =
    (this as? Trouble)?.words(asked) ?: JsonPrimitive(localizedMessage ?: toString())

/** What the user is told, in the language the app has then: for what isn't kept until it changes. */
val Throwable.userText: String get() = words().said()

/** The core's words for what [failed], as it takes it (`daemon/crates/denrei-app/src/refusal.rs`). */
internal fun refusal(failed: JsonElement, asked: JsonElement?): JsonElement =
    SessionCore.ask("refusal", jsonOf("failed" to failed, "asked" to asked))

/** One of the app's own, with what it says. */
open class Said(private val words: JsonElement) : Trouble(words.toString()) {
    override fun words(asked: JsonElement?) = words
}

/** Why something with a Mac didn't work, as the core says it (`denrei-device/src/fail.rs`). */
class ConnectionFailed(val error: JsonObject) : Trouble(error.toString()) {
    constructor(code: String) : this(jsonOf("code" to code))

    val code = error.str("code").orEmpty()
    override fun words(asked: JsonElement?) = refusal(jsonOf("connection" to error), asked)

    /** `app` or `mac`: the side that is too old for the other. */
    val outdated: String? get() = SessionCore.ask("outdated", error).text

    /** The connection was refused in cleartext, which anyone on the network could have sent: shown, never acted on. */
    val refused get() = code == "aborted"

    /** Where on the way to a Mac it was, [throughHub] or not: `at` and `over` ([Route]), as far as it tells. */
    fun broke(throughHub: Boolean) = SessionCore.ask("broke", jsonOf("error" to error, "hub" to throughHub)) as? JsonObject

    /** Why connecting to [mac] failed, through [hub] if it is reached through another Mac. */
    fun connecting(mac: String, hub: String?) = words(jsonOf("connect" to jsonOf("mac" to mac, "hub" to hub))).said()
}

/** The Mac refused a command. */
class CommandFailed(val code: String?, val answer: MacText? = null, val data: JsonObject? = null) :
    Trouble(answer?.english ?: code ?: "refused") {
    override fun words(asked: JsonElement?) =
        refusal(jsonOf("command" to jsonOf("code" to code, "message" to answer?.english, "detail" to answer?.detail)), asked)
}

/** What the user is told when the Mac refuses a launch command. */
object LaunchRefusal {
    enum class Kind { CANDIDATES, START, END, SETTINGS, RESUME }

    /** For the app to translate when it shows it. */
    fun words(error: Throwable, kind: Kind) = error.words(JsonPrimitive(kind.name.lowercase()))

    fun text(error: Throwable, kind: Kind) = words(error, kind).said()

    /** What to do about a failed launch, beside its reason, which are Claude Code's own words. */
    fun advice(agent: String, reason: MacText?): String? =
        reason?.let { SessionCore.ask("advice", jsonOf("agent" to agent, "reason" to it.english)) }.saidIfAny()
}
