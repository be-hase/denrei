package dev.hsbrysk.denrei.model

import dev.hsbrysk.denrei.core.SessionCore
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

// What an agent runs with. The rules are the core's (`daemon/crates/denrei-app/src/settings.rs`).

private fun ask(what: String, vararg with: Pair<String, Any?>) = SessionCore.ask("settings", jsonOf(what to jsonOf(*with)))

/** What a launched session runs with: each one left out is the agent's own default. */
data class LaunchSettings(val model: String? = null, val effort: String? = null, val mode: String? = null) {
    val isDefault get() = this == LaunchSettings()
    internal val json get() = jsonOf(MODEL to model, EFFORT to effort, MODE to mode)

    companion object {
        const val MODEL = "model"
        const val EFFORT = "effort"
        const val MODE = "mode"

        fun of(o: JsonObject?): LaunchSettings = LaunchSettings(o?.str(MODEL), o?.str(EFFORT), o?.str(MODE))

        /** As [of], without a value that isn't one. */
        fun checked(o: JsonObject?): LaunchSettings =
            if (o == null) LaunchSettings() else of(SessionCore.ask("settings", jsonOf("defaults" to o)) as JsonObject)
    }
}

/** A model of an agent's catalog (docs/spec/05-protocol.md#models). */
data class AgentModel(
    val model: String,
    val name: String,
    val defaultEffort: String? = null,
    val efforts: List<String> = emptyList(),
    /** The agent runs it when none is chosen, as far as its catalog says. */
    val isDefault: Boolean = false,
    /** An earlier one, listed apart from those the agent recommends. */
    val isOlder: Boolean = false,
) {
    internal val json
        get() = jsonOf(
            "model" to model, "name" to name, "default_effort" to defaultEffort, "efforts" to efforts, "default" to isDefault, "older" to isOlder,
        )

    companion object {
        internal fun of(o: JsonObject) = AgentModel(
            o.str("model").orEmpty(), o.str("name").orEmpty(), o.str("default_effort"), o.strings("efforts"), o.isOn("default"), o.isOn("older"),
        )

        /** The models of [agent] and its permission modes, from an answer to `launch.models`. */
        fun catalog(data: JsonObject?, agent: String): Pair<List<AgentModel>, List<String>> {
            val said = ask("catalog", "agent" to agent, "data" to (data ?: JsonObject(emptyMap()))) as JsonObject
            return said.objects("models").map(::of) to said.strings("modes")
        }
    }
}

internal val List<AgentModel>.json get() = JsonArray(map { it.json })

/** One of a picker's rows. Without an [id] it is the default. */
data class Pick(val id: String?, private val named: JsonElement?, private val described: JsonElement?) {
    val name: String get() = named.said()
    val about: String? get() = described.saidIfAny()

    companion object {
        fun of(o: JsonObject) = Pick(o.str("id"), o["name"], o["about"])
    }
}

/** The permission modes the app offers, by agent: their names, and what each does in a line. */
object Modes {
    fun pick(mode: String?, agent: String) = Pick.of(ask("mode", "agent" to agent, "mode" to mode) as JsonObject)

    /** Those a running session can be switched to from [current]. [unsaid]: the Mac doesn't say which the default is. */
    fun offered(agent: String, listed: List<String>?, current: String? = null, unsaid: Boolean = false): List<Pick> =
        (ask("modes", "agent" to agent, "listed" to listed, "current" to current, "unsaid" to unsaid) as JsonArray).map { Pick.of(it as JsonObject) }
}

/**
 * The model of a session and its effort, for the chip. [replying] and [running] are what it runs with;
 * [atMac]: its conversation is open at the Mac, which has settings of its own.
 */
fun modelLabel(
    settings: LaunchSettings,
    replying: String?,
    running: String?,
    atMac: Boolean,
    agent: String,
    catalog: List<AgentModel>,
): Pair<String, String?> {
    val said = ask(
        "label", "agent" to agent, "settings" to settings.json, "replying" to replying, "running" to running, "at_mac" to atMac,
        "catalog" to catalog.json,
    ) as JsonObject
    return said["name"].said() to said["effort"].saidIfAny()
}

/** The settings of a launch, or of a launched session, as a form has them. Changes make a copy. */
data class SettingsDraft(
    val agent: String,
    val model: Model = Model.Standard,
    /** The model typed in, for [Model.Other]. */
    val typed: String = "",
    val effort: String? = null,
    val mode: String? = null,
    /** The modes the Mac listed; null: not asked yet. */
    val listedModes: List<String>? = null,
    /** What a running session has now; null for a launch. */
    val current: LaunchSettings? = null,
    /** ...and what it runs with, chosen or not. */
    val runs: LaunchSettings = LaunchSettings(),
    /** What the agent runs with when nothing is chosen; null when the Mac hasn't said, or can't. */
    val defaults: LaunchSettings? = null,
    /** The Mac is still to say. */
    val awaitsDefaults: Boolean = false,
    /** A past conversation goes on, in what it last ran with ([runs], as far as it is known). */
    val continues: Boolean = false,
    val catalog: List<AgentModel> = emptyList(),
    /** The model was picked or typed in here. */
    private val edited: Boolean = false,
) {
    sealed interface Model {
        data object Standard : Model

        data class Named(val name: String) : Model

        data object Other : Model

        companion object {
            internal fun of(e: JsonElement?): Model = when (e.text) {
                null -> Named((e as JsonObject).str("named").orEmpty())
                "other" -> Other
                else -> Standard
            }
        }
    }

    private val Model.json: JsonElement
        get() = when (this) {
            Model.Standard -> JsonPrimitive("standard")
            is Model.Named -> jsonOf("named" to name)
            Model.Other -> JsonPrimitive("other")
        }

    companion object {
        fun of(
            agent: String,
            settings: LaunchSettings = LaunchSettings(),
            current: LaunchSettings? = null,
            catalog: List<AgentModel> = emptyList(),
            modes: List<String>? = null,
        ): SettingsDraft =
            SettingsDraft(agent, listedModes = modes, current = current, catalog = catalog).changed("begin", settings.json)

        /** As the core has it. */
        internal fun of(o: JsonObject) = SettingsDraft(
            o.str("agent").orEmpty(), Model.of(o["model"]), o.str("typed").orEmpty(), o.str("effort"), o.str("mode"),
            o["listed_modes"]?.takeIf { it !is JsonNull }?.let { _ -> o.strings("listed_modes") }, o.obj("current")?.let(LaunchSettings::of),
            LaunchSettings.of(o.obj("runs")), o.obj("defaults")?.let(LaunchSettings::of), o.isOn("awaits_defaults"), o.isOn("continues"),
            o.objects("catalog").map(AgentModel::of), o.isOn("edited"),
        )

        fun summary(settings: LaunchSettings, agent: String, catalog: List<AgentModel>): String =
            line(ask("summary", "settings" to settings.json, "agent" to agent, "catalog" to catalog.json))

        private fun line(parts: JsonElement?) = (parts as JsonArray).joinToString(" · ") { it.said() }
    }

    internal val json
        get() = jsonOf(
            "agent" to agent, "model" to model.json, "typed" to typed, "effort" to effort, "mode" to mode, "listed_modes" to listedModes,
            "current" to current?.json, "runs" to runs.json, "defaults" to defaults?.json, "awaits_defaults" to awaitsDefaults,
            "continues" to continues, "catalog" to catalog.json, "edited" to edited,
        )

    private fun changed(how: String, with: Any): SettingsDraft {
        val o = ask("changed", "draft" to json, "change" to jsonOf(how to with)) as JsonObject
        return copy(
            model = Model.of(o["model"]), typed = o.str("typed").orEmpty(), effort = o.str("effort"), mode = o.str("mode"),
            current = o.obj("current")?.let(LaunchSettings::of), edited = o.isOn("edited"),
        )
    }

    fun typing(text: String) = changed("type", text)

    /** Takes the catalog the Mac gave: a model the form began with is picked by its name then. */
    fun use(catalog: List<AgentModel>): SettingsDraft =
        if (catalog == this.catalog) this else copy(catalog = catalog).changed("use", catalog.json)

    /** Takes what [host] says the agent runs with in [path] when nothing is chosen. */
    fun use(host: HostConnection, path: String?): SettingsDraft =
        copy(defaults = host.defaults(agent, path), awaitsDefaults = host.awaitsDefaults(agent, path))

    /** The model picked: an effort it doesn't take goes back to the default. */
    fun pick(model: Model): SettingsDraft = changed("pick", model.json)

    /** The running session's settings changed meanwhile: what wasn't changed here follows. */
    fun follow(now: LaunchSettings, before: LaunchSettings): SettingsDraft =
        changed("follow", jsonOf("now" to now.json, "before" to before.json))

    /** What the pickers show of it, and what is sent. */
    val shown by lazy(LazyThreadSafetyMode.NONE) { Shown(SessionCore.ask("settings", jsonOf("shown" to json)) as JsonObject) }

    class Shown internal constructor(o: JsonObject) {
        /** What is chosen, else what runs then; the default only when that isn't known. */
        val model = Model.of(o["model"])
        val effort = o.str("effort")
        val mode = o.str("mode")

        /** Those the agent recommends, and the earlier ones it lists apart. */
        val models = o.objects("models").map(Pick::of)
        val older = o.objects("older").map(Pick::of)
        val efforts = o.objects("efforts").map(Pick::of)
        val modes = o.objects("modes").map(Pick::of)

        /** The Mac lists modes: without any there is no picker of them. */
        val hasModes get() = modes.any { it.id != null }

        /** Codex can't take the session back to its default model or effort, and the Mac doesn't say what they are. */
        val noWayBack = o.isOn("no_way_back")

        private val wrong = o["problem"]

        /** What is wrong with the model typed in. */
        val problem: String? get() = wrong.saidIfAny()

        /** What is sent; null while it can't be. */
        val settings = o.obj("settings")?.let(LaunchSettings::of)

        /** What of [settings] isn't the Mac's default. */
        val own = LaunchSettings.of(o.obj("own"))

        /** What isn't changed here, and is the session's to keep. */
        val kept = o.strings("kept").toSet()
        val changed = o.isOn("changed")

        private val parts = o["summary"]

        /** One line for the settings: "Default" when they are the agent's and the Mac doesn't say what those are. */
        val summary: String get() = line(parts)
    }
}
