package dev.hsbrysk.denrei.model

import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject

// Slash commands, as the core has them (`daemon/crates/denrei-app/src/commands.rs`).

/** A slash command named in an instruction. */
data class PromptCommand(val name: String, val args: String = "") {
    val json get() = jsonOf("name" to name, "args" to args)

    companion object {
        fun of(o: JsonObject?): PromptCommand? = o?.some("name")?.let { PromptCommand(it, o.str("args").orEmpty()) }
    }
}

/** A command a session offers. */
data class SlashCommand(
    val name: String,
    /** ...with `/`, or the `$` of a Codex skill. */
    val written: String,
    private val tagged: JsonElement?,
    private val described: JsonElement?,
    val run: Run,
    /** The app runs it itself. */
    val isLocal: Boolean,
    /** Choosing it writes it into the field, for its arguments, rather than running it. */
    val takesArguments: Boolean,
    /** The app or the Mac's denrei runs it at once: it doesn't wait for the turn. */
    val runsNow: Boolean,
) {
    /** Where it comes from, in a word. */
    val tag: String? get() = tagged.saidIfAny()

    /** What its row says under the name. */
    val about: String get() = described.said()

    enum class Run {
        /** Sent to the agent as an instruction. */
        AGENT,

        /** Run by the Mac's denrei. */
        DAEMON,

        /** Changes the session's settings. */
        SETTINGS,

        /** Ends the session and launches a new one in its place. */
        NEW_SESSION,

        /** Shown but not offered. */
        NONE,
    }

    companion object {
        fun of(o: JsonObject) = SlashCommand(
            o.str("name").orEmpty(), o.str("written").orEmpty(), o["tag"], o["about"],
            Run.valueOf(o.str("run")!!.uppercase()), o.isOn("app"), o.isOn("waits"), o.isOn("now"),
        )
    }
}

/** What the composer's text says of commands, while it begins as one does. */
data class TypedCommand(
    /** The name being typed, while the text is a command's name and nothing else: the palette is open. */
    val query: String?,
    /** ...and those that match it. */
    val sections: List<Section>,
    /** The command it names, and what follows that. */
    val command: SlashCommand?,
    val args: String,
    private val takes: JsonElement?,
) {
    /** What the command takes, while nothing is written after it. */
    val hint: String? get() = takes.saidIfAny()

    data class Section(private val titled: JsonElement?, val commands: List<SlashCommand>) {
        val title: String get() = titled.said()
    }

    companion object {
        /** The core names the commands by their places among those [offered]. */
        fun of(o: JsonObject, offered: List<SlashCommand>) = TypedCommand(
            o.str("query"),
            (o["sections"] as JsonArray).map { section ->
                val (title, commands) = section as JsonArray
                Section(title, (commands as JsonArray).map { offered[it.number!!.toInt()] })
            },
            o.int("command")?.let(offered::get), o.str("args").orEmpty(), o["hint"],
        )
    }
}

/** What the composer's text is sent as. */
data class Instruction(val text: String, val command: PromptCommand?) {
    companion object {
        fun of(o: JsonObject) = Instruction(o.str("text").orEmpty(), PromptCommand.of(o.obj("command")))
    }
}
