package dev.hsbrysk.denrei

import android.os.SystemClock
import androidx.biometric.BiometricManager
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

    /** Whether the lock screen asks by itself: once each time the app comes to the front. */
    var asks = true
        private set

    /** The system's own screen for it may put the app in the background. */
    private var asking = false

    fun left() {
        leftAt = SystemClock.elapsedRealtime()
    }

    fun returned() {
        val at = leftAt ?: return
        leftAt = null
        if (!asking) asks = true
        if (preferences.appLock && SystemClock.elapsedRealtime() - at >= preferences.lockAfter * 60_000L) locked = true
    }

    suspend fun unlock(activity: FragmentActivity) {
        if (asking) return
        asks = false
        asking = true
        try {
            if (authenticate(activity, tr("Unlock denrei"))) {
                locked = false
                asks = true
            }
        } finally {
            asking = false
        }
    }

    /** Asks for the owner before an approval, when the setting is on. */
    suspend fun confirmApproval(activity: FragmentActivity): Boolean =
        !preferences.confirmApprovals || authenticate(activity, tr("Confirm the approval"))

    companion object {
        private const val OWNER = BIOMETRIC_WEAK or DEVICE_CREDENTIAL

        fun available(activity: FragmentActivity) =
            BiometricManager.from(activity).canAuthenticate(OWNER) == BiometricManager.BIOMETRIC_SUCCESS

        /** Fails closed: without a way to authenticate, the answer is no. */
        suspend fun authenticate(activity: FragmentActivity, reason: String): Boolean {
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
