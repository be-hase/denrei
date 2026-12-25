package dev.hsbrysk.denrei.model

import dev.hsbrysk.denrei.tr
import kotlinx.serialization.json.JsonObject

/** What a launched session runs with: each one left out is the agent's own default. */
data class LaunchSettings(val model: String? = null, val effort: String? = null, val mode: String? = null) {
    val isDefault get() = this == LaunchSettings()

    companion object {
        const val MODEL = "model"
        const val EFFORT = "effort"
        const val MODE = "mode"

        fun of(o: JsonObject?): LaunchSettings = LaunchSettings(o?.str(MODEL), o?.str(EFFORT), o?.str(MODE))

        private val modelName = Regex("[A-Za-z0-9._:\\[\\]][A-Za-z0-9.\\-_:\\[\\]]{0,63}")
        private val effortName = Regex("[a-z0-9_][a-z0-9\\-_]{0,31}")
        private val modeName = Regex("[A-Za-z]{1,32}")

        /** Whether [model] is a name the Mac takes. */
        fun validModel(model: String) = modelName.matches(model)

        fun validEffort(effort: String) = effortName.matches(effort)

        /** The levels offered for a model the catalog doesn't have. */
        fun efforts(agent: String): List<String> = if (agent == Agent.CLAUDE) {
            listOf("low", "medium", "high", "xhigh", "max")
        } else {
            listOf("minimal", "low", "medium", "high", "xhigh")
        }

        /** The modes offered when the Mac doesn't list them. */
        fun modes(agent: String): List<String> =
            if (agent == Agent.CLAUDE) listOf("manual", "acceptEdits", "plan", "auto", "dontAsk") else emptyList()

        /** The modes the agent takes, from an answer to `launch.models`. */
        fun permissionModes(data: JsonObject?, agent: String): List<String> {
            data?.list("permission_modes") ?: return modes(agent)
            return data.strings("permission_modes").filter { it != Modes.BYPASS && modeName.matches(it) }.distinct()
        }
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
    companion object {
        private fun of(o: JsonObject): AgentModel? {
            val model = o.str("model")?.takeIf(LaunchSettings::validModel) ?: return null
            val efforts = o.strings("efforts").filter(LaunchSettings::validEffort).distinct()
            return AgentModel(
                model, o.str("name")?.takeIf { it.isNotBlank() } ?: model,
                o.str("default_effort")?.takeIf { it in efforts }, efforts, o.isOn("default"), o.isOn("older"),
            )
        }

        fun list(data: JsonObject?): List<AgentModel> {
            val out = mutableListOf<AgentModel>()
            for (m in data?.objects("models").orEmpty().mapNotNull(::of)) {
                if (out.any { it.model == m.model }) continue
                out += if (m.isDefault && out.any { it.isDefault }) m.copy(isDefault = false) else m
            }
            return out
        }

        /**
         * The name of the model a reply came from: the agent may name it without what the
         * catalog's id has around it (`[1m]`, a cloud provider's prefix).
         */
        fun nameOfReplying(id: String, models: List<AgentModel>): String {
            fun bare(id: String) = id.substringBefore('[')
            val entry = models.find { it.model == id }
                ?: models.find { bare(it.model) == bare(id) }
                ?: models.find { bare(it.model).endsWith("." + bare(id)) }
            return entry?.name ?: claudeName(id) ?: id
        }

        private val claude = Regex("(?:^|\\.)claude-([a-z]+)-(\\d{1,2})(?:-(\\d{1,2}))?(?=$|[-@:\\[])")

        /** "Opus 5.6" for `claude-opus-5-6`, whatever surrounds it. */
        private fun claudeName(id: String): String? {
            val (family, major, minor) = claude.find(id)?.destructured ?: return null
            return family.replaceFirstChar(Char::uppercase) + " " + listOf(major, minor).filter { it.isNotEmpty() }.joinToString(".")
        }
    }
}

/** The permission modes the app offers, by agent: their names, and what each does in a line. */
object Modes {
    /** Never offered. */
    const val BYPASS = "bypassPermissions"

    /** Those the Mac listed; null: not asked yet. */
    fun offered(agent: String, listed: List<String>?): List<String> =
        (listed ?: LaunchSettings.modes(agent)).filter { it != BYPASS }.distinct()

    fun name(mode: String, agent: String): String = when {
        agent == Agent.CODEX && mode == "manual" -> tr("Ask for Approval")
        agent == Agent.CODEX && mode == "auto" -> tr("Auto-review")
        mode == "manual" -> tr("Ask")
        mode == "acceptEdits" -> tr("Accept Edits")
        mode == "auto" -> tr("Auto")
        mode == "plan" -> tr("Plan")
        mode == "dontAsk" -> tr("Don't Ask")
        else -> mode
    }

    /** Null is the agent's default, as set up on the Mac. */
    fun about(mode: String?, agent: String): String? = when {
        mode == null && agent == Agent.CLAUDE -> tr("As Claude Code is set up on the Mac.")
        mode == null && agent == Agent.CODEX -> tr("As Codex is set up on the Mac.")
        agent == Agent.CODEX && mode == "manual" ->
            tr("Always asks before editing files outside the project or using the internet.")
        agent == Agent.CODEX && mode == "auto" -> tr("Codex's reviewer on the Mac decides on approvals, not this device.")
        mode == "manual" -> tr("Asks before edits and most commands.")
        mode == "acceptEdits" -> tr("Edits and deletes files in the project without asking.")
        mode == "plan" -> tr("Looks into it before editing, and proposes a plan.")
        mode == "auto" -> tr("Runs what it judges low-risk and blocks the rest; it rarely asks.")
        mode == "dontAsk" -> tr("Never asks: whatever isn't allowed beforehand is refused.")
        else -> null
    }

    /** Codex can't take a running session back to its default, so there only while it is that. */
    fun defaultOffered(agent: String, current: String?, running: Boolean): Boolean =
        agent == Agent.CLAUDE || !running || current == null
}

fun effortName(effort: String): String = when (effort) {
    "none" -> tr("None")
    "minimal" -> tr("Minimal")
    "low" -> tr("Low")
    "medium" -> tr("Medium")
    "high" -> tr("High")
    "xhigh" -> tr("Extra High")
    "max" -> tr("Max")
    "ultra" -> tr("Ultra")
    "persistent" -> tr("Persistent")
    else -> effort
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
    val catalog: List<AgentModel> = emptyList(),
    /** The model was picked or typed in here. */
    private val edited: Boolean = false,
) {
    sealed interface Model {
        data object Standard : Model

        data class Named(val name: String) : Model

        data object Other : Model
    }

    companion object {
        fun of(
            agent: String,
            settings: LaunchSettings = LaunchSettings(),
            current: LaunchSettings? = null,
            catalog: List<AgentModel> = emptyList(),
            modes: List<String>? = null,
        ): SettingsDraft {
            val (model, typed) = picked(settings.model, catalog)
            return SettingsDraft(agent, model, typed, settings.effort, settings.mode, modes, current, catalog)
        }

        private fun picked(model: String?, catalog: List<AgentModel>): Pair<Model, String> = when {
            model == null -> Model.Standard to ""
            catalog.any { it.model == model } -> Model.Named(model) to ""
            else -> Model.Other to model
        }

        fun summary(settings: LaunchSettings, agent: String, catalog: List<AgentModel>): String {
            if (settings.isDefault) return tr("Default")
            return listOfNotNull(
                settings.model?.let { m -> catalog.find { it.model == m }?.name ?: m },
                settings.effort?.let(::effortName),
                settings.mode?.let { Modes.name(it, agent) },
            ).joinToString(" · ")
        }
    }

    private val typedModel get() = typed.trim()

    fun typing(text: String) = copy(typed = text, edited = true)

    /** Takes the catalog the Mac gave: a model the form began with is picked by its name then. */
    fun use(catalog: List<AgentModel>): SettingsDraft {
        if (catalog == this.catalog) return this
        val named = !edited && model == Model.Other && catalog.any { it.model == typedModel }
        return if (named) copy(catalog = catalog, model = Model.Named(typedModel), typed = "") else copy(catalog = catalog)
    }

    /** The model picked: an effort it doesn't take goes back to the default. */
    fun pick(model: Model): SettingsDraft {
        if (model == this.model) return this
        val next = copy(model = model, edited = true)
        val offered = next.offeredEfforts()
        if (effort == null || model == Model.Other || effort in offered) return next
        val fallback = if (agent == Agent.CODEX && model == Model.Standard) catalog.firstOrNull()?.defaultEffort else next.defaultEffort
        return next.copy(effort = if (effortDefaultOffered) null else fallback ?: offered.firstOrNull() ?: effort)
    }

    /** Codex can't take a running session back to its own default once one is set. */
    val modelDefaultOffered get() = agent != Agent.CODEX || current?.model == null
    val effortDefaultOffered get() = agent != Agent.CODEX || current?.effort == null
    val modeDefaultOffered get() = Modes.defaultOffered(agent, current?.mode, current != null)

    /** Those the agent recommends, or the earlier ones it lists apart. */
    fun models(older: Boolean): List<String> {
        val offered = catalog.filter { it.isOlder == older }.map { it.model }
        val picked = (model as? Model.Named)?.name
        return if (!older && picked != null && catalog.none { it.model == picked }) offered + picked else offered
    }

    private val entry: AgentModel?
        get() = when (model) {
            Model.Standard -> null
            is Model.Named -> catalog.find { it.model == model.name }
            Model.Other -> catalog.find { it.model == typedModel }
        }

    private fun offeredEfforts(): List<String> = when {
        model == Model.Standard && agent == Agent.CODEX && catalog.isNotEmpty() -> catalog.first().efforts
        else -> entry?.efforts ?: LaunchSettings.efforts(agent)
    }

    /** The levels offered, with one set that isn't among them. */
    val efforts: List<String> get() = offeredEfforts().let { if (effort == null || effort in it) it else it + effort }

    /** What the model picked runs with when none is chosen, as its catalog entry says. */
    val defaultEffort: String? get() = entry?.defaultEffort

    fun effortLabel(effort: String): String =
        if (effort == defaultEffort && !effortDefaultOffered) tr("%@ (model default)", effortName(effort)) else effortName(effort)

    fun modelName(model: String): String = catalog.find { it.model == model }?.name ?: model

    val modes: List<String>
        get() = Modes.offered(agent, listedModes).let { if (mode == null || mode in it) it else it + mode }

    /** What is wrong with the model typed in. */
    val modelProblem: String?
        get() = if (model == Model.Other && typedModel.isNotEmpty() && !LaunchSettings.validModel(typedModel)) {
            tr("A model name is up to 64 letters, digits and . - _ : [ ], and doesn't start with -.")
        } else {
            null
        }

    /** What is sent; null while it can't be. */
    val settings: LaunchSettings?
        get() {
            val name = when (model) {
                Model.Standard -> null
                is Model.Named -> model.name
                Model.Other -> typedModel.takeIf(LaunchSettings::validModel) ?: return null
            }
            if (name == null && !modelDefaultOffered || effort == null && !effortDefaultOffered) return null
            return LaunchSettings(name, effort, mode)
        }

    /** The running session's settings changed meanwhile: what wasn't changed here follows. */
    fun follow(now: LaunchSettings, before: LaunchSettings): SettingsDraft {
        if (settings == before) return of(agent, now, now, catalog, listedModes)
        val kept = kept
        val (model, typed) = if (LaunchSettings.MODEL in kept) picked(now.model, catalog) else model to typed
        return copy(
            current = now, mode = now.mode, model = model, typed = typed,
            effort = if (LaunchSettings.EFFORT in kept) now.effort else effort,
        )
    }

    /** What isn't changed here, and is the session's to keep. The mode always: it isn't shown. */
    val kept: Set<String>
        get() {
            val settings = settings
            if (settings == null || current == null || settings.model != current.model) return setOf(LaunchSettings.MODE)
            val effort = if (settings.effort == current.effort) setOf(LaunchSettings.EFFORT) else emptySet()
            return setOf(LaunchSettings.MODE, LaunchSettings.MODEL) + effort
        }

    val changed: Boolean get() = settings.let { it != null && it != current }

    val summary: String get() = summary(settings ?: current ?: LaunchSettings(), agent, catalog)
}
