package dev.hsbrysk.denrei.core

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.AudioDeviceInfo
import android.media.AudioManager
import android.os.Build
import android.os.Bundle
import android.speech.RecognitionListener
import android.speech.RecognizerIntent
import android.speech.SpeechRecognizer
import android.view.inputmethod.InputMethodManager
import androidx.annotation.RequiresApi
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.hsbrysk.denrei.Strings
import dev.hsbrysk.denrei.model.Log
import dev.hsbrysk.denrei.model.appending
import dev.hsbrysk.denrei.model.main
import dev.hsbrysk.denrei.tr
import java.util.Locale
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Dictation with the device's own speech recognition (docs/spec/07-ios-app.md#voice-input,
 * ADR-0007): the audio never leaves the device. A device that recognizes speech only over the
 * network has no mic button.
 */
class Dictation(private val context: Context) {
    enum class State {
        IDLE, LISTENING,

        /** Stopped: the last words are being recognized. */
        FINISHING,
    }

    var state by mutableStateOf(State.IDLE)
        private set
    val active get() = state != State.IDLE

    /** What was recognized so far; the end of it may still change. */
    val draft get() = if (heard.isEmpty() || latest.isEmpty()) heard + latest else heard.appending(latest)
    private var heard by mutableStateOf("")
    private var latest by mutableStateOf("")
    var error by mutableStateOf<String?>(null)
        private set

    /** Words that help recognition: the names in the session's project. */
    var vocabulary = listOf<String>()

    /** How loud it was lately, 0 to 1, the latest last. */
    val levels = mutableStateListOf<Float>()

    /** Heard before listening was cut short: for the draft, to be looked over. */
    var leftover by mutableStateOf<String?>(null)
        private set

    private var recognizer: SpeechRecognizer? = null
    private var intent: Intent? = null
    private var finished: CompletableDeferred<Unit>? = null

    /** Hands-free: called once the speaker pauses after saying something. */
    private var paused: ((String) -> Unit)? = null

    /**
     * Listens until [stop] or [cancel]. With [paused] it listens only through a headset, once, and
     * hands over what was said when the speaker pauses.
     */
    fun start(language: String, paused: ((String) -> Unit)? = null) {
        if (active) return
        error = null
        heard = ""
        latest = ""
        levels.clear()
        if (!available(context) || Build.VERSION.SDK_INT < Build.VERSION_CODES.S) {
            error = tr("Speech recognition isn't available on this device.")
            return
        }
        if (context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            error = tr("Denrei may not use the microphone. Allow it in Settings.")
            return
        }
        if (paused != null && !Headset.connected(context)) {
            error = tr("Hands-free listening needs headphones.")
            return
        }
        this.paused = paused
        listen(locale(language))
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private fun listen(locale: Locale) {
        val intent = Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH)
            .putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM)
            .putExtra(RecognizerIntent.EXTRA_LANGUAGE, locale.toLanguageTag())
            .putExtra(RecognizerIntent.EXTRA_PARTIAL_RESULTS, true)
            .putExtra(RecognizerIntent.EXTRA_PREFER_OFFLINE, true)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && vocabulary.isNotEmpty()) {
            intent.putStringArrayListExtra(RecognizerIntent.EXTRA_BIASING_STRINGS, ArrayList(vocabulary.take(MOST_WORDS)))
        }
        this.intent = intent
        state = State.LISTENING
        recognizer = SpeechRecognizer.createOnDeviceSpeechRecognizer(context).also {
            it.setRecognitionListener(Listener(it, locale))
            it.startListening(intent)
        }
    }

    /** What was said, once the last words are recognized. Null if listening ended otherwise. */
    suspend fun stop(): String? {
        if (state != State.LISTENING) return null
        paused = null
        state = State.FINISHING
        val done = CompletableDeferred<Unit>().also { finished = it }
        recognizer?.stopListening()
        withTimeoutOrNull(LAST_WORDS) { done.await() }
        // Dropped, or cut short, meanwhile.
        if (state != State.FINISHING || finished !== done) return null
        return draft.trim().also { letGo() }
    }

    /** Drops what was said. */
    fun cancel() {
        if (active) letGo()
    }

    /** What was heard stays, for the draft: the app or the session left the screen. */
    fun interrupt() {
        if (!active) return
        val said = draft.trim()
        letGo()
        if (said.isNotEmpty()) leftover = said
    }

    fun takeLeftover(): String? = leftover.also { leftover = null }

    private fun letGo() {
        recognizer?.destroy()
        recognizer = null
        intent = null
        paused = null
        state = State.IDLE
        finished?.complete(Unit)
        finished = null
    }

    private fun fail(why: String) {
        interrupt()
        error = why
    }

    /** The recognizer stops at each pause: while the user dictates, it is started again. */
    private inner class Listener(private val of: SpeechRecognizer, private val locale: Locale) : RecognitionListener {
        private val past get() = recognizer !== of

        private fun Bundle?.words() = this?.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)?.firstOrNull().orEmpty().trim()

        override fun onPartialResults(partial: Bundle?) {
            // An empty one comes now and then between fuller ones.
            if (!past) partial.words().takeIf { it.isNotEmpty() }?.let { latest = it }
        }

        override fun onResults(results: Bundle?) {
            if (past) return
            results.words().ifEmpty { latest }.let { if (it.isNotEmpty()) heard = heard.appending(it) }
            latest = ""
            goOn()
        }

        private fun goOn() {
            val then = paused
            when {
                state == State.FINISHING -> finished?.complete(Unit)
                then != null -> {
                    val said = draft.trim()
                    val headset = Headset.connected(context)
                    letGo()
                    // Without the headset, someone else may have been heard.
                    if (said.isNotEmpty() && headset) then(said) else if (said.isNotEmpty()) leftover = said
                }
                else -> of.startListening(intent)
            }
        }

        override fun onError(code: Int) {
            if (past) return
            when (code) {
                // Nothing was said for a while, or nothing that is a word.
                SpeechRecognizer.ERROR_NO_MATCH, SpeechRecognizer.ERROR_SPEECH_TIMEOUT -> {
                    if (latest.isNotEmpty()) heard = heard.appending(latest)
                    latest = ""
                    goOn()
                }
                SpeechRecognizer.ERROR_LANGUAGE_UNAVAILABLE -> {
                    val name = locale.getDisplayName(Strings.locale)
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) intent?.let(of::triggerModelDownload)
                    fail(tr("This device is getting speech recognition for %@. Try again in a while.", name))
                }
                SpeechRecognizer.ERROR_LANGUAGE_NOT_SUPPORTED ->
                    fail(tr("Speech recognition doesn't support %@ on this device.", locale.getDisplayName(Strings.locale)))
                SpeechRecognizer.ERROR_INSUFFICIENT_PERMISSIONS -> fail(tr("Denrei may not use the microphone. Allow it in Settings."))
                else -> {
                    Log.add("voice: recognition failed: $code")
                    fail(tr("Speech recognition failed. Try again."))
                }
            }
        }

        override fun onRmsChanged(level: Float) {
            if (past) return
            // About -2 (the room) to 10 (loud), as the recognizers give it.
            levels += ((level + 1) / 10).coerceIn(0f, 1f)
            if (levels.size > MOST_LEVELS) levels.removeAt(0)
        }

        override fun onReadyForSpeech(params: Bundle?) {}

        override fun onBeginningOfSpeech() {}

        override fun onBufferReceived(buffer: ByteArray?) {}

        override fun onEndOfSpeech() {}

        override fun onEvent(type: Int, params: Bundle?) {}
    }

    /** The one set, or the keyboard's, or the device's. */
    private fun locale(language: String): Locale {
        if (language.isNotEmpty()) return Locale.forLanguageTag(language)
        val keyboard = context.getSystemService(InputMethodManager::class.java).currentInputMethodSubtype?.languageTag
        val used = keyboard?.takeIf { it.isNotEmpty() }?.let(Locale::forLanguageTag)
            ?: context.resources.configuration.locales[0]
        // Recognizers name a language with its region.
        return when {
            used.country.isNotEmpty() -> used
            used.language == "ja" -> Locale.JAPAN
            used.language == "en" -> Locale.US
            else -> used
        }
    }

    companion object {
        private const val LAST_WORDS = 4000L
        private const val MOST_WORDS = 500
        private const val MOST_LEVELS = 160

        /** Whether the device recognizes speech by itself. */
        fun available(context: Context) =
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && SpeechRecognizer.isOnDeviceRecognitionAvailable(context)
    }
}

/** What the audio goes through. */
object Headset {
    private val headphones = setOf(
        AudioDeviceInfo.TYPE_WIRED_HEADPHONES, AudioDeviceInfo.TYPE_WIRED_HEADSET, AudioDeviceInfo.TYPE_BLUETOOTH_A2DP,
        AudioDeviceInfo.TYPE_BLUETOOTH_SCO, AudioDeviceInfo.TYPE_USB_HEADSET, 26, // TYPE_BLE_HEADSET, from API 31
    )

    fun connected(context: Context) = context.getSystemService(AudioManager::class.java)
        .getDevices(AudioManager.GET_DEVICES_OUTPUTS).any { it.type in headphones }
}
