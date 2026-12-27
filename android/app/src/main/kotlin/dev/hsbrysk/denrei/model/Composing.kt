package dev.hsbrysk.denrei.model

import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject

/** What the core says of a session's composer (`ComposerShown` there). */
data class ComposerShown(
    val sending: Boolean = false,
    private val said: JsonElement? = null,
    private val noted: JsonElement? = null,
    /** What is sent waits: for the turn to end, or for the conversation to be closed at the Mac. */
    val queues: Boolean = false,
    private val holds: JsonElement? = null,
    /** The Mac takes something from it now. */
    val online: Boolean = false,
    /** Nothing is written. */
    val blank: Boolean = true,
    /** What is written can be sent, once there is any or an image, and the images can. */
    val takes: Boolean = false,
) {
    val error get() = said.saidIfAny()
    val note get() = noted.saidIfAny()
    val placeholder get() = holds.said()

    companion object {
        fun of(o: JsonObject) = ComposerShown(
            o.isOn("sending"), o["error"], o["note"], o.isOn("queues"), o["placeholder"], o.isOn("online"), o.isOn("blank"), o.isOn("takes"),
        )
    }
}

/**
 * How a session's composer sends what is written (docs/spec/07-ios-app.md#composer), and what it says
 * of that. The core has the rules (`compose.rs`); this uploads and sends as it says. There is one for
 * as long as its screen is shown: what was said is gone with it, while an instruction on its way goes on.
 */
open class Composing(val host: HostConnection, val session: SessionModel) {
    /** Runs a command the app or the Mac's denrei runs. */
    var perform: (SlashCommand, String) -> Unit = { _, _ -> }

    init {
        did("opened")
    }

    private val shown get() = session.composer
    val sending get() = shown.sending
    val error get() = shown.error

    /** Why dictation wasn't sent by itself. */
    val note get() = shown.note
    val queues get() = shown.queues
    val placeholder get() = shown.placeholder
    val online get() = shown.online

    /** Nothing written or added. */
    val pristine get() = shown.blank && session.images.isEmpty
    val canSend get() = shown.takes && !pristine && session.images.sendable

    /** The name being typed after `/`, while the palette is open. */
    val query get() = if (sending) null else session.typed?.query

    fun submit() = next(did("send"))

    /** Send Again on an instruction's row: only into an empty composer, so nothing written is lost. */
    fun resend() {
        val request = session.resendRequest ?: return
        session.resendRequest = null
        next(did("send_again", "id" to request.commandId, "text" to request.text))
    }

    fun dictationBegan() {
        did("dictation_began")
    }

    /**
     * What was said, into the composer. [send]: it goes at once if nothing else is in it. [sure]: this is
     * the time for it.
     */
    protected fun dictated(said: String, send: Boolean, sure: Boolean) =
        next(did("dictated", "text" to said, "send" to send, "sure" to sure))

    private fun did(what: String, vararg fields: Pair<String, Any?>): JsonObject? {
        val images = session.images
        return host.did(
            session.id, "composer", "images" to images.known, "sendable" to images.sendable, "do" to jsonOf(what to jsonOf(*fields)),
        ) as? JsonObject
    }

    /** Does what the core says is next. */
    private fun next(answer: JsonObject?) {
        val (what, how) = answer?.entries?.first() ?: return
        val o = how as JsonObject
        when (what) {
            "perform" -> perform(session.commands[o.int("command")!!], o.str("args").orEmpty())
            else -> main.launch(start = CoroutineStart.UNDISPATCHED) { sends(o.long("send")!!, o.obj("attempt")) }
        }
    }

    /** Sends instruction [send] as [attempt], for which its images are uploaded first if there is none. */
    private suspend fun sends(send: Long, attempt: JsonObject?) {
        val how = try {
            val now = PromptAttempt.of(attempt ?: uploaded(send) ?: return)
            host.send(Op.promptSend(session.id, now.text, now.attachments, now.command), now.commandId, now.sentAt) {
                did("handed", "send" to send)
            }
            "taken" to jsonOf()
        } catch (e: CommandFailed) {
            "refused" to jsonOf("attachments" to (e.code == "bad_attachment"), "why" to e.userText)
        } catch (_: NotUploaded) {
            "not_uploaded" to jsonOf()
        } catch (e: Trouble) {
            "lost" to jsonOf("why" to e.userText)
        }
        did("over", "send" to send, "how" to jsonOf(how))
    }

    private suspend fun uploaded(send: Long): JsonObject? {
        val uploaded = session.images.upload(host)
        return did("uploaded", "send" to send, "images" to uploaded.chips.toList(), "ids" to uploaded.ids)?.obj("send")?.obj("attempt")
    }
}
