package dev.hsbrysk.denrei.model

import android.content.Intent
import android.net.Uri
import androidx.core.content.IntentCompat

/** What another app shared: put in the composer of the session the user chooses, and sent there. */
class Shared(val text: String, val images: List<Uri>) {
    /** Shared before a session was chosen for this: both go there. */
    operator fun plus(next: Shared) = Shared(appended(text, next.text), images + next.images)

    companion object {
        /** Null when it isn't a share, or there is nothing in it that an instruction takes. */
        fun of(intent: Intent, ownPackage: String): Shared? {
            val streams = when (intent.action) {
                Intent.ACTION_SEND -> listOfNotNull(IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java))
                Intent.ACTION_SEND_MULTIPLE -> {
                    // Before Android 14 the list may hold anything.
                    val list: List<*>? = IntentCompat.getParcelableArrayListExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)
                    list.orEmpty().filterIsInstance<Uri>()
                }
                else -> return null
            }
            // The app reads them as itself: never a path, or a file of its own.
            val images = streams.filter { it.scheme == "content" && it.authority?.startsWith(ownPackage) == false }
            val text = instruction(
                intent.getCharSequenceExtra(Intent.EXTRA_SUBJECT)?.toString(), intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString(),
            )
            return Shared(text, images).takeIf { text.isNotEmpty() || images.isNotEmpty() }
        }

        /** A browser gives the page's title apart from its link. */
        internal fun instruction(subject: String?, text: String?): String {
            val body = text?.trim().orEmpty()
            val title = subject?.trim().orEmpty()
            return if (title.isEmpty() || title in body) body else "$title\n$body".trim()
        }

        /** After what is written there already. */
        fun appended(draft: String, text: String) = when {
            text.isEmpty() -> draft
            draft.isBlank() -> text
            else -> "${draft.trimEnd()}\n$text"
        }
    }
}
