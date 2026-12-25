package dev.hsbrysk.denrei.core

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.speech.tts.TextToSpeech
import android.speech.tts.UtteranceProgressListener
import dev.hsbrysk.denrei.model.Log
import dev.hsbrysk.denrei.model.main
import dev.hsbrysk.denrei.tr
import java.util.Locale
import kotlinx.coroutines.launch

/** Reads final replies aloud (docs/spec/07-ios-app.md#reading-replies-aloud). */
class ReplyReader(private val context: Context) {
    /** Called when a reply has been read to its end, not when it was stopped. */
    var finished: () -> Unit = {}
    private var engine: TextToSpeech? = null
    private var ready = false
    private var waiting: String? = null

    /** The reply being read: what is said of any other is late. */
    private var current = 0
    private var last: String? = null

    private val attributes = AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_ASSISTANT)
        .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH).build()
    private val audio = context.getSystemService(AudioManager::class.java)
    private val focus = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_MAY_DUCK).setAudioAttributes(attributes)
        .setOnAudioFocusChangeListener { if (it < 0) stop() }.build()

    /** The headphones went: it doesn't go on through the speaker. */
    private val unplugged = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) = stop()
    }
    private var watching = false

    fun read(markdown: String) {
        val text = SpokenText.of(markdown)
        stop()
        if (text.isEmpty()) return
        waiting = text
        if (engine == null) {
            engine = TextToSpeech(context) { status ->
                main.launch {
                    ready = status == TextToSpeech.SUCCESS
                    if (ready) speak() else Log.add("voice: cannot read aloud: $status")
                }
            }
        } else if (ready) {
            speak()
        }
    }

    private fun speak() {
        val engine = engine ?: return
        val text = waiting ?: return
        waiting = null
        // A call has the audio.
        if (audio.requestAudioFocus(focus) != AudioManager.AUDIOFOCUS_REQUEST_GRANTED) return
        context.registerReceiver(unplugged, IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY))
        watching = true
        engine.setAudioAttributes(attributes)
        engine.language = if (SpokenText.isJapanese(text)) Locale.JAPAN else context.resources.configuration.locales[0]
        engine.setOnUtteranceProgressListener(Progress())
        current += 1
        val parts = SpokenText.parts(text, TextToSpeech.getMaxSpeechInputLength() - 1)
        last = "$current-${parts.lastIndex}"
        parts.forEachIndexed { i, part ->
            engine.speak(part, if (i == 0) TextToSpeech.QUEUE_FLUSH else TextToSpeech.QUEUE_ADD, null, "$current-$i")
        }
    }

    private inner class Progress : UtteranceProgressListener() {
        override fun onStart(id: String?) {}

        override fun onDone(id: String?) = over(id, true)

        @Deprecated("Deprecated in Java")
        override fun onError(id: String?) = over(id, false)

        private fun over(id: String?, whole: Boolean) {
            main.launch {
                if (id == null || id != last) return@launch
                last = null
                letGo()
                if (whole) finished()
            }
        }
    }

    fun stop() {
        waiting = null
        if (last == null) return
        last = null
        engine?.stop()
        letGo()
    }

    private fun letGo() {
        audio.abandonAudioFocusRequest(focus)
        if (watching) context.unregisterReceiver(unplugged)
        watching = false
    }

    fun close() {
        stop()
        engine?.shutdown()
        engine = null
        ready = false
    }
}

/** A reply as it is read aloud: without Markdown's marks, its code blocks only counted. */
object SpokenText {
    /** Kana or kanji. */
    fun isJapanese(text: String) = text.any { it in '\u3040'..'\u30ff' || it in '\u4e00'..'\u9fff' }

    /** Pieces of at most [most] characters, cut between lines where that works. */
    fun parts(text: String, most: Int): List<String> {
        val out = mutableListOf<String>()
        for (piece in text.lines().flatMap { it.chunked(most) }) {
            val last = out.lastOrNull()
            if (last != null && last.length + 1 + piece.length <= most) out[out.lastIndex] = "$last\n$piece" else out += piece
        }
        return out
    }

    fun of(markdown: String): String {
        val out = mutableListOf<String>()
        // The opening fence: only a like one, at least as long and as deep in quotes, closes it.
        var fence: String? = null
        var fenceDepth = 0
        var count = 0
        fun code() {
            out += tr("Code block, %lld lines.", count)
            fence = null
        }
        for (raw in markdown.lines()) {
            var line = raw.trim()
            var depth = 0
            while (line.startsWith(">")) {
                line = line.drop(1).trim()
                depth += 1
            }
            // A quoted block ends with its quote.
            if (fence != null && depth < fenceDepth) code()
            val run = line.takeWhile { it == line[0] }.takeIf { it.length >= 3 && it[0] in "`~" }
            val open = fence
            if (run != null && (open == null || run.startsWith(open) && depth == fenceDepth && line.length == run.length)) {
                if (open != null) {
                    code()
                } else {
                    fence = run
                    fenceDepth = depth
                    count = 0
                }
            } else if (open != null) {
                count += 1
            } else if (!(line.startsWith("|") && line.all { it in "|-: " })) {
                inline(block(line)).takeIf { it.isNotEmpty() }?.let { out += it }
            }
        }
        if (fence != null) code()
        return out.joinToString("\n")
    }

    /** Without a heading's, a list's or a table's marks. */
    private fun block(line: String): String {
        if (line.all { it in "-*_ " }) return ""
        val text = line.trimStart('#').trimStart().replaceFirst(Regex("^[-*+] "), "")
        if (!text.startsWith("|")) return text
        return text.split('|').map { it.trim() }.filter { it.isNotEmpty() }.joinToString(", ")
    }

    private val link = Regex("""!?\[([^\]]*)]\([^)]*\)""")
    private val marks = Regex("""\*\*|__|~~|[`*]""")
    private val emphasis = Regex("""(^|\s)_([^_]+)_(?=\s|$)""")

    private fun inline(text: String) = text.replace(link, "$1").replace(marks, "").replace(emphasis, "$1$2").trim()
}
