package dev.hsbrysk.denrei.model

import dev.hsbrysk.denrei.tr
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject

/** A slash command named in an instruction. */
data class PromptCommand(val name: String, val args: String = "") {
    /** What a session of [agent] gets for it. */
    fun text(agent: String): String = listOf((if (agent == Agent.CODEX) "$" else "/") + name, args.trim())
        .filter { it.isNotEmpty() }.joinToString(" ")

    val json get() = jsonOf("name" to name, "args" to args)

    companion object {
        fun of(o: JsonObject?): PromptCommand? = o?.some("name")?.let { PromptCommand(it, o.str("args").orEmpty()) }
    }
}

/** A command a session offers. */
data class SlashCommand(
    val name: String,
    val description: String = "",
    val hint: String? = null,
    /** `builtin`, `custom` or `skill`. */
    val kind: String = "builtin",
    val source: String? = null,
    val run: Run = Run.AGENT,
    /** Why it doesn't run. */
    val why: String? = null,
) {
    enum class Run(val text: String) {
        /** Sent to the agent as an instruction. */
        AGENT("agent"),

        /** Run by the Mac's denrei. */
        DAEMON("daemon"),

        /** Changes the session's settings. */
        SETTINGS("settings"),

        /** Ends the session and launches a new one in its place. */
        NEW_SESSION("new_session"),

        /** Shown but not offered. */
        NONE("none"),
    }

    /** The app runs it itself. */
    val isLocal get() = source == APP

    /** Choosing it writes it into the field, for its arguments, rather than running it. */
    val takesArguments get() = run == Run.AGENT || run == Run.DAEMON && name == "btw" && !isLocal

    /** The app or the Mac's denrei runs it at once: it doesn't wait for the turn. */
    val runsNow get() = run == Run.DAEMON || run == Run.SETTINGS || run == Run.NEW_SESSION

    fun written(agent: String): String = (if (agent == Agent.CODEX && kind != "builtin") "$" else "/") + name

    /** Where it comes from, in a word. */
    val tag: String?
        get() = when {
            kind == "builtin" || source == null -> null
            source.startsWith("plugin:") -> source.removePrefix("plugin:")
            else -> when (source) {
                "project" -> tr("Project")
                "user" -> tr("User")
                "synced" -> tr("Synced")
                "repo" -> tr("Repository")
                "system" -> tr("System")
                "admin" -> tr("Admin")
                else -> source
            }
        }

    /** What its row says under the name. [inPlace]: Claude Code takes a new mode without a restart. */
    fun about(agent: String, inPlace: Boolean): String = when (run) {
        Run.NONE -> when (why) {
            "launched_only" -> tr("Only in sessions started from the app")
            "user_only" -> tr("Can be run only at the Mac")
            else -> tr("Can't be run from here")
        }
        Run.SETTINGS -> when {
            name != "plan" -> tr("Opens the session's settings")
            agent == Agent.CODEX -> tr("Switch to Plan mode from the next turn")
            inPlace -> tr("Switch to Plan mode")
            else -> tr("Switch to Plan mode; Claude Code restarts")
        }
        Run.NEW_SESSION -> tr("Ends this session and starts a new one here")
        else -> description
    }

    companion object {
        private const val APP = "app"

        private fun of(o: JsonObject): SlashCommand? = SlashCommand(
            o.some("name") ?: return null, o.str("description").orEmpty(), o.str("hint"), o.str("kind") ?: "custom",
            o.str("source"), Run.entries.find { it.text == o.str("run") } ?: Run.NONE, o.str("why"),
        )

        fun list(data: JsonObject?): List<SlashCommand> =
            data?.objects("commands").orEmpty().mapNotNull(::of).distinctBy { it.name }

        /** Those a Mac too old to list them runs. */
        fun fallback(launched: Boolean): List<SlashCommand> =
            if (launched) listOf(SlashCommand("model", run = Run.SETTINGS)) else emptyList()

        private fun own(side: Boolean): List<SlashCommand> {
            fun app(name: String, about: String, hint: String? = null) =
                SlashCommand(name, about, hint, source = APP, run = Run.DAEMON)
            return listOfNotNull(
                if (side) app("btw", tr("Ask beside the conversation, in Side Chat"), tr("[question]")) else null,
                app("copy", tr("Copy the last reply")),
                app("export", tr("Share the conversation as Markdown")),
                app("rename", tr("Rename this session"), tr("[name]")),
            )
        }

        /** The session's commands with the app's own, which stand in for any of the same name. */
        fun merged(listed: List<SlashCommand>, side: Boolean): List<SlashCommand> {
            val own = own(side)
            return listed.filter { c -> own.none { it.name == c.name } } + own
        }
    }
}

/** The `/` palette: what is being typed, and the commands that match it. */
object SlashPalette {
    private fun begins(text: String, agent: String) =
        text.startsWith("/") || agent == Agent.CODEX && text.startsWith("$")

    /** The name being typed, while the draft is a command's name and nothing else. */
    fun query(draft: String, agent: String): String? =
        if (begins(draft, agent) && draft.none { it.isWhitespace() }) draft.drop(1) else null

    /** The commands that match, by section with its title: names that start with it come first. */
    fun sections(commands: List<SlashCommand>, query: String, agent: String): List<Pair<String, List<SlashCommand>>> {
        val q = query.lowercase()
        val (first, rest) = commands.partition { it.name.lowercase().startsWith(q) }
        val by = (first + rest.filter { q in it.name.lowercase() }).groupBy {
            when {
                it.kind == "builtin" -> 2
                it.kind == "skill" || agent == Agent.CODEX -> 1
                else -> 0
            }
        }
        val titles = listOf(tr("Commands"), tr("Skills"), tr("Built-in"))
        return titles.indices.mapNotNull { i -> by[i]?.let { titles[i] to it } }
    }

    /** The command the draft names at its start, and what follows it. */
    fun named(draft: String, commands: List<SlashCommand>, agent: String): Pair<SlashCommand, String>? {
        val text = draft.trim()
        if (!begins(text, agent)) return null
        val name = text.drop(1).takeWhile { !it.isWhitespace() }
        val command = commands.find { it.name == name } ?: return null
        return command to text.drop(1 + name.length).trim()
    }
}

/** What Allow for this session grants, for showing: one line for each rule Claude suggests. */
object SessionRules {
    private const val MASKED = "[REDACTED]"

    fun lines(rules: JsonElement?): List<String> =
        (rules as? JsonArray).orEmpty().flatMap { grants(it) ?: listOf(it.compactJson) }

    /** Whether every rule is read exactly: Allow for this session isn't offered otherwise. */
    fun allKnown(rules: JsonElement?): Boolean = when (rules) {
        null, JsonNull -> true
        is JsonArray -> rules.all { grants(it) != null }
        else -> false
    }

    /** What one does; null if it isn't known exactly: it must not be granted unseen. */
    private fun grants(e: JsonElement): List<String>? {
        val o = e as? JsonObject ?: return null
        if (o.containsText(MASKED)) return null
        val behavior = o.str("behavior")?.takeIf { it in setOf("allow", "deny", "ask") }
        return when (o.str("type")) {
            "addRules" -> rules(o)?.let { rules ->
                when (behavior) {
                    "allow" -> rules
                    "deny" -> rules.map { tr("Deny: %@", it) }
                    "ask" -> rules.map { tr("Ask: %@", it) }
                    else -> null
                }
            }
            "replaceRules" -> rules(o)?.let { rules ->
                when {
                    behavior == null -> null
                    rules.isEmpty() -> listOf(tr("Removes every %@ rule", name(behavior)))
                    else -> listOf(tr("Replaces every %@ rule with: %@", name(behavior), rules.joinToString(", ")))
                }
            }
            "removeRules" -> rules(o)?.let { rules ->
                behavior?.let { b -> rules.map { tr("Removes the %@ rule %@", name(b), it) } }
            }
            "addDirectories" -> directories(o)?.map { tr("Access to %@", it) }
            "removeDirectories" -> directories(o)?.map { tr("Removes the added directory %@", it) }
            "setMode" -> o.str("mode")
                ?.takeIf { it in setOf("default", "acceptEdits", "plan", "bypassPermissions", "dontAsk") }
                ?.let { listOf(tr("Mode: %@", it)) }
            else -> null
        }
    }

    private fun name(behavior: String) = when (behavior) {
        "allow" -> tr("allow")
        "deny" -> tr("deny")
        else -> tr("ask")
    }

    private fun rules(o: JsonObject): List<String>? = o.list("rules")?.map { e ->
        val rule = e as? JsonObject ?: return null
        val tool = rule.some("toolName") ?: return null
        if ("ruleContent" !in rule) tool else "$tool(${rule.str("ruleContent") ?: return null})"
    }

    private fun directories(o: JsonObject): List<String>? = o.list("directories")?.map { it.text ?: return null }
}
