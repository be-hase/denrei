package dev.hsbrysk.denrei

import android.os.Build
import android.os.SystemClock
import androidx.biometric.BiometricManager
import androidx.biometric.BiometricManager.Authenticators.BIOMETRIC_STRONG
import androidx.biometric.BiometricManager.Authenticators.BIOMETRIC_WEAK
import androidx.biometric.BiometricManager.Authenticators.DEVICE_CREDENTIAL
import androidx.biometric.BiometricPrompt
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.fragment.app.FragmentActivity
import dev.hsbrysk.denrei.model.Preferences
import kotlin.coroutines.resume
import kotlinx.coroutines.suspendCancellableCoroutine

/**
 * The owner's fingerprint, face or screen lock on open and after some time in the background, and
 * for approvals when that is turned on.
 */
class AppLock(private val preferences: Preferences) {
    var locked by mutableStateOf(preferences.appLock)
        private set
    private var leftAt: Long? = null
    private var inFront = false

    /** Whether the lock screen asks by itself: once each time the app comes to the front. */
    var asks = true
        private set

    /** The lock screen asks now. */
    private var unlocking = false

    /** How many of the system's own screens ask for the owner: they may put the app in the background. */
    private var asking = 0

    /** Until then, coming back is from one of those, which the owner passed. */
    private var passedUntil = 0L

    /**
     * Until then, coming to the front is from one of those, and no reason to ask again. Android 10
     * only: later, they show over the app and don't stop it.
     */
    private var askedUntil = 0L

    /** The app's activity is no longer seen. */
    fun left() {
        inFront = false
        leftAt = leftAt ?: SystemClock.elapsedRealtime()
    }

    /** It is about to be seen again: locks before anything shows. */
    fun returned() {
        inFront = true
        if (leftAt != null && !unlocking && SystemClock.elapsedRealtime() >= askedUntil) asks = true
        if (asking == 0) lockIfDue()
        passedUntil = 0
    }

    private fun lockIfDue() {
        val at = leftAt ?: return
        val now = SystemClock.elapsedRealtime()
        leftAt = null
        if (preferences.appLock && now >= passedUntil && now - at >= preferences.lockAfter * 60_000L) locked = true
    }

    /** Asks for the owner. No is the answer without a way to ask, or once it was dismissed. */
    suspend fun confirm(activity: FragmentActivity, reason: String): Boolean {
        asking += 1
        try {
            val passed = authenticate(activity, reason)
            // The app may come back to the front only after this.
            val soon = SystemClock.elapsedRealtime() + 2000
            // In front already, whatever was away was for this; a later trip counts again.
            if (passed && inFront) leftAt = null else if (passed) passedUntil = soon
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) askedUntil = soon
            return passed
        } finally {
            asking -= 1
            if (inFront && asking == 0) lockIfDue()
        }
    }

    suspend fun unlock(activity: FragmentActivity) {
        if (unlocking) return
        asks = false
        unlocking = true
        try {
            if (confirm(activity, tr("Unlock denrei"))) {
                locked = false
                asks = true
            }
        } finally {
            unlocking = false
        }
    }

    /** Asks for the owner before an approval, when the setting is on. */
    suspend fun confirmApproval(activity: FragmentActivity): Boolean =
        !preferences.confirmApprovals || confirm(activity, tr("Confirm the approval"))

    companion object {
        /** Android 10 can't be asked for a strong biometric and the screen lock together. */
        private val OWNER = (if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) BIOMETRIC_STRONG else BIOMETRIC_WEAK) or DEVICE_CREDENTIAL

        fun available(activity: FragmentActivity) =
            BiometricManager.from(activity).canAuthenticate(OWNER) == BiometricManager.BIOMETRIC_SUCCESS

        private suspend fun authenticate(activity: FragmentActivity, reason: String): Boolean {
            if (!available(activity)) return false
            return suspendCancellableCoroutine { waiting ->
                val prompt = BiometricPrompt(
                    activity, activity.mainExecutor,
                    object : BiometricPrompt.AuthenticationCallback() {
                        override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                            if (waiting.isActive) waiting.resume(true)
                        }

                        override fun onAuthenticationError(code: Int, text: CharSequence) {
                            if (waiting.isActive) waiting.resume(false)
                        }
                    },
                )
                prompt.authenticate(BiometricPrompt.PromptInfo.Builder().setTitle(reason).setAllowedAuthenticators(OWNER).build())
                waiting.invokeOnCancellation { prompt.cancelAuthentication() }
            }
        }
    }
}
