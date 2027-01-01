package dev.hsbrysk.denrei.model

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlin.reflect.KProperty

/** The user's settings. */
class Preferences(private val kept: Kept) {
    /** Unlock on open, and after some time in the background. */
    var appLock by Setting(false) { it == "true" }

    /** Minutes in the background before the app locks again. */
    var lockAfter by Setting(5) { it.toIntOrNull() }

    /** Ask for the owner before an approval. */
    var confirmApprovals by Setting(false) { it == "true" }
    var imageLongEdge by Setting(ImagePreparation.LONG_EDGE) { it.toIntOrNull() }
    var imageFormat by Setting(ImagePreparation.Format.AUTOMATIC) { name -> ImagePreparation.Format.entries.find { it.name == name } }

    /** `ja-JP`, `en-US`, or empty for the device's. */
    var voiceLanguage by Setting("") { it }
    var sendAfterDictation by Setting(false) { it == "true" }
    var readAloud by Setting(false) { it == "true" }
    var handsFree by Setting(false) { it == "true" }

    /** The groups of notifications the user wants of every Mac, separated by commas; `null` until it is settled. */
    var notifyOn by Setting<String?>(null) { it }

    /** The list of sessions is by project, not by state. */
    var sessionsByProject by Setting(false) { it == "true" }

    var appearance by Setting(Appearance.SYSTEM) { name -> Appearance.entries.find { it.name == name } }

    /** The name sent when pairing. */
    var deviceName by Setting("") { it }

    /** The agent last picked in New Session, on any Mac. */
    var lastAgent by Setting(Agent.CLAUDE) { name -> name.takeIf { it in Agent.all } }

    val images get() = ImageSettings(imageLongEdge, imageFormat)

    /** The settings last launched with, for each agent: New Session starts from them. */
    fun launchSettings(agent: String) = LaunchSettings.of(kept.json("launch.settings.$agent"))

    fun remember(settings: LaunchSettings, agent: String) {
        kept["launch.settings.$agent"] = if (settings.isDefault) {
            null
        } else {
            jsonOf("model" to settings.model, "effort" to settings.effort, "mode" to settings.mode).toString()
        }
    }

    private inner class Setting<T>(private val default: T, private val read: (String) -> T?) {
        private lateinit var name: String
        private var value by mutableStateOf(default)

        operator fun provideDelegate(owner: Preferences, property: KProperty<*>): Setting<T> {
            name = "settings.${property.name}"
            value = kept[name]?.let(read) ?: default
            return this
        }

        operator fun getValue(owner: Preferences, property: KProperty<*>): T = value

        operator fun setValue(owner: Preferences, property: KProperty<*>, new: T) {
            value = new
            kept[name] = if (new == default) null else if (new is Enum<*>) new.name else new.toString()
        }
    }
}
