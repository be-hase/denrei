package dev.hsbrysk.denrei

import dev.hsbrysk.denrei.model.AtMac
import dev.hsbrysk.denrei.model.CommandsState
import dev.hsbrysk.denrei.model.Delivery
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.Launch
import dev.hsbrysk.denrei.model.MacText
import dev.hsbrysk.denrei.model.PromptAttempt
import dev.hsbrysk.denrei.model.PromptCommand
import dev.hsbrysk.denrei.model.Section
import dev.hsbrysk.denrei.model.ServerMessage
import dev.hsbrysk.denrei.model.SessionModel
import dev.hsbrysk.denrei.model.SideChat
import dev.hsbrysk.denrei.model.SlashCommand
import dev.hsbrysk.denrei.model.TimelineEntry
import dev.hsbrysk.denrei.model.TimelineItem
import dev.hsbrysk.denrei.model.archived
import dev.hsbrysk.denrei.model.atMac
import dev.hsbrysk.denrei.model.atMacLabel
import dev.hsbrysk.denrei.model.commandAtMac
import dev.hsbrysk.denrei.model.disconnectMessage
import dev.hsbrysk.denrei.model.disconnectable
import dev.hsbrysk.denrei.model.elsewhere
import dev.hsbrysk.denrei.model.endAsks
import dev.hsbrysk.denrei.model.endMessage
import dev.hsbrysk.denrei.model.endable
import dev.hsbrysk.denrei.model.endedText
import dev.hsbrysk.denrei.model.fresh
import dev.hsbrysk.denrei.model.hasSettings
import dev.hsbrysk.denrei.model.int
import dev.hsbrysk.denrei.model.isOn
import dev.hsbrysk.denrei.model.list
import dev.hsbrysk.denrei.model.long
import dev.hsbrysk.denrei.model.obj
import dev.hsbrysk.denrei.model.openAtMac
import dev.hsbrysk.denrei.model.parseObject
import dev.hsbrysk.denrei.model.resumable
import dev.hsbrysk.denrei.model.settingsBlocked
import dev.hsbrysk.denrei.model.staysAtMac
import dev.hsbrysk.denrei.model.str
import dev.hsbrysk.denrei.model.strings
import dev.hsbrysk.denrei.model.text
import java.io.File
import kotlin.math.abs
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonArray
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

/**
 * The scenarios of `protocol/scenarios`: what a Mac says and what the user does, step by step, and
 * what the app has to show after each, as the iPhone's app does (`protocol/scenarios/README.md`).
 *
 * `DENREI_SCENARIOS` names another directory to run, and `DENREI_SCENARIOS_OUT` one to write what came
 * out to, in place of comparing it (`scripts/scenarios.py` sets both).
 */
class ScenarioTest {
    @Before
    fun prepare() {
        onMain()
        useStrings()
    }

    @Test
    fun `every scenario shows what it has to`() {
        val out = System.getenv("DENREI_SCENARIOS_OUT")?.let(::File)
        val scenarios = File(System.getProperty("denrei.scenarios")!!).listFiles().orEmpty()
            .filter { it.name.endsWith(".json") && !it.name.endsWith(".expected.json") }.sorted()
        assertTrue(scenarios.isNotEmpty())
        val wrong = scenarios.flatMap { file ->
            val name = file.name.removeSuffix(".json")
            val run = ScenarioRun(file.readText())
            val came = try {
                run.run()
            } catch (e: IllegalStateException) {
                throw AssertionError("$name: ${e.message}", e)
            }
            if (out != null) {
                out.resolve(file.name).writeText(JsonArray(came).toString())
                out.resolve("$name.ms").writeText((run.taken / 1e6).toString())
                return@flatMap emptyList()
            }
            val expected = Json.parseToJsonElement(file.resolveSibling("$name.expected.json").readText()).jsonArray.map { plain(it) as JsonObject }
            if (came.size != expected.size) return@flatMap listOf("$name: ${came.size} steps, not ${expected.size}")
            // The first step that differs: the rest follow from it.
            val at = came.indices.firstOrNull { came[it] != expected[it] } ?: return@flatMap emptyList()
            (came[at].keys + expected[at].keys).sorted().filter { came[at][it] != expected[at][it] }
                .map { "$name, step ${at + 1}, $it:\n  expected ${expected[at][it]}\n  got      ${came[at][it]}" }
        }
        assertEquals(wrong.joinToString("\n"), 0, wrong.size)
    }
}

/** Numbers as one kind, so that 1.0 is 1. */
private fun plain(e: JsonElement): JsonElement = when (e) {
    is JsonObject -> JsonObject(e.mapValues { plain(it.value) })
    is JsonArray -> JsonArray(e.map(::plain))
    is JsonPrimitive -> if (e.isString || e.content.toLongOrNull() != null) {
        e
    } else {
        e.content.toDoubleOrNull()?.takeIf { it % 1.0 == 0.0 && abs(it) < 9e18 }?.let { JsonPrimitive(it.toLong()) } ?: e
    }
}

/** One scenario, played on a Mac's connection that has no channel. */
class ScenarioRun(text: String, val host: HostConnection = host()) {
    private val scenario = parseObject(text) ?: error("not JSON")

    /** What is shown is read after every step, or after every so many of a long one. */
    private val every = scenario.int("every") ?: 1

    /** The ids made here have names in a scenario, `{{c1}}`: those a step gives, or numbers. */
    private val names = mutableMapOf<String, String>()
    private val attempts = sortedMapOf<String, Pair<String, PromptAttempt>>()

    /** The ids the scenario itself has: they stay as they are. */
    private val written = UUID.findAll(text).map { it.value }.toSet()
    private var shown = emptyMap<String, JsonElement>()

    /** Plays every step, with [then] after each. */
    fun play(then: (Int, JsonObject) -> Unit) = scenario.list("steps")!!.forEachIndexed { n, step ->
        val filled = filled(step) as JsonObject
        take(filled)
        then(n, filled)
    }

    /** How long the steps took, in nanoseconds, without reading what is shown. */
    var taken = 0L
        private set

    fun run(): List<JsonObject> {
        val steps = scenario.list("steps") ?: error("no steps")
        return steps.mapIndexedNotNull { n, step ->
            val began = System.nanoTime()
            take(filled(step) as JsonObject)
            taken += System.nanoTime() - began
            if ((n + 1) % every == 0 || n == steps.lastIndex) JsonObject(changes()) else null
        }
    }

    // Ids and times

    private fun name(real: String, name: String) {
        names.putIfAbsent(real, name)
    }

    /** An id as a scenario names it. */
    private fun said(id: String) = UUID.replace(id) {
        if (it.value in written) it.value else "{{${names.getOrPut(it.value) { "${names.size + 1}" }}}}"
    }

    /** The time of an event, or that it was just now, by this device's clock. */
    private fun time(at: Long): JsonElement =
        if (abs(at - System.currentTimeMillis()) < 600_000) JsonPrimitive("now") else JsonPrimitive(at)

    /** [value] with the names of ids, and `{{now}}`, filled in. */
    private fun filled(value: JsonElement): JsonElement = when {
        value is JsonObject -> JsonObject(value.mapValues { filled(it.value) })
        value is JsonArray -> JsonArray(value.map(::filled))
        value !is JsonPrimitive || !value.isString || "{{" !in value.content -> value
        value.content == "{{now}}" -> JsonPrimitive(System.currentTimeMillis())
        else -> JsonPrimitive(names.entries.fold(value.content) { s, (real, name) -> s.replace("{{$name}}", real) })
    }

    // Steps

    private fun take(o: JsonObject) {
        o["mac"]?.let { message ->
            // One given as text goes as it is written. One the app can't read is passed over, as on a channel.
            ServerMessage.of(message.text ?: message.toString())?.let(host::message)
            return
        }
        fun need(key: String) = o.str(key) ?: error("no $key in $o")
        fun session() = host.sessions[need("s")] ?: error("no session in $o")
        fun attempt() = attempts[need("as")]?.let { host.sessions.getValue(it.first) to it.second } ?: error("nothing sent as $o")
        when (val step = need("do")) {
            "write" -> session().draft = need("text")
            // Send was tapped, and the channel took it.
            "send" -> {
                val session = session()
                val command = o.str("command")?.let { PromptCommand(it, o.str("args").orEmpty()) }
                val sent = session.attempt(need("text"), o.strings("attachments"), command)
                name(sent.commandId, need("as"))
                attempts[need("as")] = session.id to sent
                session.handedOver(sent, o.str("draft") ?: sent.text)
            }
            "answered" -> attempt().let { (session, sent) -> session.settled(sent) }
            "refused" -> attempt().let { (session, sent) ->
                session.settled(sent)
                session.refused(sent)
            }
            "lost" -> attempt().let { (session, sent) -> session.unanswered(sent, o.str("draft").orEmpty()) }
            "cancel" -> session().cancelBegan(need("id"))
            "cancel_answered" -> session().cancelAnswered(need("id"))
            "send_again" -> session().let { session ->
                session.items.findLast { it.commandId == need("id") }?.let(session::requestResend)
                session.resendRequest?.let(session::resending)
            }
            "conversation_title" -> session().conversationTitle = o.str("text")
            "command" -> name(session().sending(need("name"), o.str("args").orEmpty()), need("as"))
            "command_runs" -> session().runningNotice(need("name"), need("id"))
            "command_taken" -> session().commandTaken(need("id"))
            "command_failed" -> session().commandFailed(need("id"), o.isOn("on"))
            "commands" -> session().commandsLoaded(SlashCommand.list(o.obj("data")), o.isOn("on"))
            "commands_failed" -> session().commandsFailed(need("why"))
            "settings_answered" -> session().settingsAnswered(MacText.of(o, "text"))
            "side_shown" -> session().side.shown = o.isOn("on")
            "side_unread" -> session().side.openUnread()
            "side_write" -> session().side.draft = need("text")
            "side_add" -> session().side.addToDraft(need("text"))
            "side_ask" -> session().side.begin(need("text")).let {
                name(it.id, need("as"))
                name(it.side, need("as") + ".side")
            }
            "side_failed" -> session().side.failed(need("id"), need("why"))
            "side_remove" -> session().side.remove(need("id"))
            "side_clear" -> session().side.clear()
            "side_cleared" -> session().side.forget(need("side"))
            "side_not_cleared" -> session().side.notCleared(need("side"))
            // The answer to a launch of this device's.
            "launch_taken" ->
                host.launching.accepted(Launch(need("launch"), need("agent"), need("path"), state = Launch.STARTING), o.isOn("on"))
            "failure_seen" -> host.launching.sawFailure(need("launch"))
            "dismiss" -> host.launching.dismiss(o.long("notice") ?: error("no notice in $o"))
            else -> error("unknown step $step")
        }
    }

    // What is shown

    /** What changed since the last time. Of a list, only what follows the part that stayed. */
    private fun changes(): Map<String, JsonElement> {
        val now = seen()
        val out = (shown.keys + now.keys).filter { shown[it] != now[it] }.associateWith { key ->
            val was = shown[key]
            val list = now[key]
            if (was is JsonArray && list is JsonArray) {
                val same = was.zip(list).takeWhile { (a, b) -> a == b }.size
                JsonObject(mapOf("keep" to JsonPrimitive(same), "then" to JsonArray(list.drop(same))))
            } else {
                list ?: JsonNull
            }
        }
        shown = now
        return out
    }

    private fun seen(): Map<String, JsonElement> {
        val out = mutableMapOf<String, JsonElement>("mac" to JsonPrimitive(host.name))
        for (section in Section.entries) {
            texts(host.sessions(section).map { it.id })?.let { out["list." + section.name.lowercase()] = it }
        }
        for (launch in host.launches.values) {
            out["launch " + launch.id] = of(
                "agent" to launch.agent, "path" to launch.path, "worktree" to launch.worktree,
                "device" to launch.device.ifEmpty { null }, "state" to launch.state, "session" to launch.session, "why" to launch.reason?.userText, "hint" to launch.attachHint,
                "failure_unseen" to (launch.id in host.launching.unseen), "stop_failed" to (launch.id in host.stopFailures),
            )
        }
        items(host.launching.notices.map { of("id" to it.id, "level" to it.level, "text" to it.text, "launch" to it.launch) })
            ?.let { out["notices"] = it }
        for ((id, session) in host.sessions.toSortedMap()) session(session).forEach { (key, value) -> out["$id $key"] = value }
        return out
    }

    private fun session(m: SessionModel): JsonObject {
        // In this order, which names the ids made here.
        return of(
            "title" to m.title,
            "directory" to m.directory,
            "worktree" to SessionModel.worktreeName(m.summary.cwd),
            "status" to m.summary.status,
            "turn" to m.summary.turn,
            "rc" to m.summary.rc,
            "activity" to m.activity?.text,
            "activity_spoken" to m.activity?.spoken,
            "activity_since" to m.activitySince?.let(::time),
            "turn_runs" to m.turnRuns,
            "turn_stopped" to m.turnStopped,
            "tool_shown_last" to m.toolShownLast,
            "stoppable" to m.stoppable,
            "stops_at_mac" to m.stopsAtMac,
            "stop_gen" to if (m.stoppable) parseObject(m.stop.message("", "", 0))?.long("gen") else null,
            "catching_up" to m.catchingUp,
            "approval" to m.approval?.let { a ->
                // Of a key given twice, it is up to the parser which value stays.
                of(
                    "n" to a.n, "tool" to a.tool, "summary" to a.summary, "input" to a.input.takeIf { a.exact }, "command" to a.command, "cwd" to a.cwd,
                    "options" to JsonArray(a.options.map(::JsonPrimitive)), "digest" to a.digest, "displayable" to a.displayable,
                    "rules" to a.sessionRules, "rules_partial" to a.sessionRulesPartial, "diff" to a.diff,
                    "diff_partial" to a.diffPartial, "exact" to a.exact, "answerable" to m.canAnswer(a),
                )
            },
            "draft" to m.draft.ifEmpty { null },
            "pending" to items(
                m.pending.map { p ->
                    of(
                        "id" to said(p.commandId), "text" to p.text, "images" to count(p.images), "delivery" to p.delivery.text,
                        "command" to command(p.command), "failures" to count(p.failures), "partial" to p.partial,
                        "queued" to (p.delivery is Delivery.Queued), "cancelling" to (p.commandId in m.cancelling),
                    )
                },
            ),
            "cancels" to m.cancelsPrompts,
            "unanswered" to texts(m.unanswered.map { said(it.commandId) }),
            "dropped" to texts(attempts.filter { m.wasDropped(it.value.second.commandId) }.keys.toList()),
            "reply_live" to m.latestReply?.first,
            "last_reply" to m.lastReply,
            "last_line" to m.lastLine,
            "seq" to m.lastSeq,
            "last_activity" to m.lastActivity.takeIf { it != 0L }?.let(::time),
            "images" to texts(m.imageIds),
            "unbegun" to m.unbegun,
            "palette" to texts(m.paletteCommands.map { it.name + " " + it.run.text }),
            "palette_state" to when (val state = m.commandsState) {
                CommandsState.NotLoaded -> null
                CommandsState.Loading -> "loading"
                CommandsState.Loaded -> "loaded"
                CommandsState.Unsupported -> "unsupported"
                is CommandsState.Failed -> "failed: " + state.why
            },
            // What a device may do with it, and what it is told of that.
            "at_mac" to m.atMac?.let<AtMac, String>(::atMacLabel),
            "open_at_mac" to m.openAtMac,
            "elsewhere" to m.elsewhere?.let<AtMac, String>(::atMacLabel),
            "archived" to m.archived,
            "endable" to m.endable(host),
            "disconnectable" to m.disconnectable,
            "resumable" to m.resumable(host),
            "stays_at_mac" to m.staysAtMac(host),
            "end_asks" to m.endAsks(host),
            "end_says" to if (m.endable(host)) m.endMessage(host) else null,
            "disconnect_says" to if (m.disconnectable) m.disconnectMessage(host) else null,
            "ended_says" to if (m.summary.closed || !m.summary.rc) m.endedText(host) else null,
            "settings_blocked" to if (m.hasSettings) m.settingsBlocked(host) else null,
            "has_settings" to m.hasSettings,
            "command_at_mac" to m.commandAtMac(host),
            "fresh" to m.fresh(host).let { (path, worktree) -> path + if (worktree) " worktree" else "" },
            "side" to items(m.side.exchanges.map(::exchange)),
            "side_offered" to m.side.offered,
            "side_unread" to m.side.unread,
            "side_draft" to m.side.draft.ifEmpty { null },
            "side_clearing" to m.side.clearing?.let(::said),
            "rows" to items(m.items.map { row(it, m) }),
            "layout" to texts(TimelineEntry.layout(m.items, m.turnRuns).map(::entry)),
        )
    }

    private fun exchange(e: SideChat.Exchange): JsonObject {
        val (state, text) = when (val s = e.state) {
            SideChat.State.Sending -> "sending" to null
            is SideChat.State.Asking -> "asking" to s.text
            is SideChat.State.Answered -> "answered" to s.markdown
            is SideChat.State.Failed -> "failed" to s.why
            SideChat.State.Stopped -> "stopped" to null
        }
        return of("id" to said(e.id), "side" to said(e.side), "question" to e.question, "state" to state, "text" to text)
    }

    private fun row(item: TimelineItem, m: SessionModel): JsonObject {
        val of = when (val kind = item.kind) {
            is TimelineItem.User -> of(
                "user" to kind.text, "device" to kind.fromDevice, "attachments" to texts(kind.attachments.map { it.id }),
                "command" to command(item.command), "delivery" to m.delivery(item)?.text,
                "failure" to m.failure(item)?.let {
                    of(
                        "why" to it.reason, "count" to count(it.count), "images" to count(it.images), "partial" to it.partial,
                        "resendable" to it.resendable,
                    )
                },
            )
            is TimelineItem.Assistant -> of(
                "assistant" to kind.markdown, "final" to kind.final,
                "files" to item.files?.let { f -> JsonArray(listOf(JsonPrimitive(f.seq)) + f.files.map { JsonPrimitive("${it.path} ${if (it.page) "page" else "image"} ${it.bytes}") }) },
            )
            is TimelineItem.Tool -> of(
                "tool" to kind.name, "about" to kind.about(m.summary.cwd), "input" to kind.input.takeIf { it !is JsonNull },
                "diff" to kind.diff?.let { MacText.diff(it, kind.diffDetail) },
                "state" to when {
                    kind.denied -> "denied"
                    kind.untold -> "untold"
                    kind.ok == null -> "running"
                    else -> if (kind.ok == true) "ok" else "failed"
                },
                "excerpt" to kind.excerpt, "image" to kind.image?.id,
            )
            is TimelineItem.Notice -> of(
                "notice" to kind.text, "level" to kind.level,
                "card" to m.nextStep(item)?.let { of("title" to it.title, "next" to it.next, "hint" to it.hint) },
            )
            is TimelineItem.Output ->
                of("output" to kind.name, "text" to kind.text, "title" to kind.title, "format" to kind.format)
        }
        return JsonObject(of("id" to said(item.id), "at" to time(item.at)) + of)
    }

    private fun entry(entry: TimelineEntry): String {
        fun ids(items: List<TimelineItem>) = items.joinToString(",") { said(it.id) }
        return when (entry) {
            is TimelineEntry.Item -> "row " + said(entry.item.id)
            is TimelineEntry.Notice -> "notice ${said(entry.item.id)} x${entry.times}"
            is TimelineEntry.Tools -> "tools " + ids(entry.items)
            is TimelineEntry.Folded -> with(entry.fold) {
                "fold ${said(id)}: ${ids(items)}, $tools tools, $files files +$added -$removed, $failed failed, $denied denied"
            }
        }
    }

    // What is absent, off or empty isn't said.
    private fun of(vararg fields: Pair<String, Any?>) = JsonObject(
        fields.mapNotNull { (key, value) ->
            when (value) {
                null, false -> null
                is JsonElement -> key to plain(value)
                is Boolean -> key to JsonPrimitive(value)
                is Number -> key to JsonPrimitive(value)
                else -> key to JsonPrimitive(value.toString())
            }
        }.toMap(),
    )

    private fun count(n: Int) = n.takeIf { it != 0 }

    private fun items(list: List<JsonElement>) = list.takeIf { it.isNotEmpty() }?.let(::JsonArray)

    private fun texts(list: List<String>) = items(list.map(::JsonPrimitive))

    private fun command(c: PromptCommand?) = c?.let { if (it.args.isEmpty()) it.name else it.name + " " + it.args }

    private companion object {
        val UUID = Regex("[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")
    }
}
