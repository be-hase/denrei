package dev.hsbrysk.denrei

import dev.hsbrysk.denrei.model.AtMac
import dev.hsbrysk.denrei.model.BackgroundTasks
import dev.hsbrysk.denrei.model.CommandsState
import dev.hsbrysk.denrei.model.Composing
import dev.hsbrysk.denrei.model.Core
import dev.hsbrysk.denrei.model.Delivery
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.Launch
import dev.hsbrysk.denrei.model.LaunchCandidate
import dev.hsbrysk.denrei.model.LaunchForm
import dev.hsbrysk.denrei.model.LaunchRefusal
import dev.hsbrysk.denrei.model.LaunchRequest
import dev.hsbrysk.denrei.model.LaunchSettings
import dev.hsbrysk.denrei.model.MacText
import dev.hsbrysk.denrei.model.Op
import dev.hsbrysk.denrei.model.Pick
import dev.hsbrysk.denrei.model.Preferences
import dev.hsbrysk.denrei.model.PromptAttempt
import dev.hsbrysk.denrei.model.PromptCommand
import dev.hsbrysk.denrei.model.Section
import dev.hsbrysk.denrei.model.ServerMessage
import dev.hsbrysk.denrei.model.SessionModel
import dev.hsbrysk.denrei.model.SessionTask
import dev.hsbrysk.denrei.model.SettingsDraft
import dev.hsbrysk.denrei.model.SideChat
import dev.hsbrysk.denrei.model.SlashCommand
import dev.hsbrysk.denrei.model.TakeOver
import dev.hsbrysk.denrei.model.TimelineEntry
import dev.hsbrysk.denrei.model.TimelineItem
import dev.hsbrysk.denrei.model.Trouble
import dev.hsbrysk.denrei.model.atMac
import dev.hsbrysk.denrei.model.atMacLabel
import dev.hsbrysk.denrei.model.elsewhere
import dev.hsbrysk.denrei.model.endMessage
import dev.hsbrysk.denrei.model.fileName
import dev.hsbrysk.denrei.model.int
import dev.hsbrysk.denrei.model.isOn
import dev.hsbrysk.denrei.model.list
import dev.hsbrysk.denrei.model.long
import dev.hsbrysk.denrei.model.main
import dev.hsbrysk.denrei.model.modelLabel
import dev.hsbrysk.denrei.model.obj
import dev.hsbrysk.denrei.model.parseObject
import dev.hsbrysk.denrei.model.ResumeForm
import dev.hsbrysk.denrei.model.said
import dev.hsbrysk.denrei.model.saidIfAny
import dev.hsbrysk.denrei.model.sameText
import dev.hsbrysk.denrei.model.str
import dev.hsbrysk.denrei.model.strings
import dev.hsbrysk.denrei.model.text
import dev.hsbrysk.denrei.model.userText
import dev.hsbrysk.denrei.model.words
import java.io.File
import java.util.Locale
import kotlin.math.abs
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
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
        val scenarios = scenarios()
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

    @Test
    fun `what is shown follows the language of the app`() {
        // Not on random ones, which are only played to compare what came out.
        assumeTrue(System.getenv("DENREI_SCENARIOS_OUT") == null)
        val wrong = scenarios().flatMap { file ->
            val text = file.readText()
            Strings.use(Locale.JAPANESE)
            val japanese = ScenarioRun(text).run()
            Strings.use(Locale.ENGLISH)
            val changed = ScenarioRun(text).run(reading = Locale.JAPANESE)
            japanese.indices.flatMap { at ->
                japanese[at].keys.union(changed[at].keys).filter { japanese[at][it] != changed[at][it] }
                    .map { "${file.name}, step ${at + 1}, $it:\n  expected ${japanese[at][it]}\n  got      ${changed[at][it]}" }
            }
        }
        assertEquals(wrong.joinToString("\n"), 0, wrong.size)
    }

    private fun scenarios() = File(System.getProperty("denrei.scenarios")!!).listFiles().orEmpty()
        .filter { it.name.endsWith(".json") && !it.name.endsWith(".expected.json") }.sorted()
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
class ScenarioRun(text: String, given: HostConnection? = null) {
    val host = given ?: host(
        core = object : Core {
            override fun call(what: String, vararg fields: Pair<String, Any?>): JsonElement {
                val o = fields.toMap()
                if (what == "send") goes(o.getValue("json") as String, o.getValue("id") as String)
                return JsonNull
            }
        },
    )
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

    /** What was sent, in order, as the Mac gets it: its `id`s are `{{q1}}`, `{{q2}}` and so on. */
    private val sent = mutableListOf<JsonElement>()

    /** The ids of what was sent, but for those a step answered as `{{unanswered}}`. */
    private val unanswered = mutableListOf<String>()

    /** What came of what the app asked, by the name its step gave it. */
    private val answers = mutableMapOf<String, JsonElement>()

    /** ...and the texts of those that say something, which are read when they are shown. */
    private val told = mutableMapOf<String, () -> JsonElement>()
    private val tasks = mutableMapOf<String, BackgroundTasks>()

    /** New Session, while it is open, and the launch it closed with. */
    private var form: LaunchForm? = null
    private var opened: String? = null
    private var resume: ResumeForm? = null

    /** The composer of the session on screen, and the slash commands it had the app run. */
    private var composer: Composer? = null
    private val performed = mutableListOf<String>()

    /** What is said is taken as on screen, with the app in front or not. */
    private class Composer(host: HostConnection, session: SessionModel) : Composing(host, session) {
        fun said(text: String, send: Boolean, front: Boolean) = dictated(text, send, front)
    }

    private val preferences = Preferences(KeptInMemory())

    /** The settings of a session, or of its resumption, while they are open. */
    private var settings: Pair<SessionModel, SettingsDraft>? = null

    private fun goes(json: String, id: String) {
        val o = parseObject(json)!!
        val n = "q${sent.size + 1}"
        name(o.str("id")!!, n)
        unanswered += o.str("id")!!
        name(o.str("command_id")!!, "$n.command")
        sent += said(JsonObject(o - "id" + ("sent_at" to time(o.long("sent_at")!!)))) as JsonObject
        // The channel took it.
        host.event("sent", """{"id":"$id"}""")
    }

    /** [value] with ids as a scenario names them. */
    private fun said(value: JsonElement): JsonElement = when {
        value is JsonObject -> JsonObject(value.mapValues { said(it.value) })
        value is JsonArray -> JsonArray(value.map(::said))
        value is JsonPrimitive && value.isString -> JsonPrimitive(said(value.content))
        else -> value
    }

    /** Runs [ask], and keeps what came of it as [name]. [kind]: the launch command it is, for why it failed. */
    private fun ask(name: String, kind: LaunchRefusal.Kind? = null, ask: suspend () -> JsonElement?) {
        main.launch(start = CoroutineStart.UNDISPATCHED) {
            told -= name
            answers[name] = try {
                ask() ?: JsonPrimitive("done")
            } catch (e: Trouble) {
                val why = if (kind != null) LaunchRefusal.words(e, kind) else e.words()
                told[name] = { of("failed" to why.said()) }
                JsonNull
            }
        }
    }

    /** How long the steps took, in nanoseconds, without reading what is shown. */
    var taken = 0L
        private set

    /** With [reading], the app's language changes to that whenever what is shown is read, and back after it. */
    fun run(reading: Locale? = null): List<JsonObject> {
        val steps = scenario.list("steps") ?: error("no steps")
        return steps.mapIndexedNotNull { n, step ->
            val began = System.nanoTime()
            take(filled(step) as JsonObject)
            taken += System.nanoTime() - began
            if ((n + 1) % every != 0 && n != steps.lastIndex) return@mapIndexedNotNull null
            if (reading == null) return@mapIndexedNotNull JsonObject(changes())
            // Read before it changes, too: what was made for one language isn't kept for the other.
            seen()
            val before = Strings.locale
            Strings.use(reading)
            JsonObject(changes()).also { Strings.use(before) }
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
        value.content == "{{unanswered}}" -> JsonPrimitive(unanswered.removeLastOrNull() ?: "none")
        value.content == "{{now}}" -> JsonPrimitive(System.currentTimeMillis())
        else -> JsonPrimitive(names.entries.fold(value.content) { s, (real, name) -> s.replace("{{$name}}", real) })
    }

    // Steps

    private fun take(o: JsonObject) {
        does(o)
        // The Mac took what New Session sent: the sheet closes.
        form?.launched?.let {
            opened = it
            form = null
        }
        // Its screen loads its list as it opens, and whenever that is to be another.
        while (true) {
            val form = form ?: break
            if (listing == form to form.generation) break
            listing = form to form.generation
            if (form.candidates.isNotEmpty() || form.loading) break
            loads = main.launch(start = CoroutineStart.UNDISPATCHED) { form.load(false) }
        }
        // The sheet of a session's settings takes what changes meanwhile.
        settings = settings?.let { (session, was) ->
            var draft = was.use(host.models[was.agent] ?: was.catalog).copy(listedModes = host.modes[was.agent] ?: was.listedModes)
                .use(host, session.summary.cwd)
            draft.current?.let { current ->
                val now = session.summary.settings
                if (now != current) draft = draft.follow(now, current)
                draft = draft.copy(runs = session.runs)
            }
            session to draft
        }
    }

    /** The list New Session's screen last loaded. */
    private var listing: Pair<LaunchForm, Long>? = null
    private var loads: Job? = null

    private fun does(o: JsonObject) {
        o["mac"]?.let { message ->
            // One given as text goes as it is written. One the app can't read is passed over, as on a channel.
            val json = message.text ?: message.toString()
            val said = ServerMessage.of(json) ?: return
            // The first message of a channel.
            if (said is ServerMessage.Welcomed && !host.online) host.event("state", """{"state":"online"}""")
            host.message(said, json)
            return
        }
        fun need(key: String) = o.str(key) ?: error("no $key in $o")
        fun session() = host.sessions[need("s")] ?: error("no session in $o")
        fun attempt() = attempts[need("as")]?.let { host.sessions.getValue(it.first) to it.second } ?: error("nothing sent as $o")
        /** A tap on what isn't shown comes to nothing. */
        fun <T : Any> there(what: T?, then: (T) -> Unit) {
            if (what != null) return then(what)
            told -= need("as")
            answers[need("as")] = JsonPrimitive("not there")
        }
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
            "conversation_title" -> host.did(session().id, "listed", "title" to o.str("text"))
            "command" -> name(session().sending(need("name"), o.str("args").orEmpty()), need("as"))
            "command_runs" -> session().runningNotice(need("name"), need("id"))
            "command_taken" -> session().commandTaken(need("id"))
            "command_failed" -> session().commandFailed(need("id"), o.isOn("on"))
            // `on`: the Mac is too old to list them.
            "commands" -> session().let { if (o.isOn("on")) it.commandsUnsupported() else it.commandsListed(o.obj("data")) }
            "commands_failed" -> session().commandsFailed(JsonPrimitive(need("why")))
            "settings_answered" -> session().settingsAnswered(MacText.of(o, "text"))
            "side_shown" -> session().side.shown = o.isOn("on")
            "side_unread" -> session().side.openUnread()
            "side_write" -> session().side.draft = need("text")
            "side_add" -> session().side.addToDraft(need("text"))
            "side_ask" -> session().side.begin(need("text")).let {
                name(it.id, need("as"))
                name(it.side, need("as") + ".side")
            }
            "side_failed" -> session().side.failed(need("id"), JsonPrimitive(need("why")))
            "side_remove" -> session().side.remove(need("id"))
            "side_clear" -> session().side.clear()
            "side_cleared" -> session().side.forget(need("side"))
            "side_not_cleared" -> session().side.notCleared(need("side"))
            // The answer to a launch of this device's.
            "launch_taken" ->
                host.launching.accepted(Launch(need("launch"), need("agent"), need("path"), state = Launch.STARTING), o.isOn("on"))
            "launch_change" -> host.launching.change(need("launch"))
            "failure_seen" -> host.launching.sawFailure(need("launch"))
            "dismiss" -> host.launching.dismiss(o.long("notice") ?: error("no notice in $o"))
            "disconnect" -> host.event("state", """{"state":"offline"}""")
            // Something a tap sends, as it is.
            "tell" -> there(op(o, session())) { op ->
                val name = need("as")
                ask(name, o.str("for")?.let { LaunchRefusal.Kind.valueOf(it.uppercase()) }) {
                    host.send(op).message?.let { said -> JsonPrimitive(said.userText).also { told[name] = { JsonPrimitive(said.userText) } } }
                }
            }
            "load_commands" -> session().let { session ->
                ask(need("as")) {
                    host.loadCommands(session)
                    null
                }
            }
            "load_models" -> need("agent").let { agent ->
                ask(need("as")) {
                    host.loadModels(agent)
                    of(
                        "models" to items(
                            host.models[agent].orEmpty().map {
                                of(
                                    "model" to it.model, "name" to it.name, "efforts" to texts(it.efforts), "effort" to it.defaultEffort,
                                    "default" to it.isDefault, "older" to it.isOlder,
                                )
                            },
                        ),
                        "modes" to texts(host.modes[agent].orEmpty()), "resumes" to (agent in host.resumes),
                        "cannot_resume" to host.cannotResume(agent),
                    )
                }
            }
            "load_defaults" -> need("agent").let { agent ->
                ask(need("as")) {
                    host.loadDefaults(agent, o.str("path"))
                    host.defaults(agent, o.str("path"))?.let { of("model" to it.model, "effort" to it.effort, "mode" to it.mode) }
                }
            }
            // Model and Effort.
            "settings_open" -> session().let { session ->
                val now = session.summary.settings
                val agent = session.summary.agent
                settings = session to SettingsDraft.of(agent, now, now, host.models[agent].orEmpty(), host.modes[agent])
            }
            "settings_pick" -> settings = settings?.let { it.first to picked(o, it.second) }
            "settings_close" -> settings = null
            "opens" -> session().opens(o.strings("ids").toSet())
            "side_send" -> host.ask(need("text"), session())
            "side_stop" -> session().let { session ->
                ask(need("as")) {
                    host.stopAsking(session)
                    null
                }
            }
            "side_end" -> session().let { session ->
                ask(need("as")) {
                    host.clearSideChat(session)
                    null
                }
            }
            "launch" -> request(o).let { request -> ask(need("as")) { JsonPrimitive(host.launch(request)) } }
            "tasks" -> tasks(session()).let { tasks ->
                ask(need("as")) {
                    tasks.load()
                    null
                }
            }
            "task_output" -> tasks(session()).let { tasks ->
                there(tasks.named(need("id"))) { task ->
                    ask(need("as")) {
                        when (val read = tasks.read(task)) {
                            is BackgroundTasks.Read.Output -> with(read.output) {
                                of("text" to text, "truncated" to truncated, "binary" to binary, "state" to state)
                            }
                            BackgroundTasks.Read.None -> JsonPrimitive("none")
                            else -> JsonPrimitive("failed")
                        }
                    }
                }
            }
            "task_log" -> tasks(session()).let { tasks ->
                val part = when (o.str("part")) {
                    "earlier" -> BackgroundTasks.Part.EARLIER
                    "latest" -> BackgroundTasks.Part.LATEST
                    else -> BackgroundTasks.Part.NEW
                }
                there(tasks.named(need("id"))) { task ->
                    ask(need("as")) {
                        when (val read = tasks.readLog(task, part)) {
                            is BackgroundTasks.Read.Logged -> JsonPrimitive("read, " + read.state)
                            BackgroundTasks.Read.None -> JsonPrimitive("none")
                            else -> JsonPrimitive("failed")
                        }
                    }
                }
            }
            // Those named, or what Stop All ends.
            "tasks_stop" -> tasks(session()).let { tasks ->
                val some = if ("ids" in o) o.strings("ids").mapNotNull { tasks.named(it) } else tasks.stoppable
                val name = need("as")
                ask(name) { tasks.stop(some)?.let { why -> JsonNull.also { told[name] = { JsonPrimitive(why.said()) } } } }
            }
            "task_cancel" -> tasks(session()).let { tasks ->
                there(tasks.named(need("id"))) { task ->
                    val name = need("as")
                    ask(name) {
                        val (said, problem) = tasks.cancel(task)
                        JsonNull.also { told[name] = { of("said" to said?.userText, "problem" to problem.saidIfAny()) } }
                    }
                }
            }
            // One sheet at a time.
            "resume_open" -> if (resume == null && form == null) {
                resume = host.resuming(session(), preferences) {
                    opened = it
                    // As its screen does when it goes.
                    resume?.close()
                    resume = null
                }
            }
            "compose_open" -> composer = Composer(host, session()).also {
                it.perform = { command, args -> performed += "${command.name} $args".trim() }
            }
            else -> when {
                step.startsWith("compose_") -> composer?.let { take(step, o, it) }
                step.startsWith("form_") -> take(step, o)
                step.startsWith("resume_") -> resume?.let { take(step, o, it) }
                else -> error("unknown step $step")
            }
        }
    }

    /** What is done in the composer of the session on screen. */
    private fun take(step: String, o: JsonObject, composer: Composer) {
        val session = composer.session
        when (step) {
            "compose_close" -> this.composer = null
            "compose_send" -> composer.submit()
            "compose_again" -> {
                session.items.findLast { it.commandId == o.str("id") }?.let(session::requestResend)
                composer.resend()
            }
            "compose_image" -> if (!composer.sending) session.images.keep(o.strings("ids"), host)
            "compose_listen" -> if (!composer.sending) composer.dictationBegan()
            "compose_said" -> if (!composer.sending) composer.said(o.str("text")!!, o.isOn("send"), o.isOn("front"))
            else -> error("unknown step $step")
        }
    }

    private fun seen(composer: Composer) = of(
        "of" to composer.session.id, "sending" to composer.sending, "error" to composer.error,
        "note" to if (composer.error == null) composer.note else null, "queues" to composer.queues, "placeholder" to composer.placeholder,
        "can_send" to composer.canSend, "palette" to (composer.query != null),
    )

    /** What is done in the Resume sheet. When it looks at the Mac is up to its screen, and so a step here. */
    private fun take(step: String, o: JsonObject, form: ResumeForm) {
        when (step) {
            "resume_close" -> if (!form.sending) {
                form.close()
                resume = null
            }
            "resume_settings" -> if (!form.sending && !form.keepsSettings) form.draft = picked(o, form.draft)
            "resume_look" -> main.launch(start = CoroutineStart.UNDISPATCHED) { form.look() }
            "resume_start" -> if (form.ready && !form.sending && form.asking == null) form.start()
            "resume_take_over" -> form.asking?.hold?.let {
                form.notTaken()
                form.start(TakeOver(it, o.isOn("interrupt"), !o.isOn("interrupt")))
            }
            "resume_not_taken" -> form.notTaken()
            "resume_read" -> form.acknowledge()
            else -> error("unknown step $step")
        }
    }

    /** What is done in New Session. When its past conversations load is up to its screen, and so a step here. */
    private fun take(step: String, o: JsonObject) {
        if (step == "form_open") {
            if (form != null || resume != null) return
            listing = null
            form = host.newSession(preferences)
            return
        }
        val form = form?.takeIf { can(step, it) } ?: return
        // What becomes of the conversation at the Mac is asked over the form: Cancel comes before anything else in it.
        if (form.asking != null && step !in setOf("form_take_over", "form_settled", "form_connected", "form_history")) form.notTaken()
        when (step) {
            "form_close" -> {
                this.form = null
                loads?.cancel()
                if (!o.isOn("locked")) form.cancel()
            }
            "form_agent" -> form.pick(o.str("agent")!!)
            "form_search" -> form.search(o.str("text")!!)
            "form_more" -> main.launch(start = CoroutineStart.UNDISPATCHED) { form.load(true) }
            "form_reload" -> form.reload()
            "form_pick" -> form.directories.find { sameText(it.path, o.str("path").orEmpty()) }?.let(form::pick)
            "form_worktree" -> form.chooseWorktree(o.isOn("on"))
            "form_write" -> form.prompt = o.str("text")!!
            // As uploaded for an earlier request: this device has no copy.
            "form_image" -> form.images.keep(o.strings("ids"), host)
            "form_settings" -> form.draft = picked(o, form.draft)
            "form_history" -> main.launch(start = CoroutineStart.UNDISPATCHED) { form.loadHistory(o.isOn("on")) }
            "form_conversation" -> form.pick(form.past.list.find { it.id == o.str("id") })
            "form_change" -> form.change()
            "form_as_it_was" -> form.sendAsItWas()
            "form_launch" -> if (form.ready) form.launch()
            "form_take_over" -> form.asking?.hold?.let {
                form.notTaken()
                form.launch(TakeOver(it, o.isOn("interrupt"), !o.isOn("interrupt")))
            }
            "form_settled" -> form.showSettled()
            "form_read" -> form.acknowledge()
            "form_connected" -> {
                form.images.resume(host)
                form.connected()
            }
            else -> error("unknown step $step")
        }
    }

    /** What the screen has disabled, or doesn't show, does nothing. */
    private fun can(step: String, form: LaunchForm): Boolean = when (step) {
        "form_close" -> !form.launching
        "form_agent", "form_search", "form_pick", "form_worktree", "form_write", "form_settings", "form_conversation", "form_image" -> !form.locked
        "form_more" -> form.more && !form.loading
        "form_change" -> host.launching.unanswered != null && !form.launching && !form.editing
        "form_as_it_was" -> host.launching.unanswered != null && !form.launching && form.editing
        else -> true
    }

    private fun picked(o: JsonObject, was: SettingsDraft): SettingsDraft {
        var draft = was
        o.str("model")?.let {
            draft = if (it in (draft.shown.models + draft.shown.older).map(Pick::id)) draft.pick(SettingsDraft.Model.Named(it)) else draft.pick(SettingsDraft.Model.Other).typing(it)
        }
        // Tapped where it is shown already, nothing changes.
        o.str("effort")?.takeIf { it != draft.shown.effort }?.let { draft = draft.copy(effort = it) }
        o.str("mode")?.let { draft = draft.copy(mode = it) }
        return draft
    }

    /** The pickers: what they show, and what is sent of it. */
    private fun seen(d: SettingsDraft): JsonObject {
        val shown = d.shown
        fun ids(picks: List<Pick>) = picks.mapNotNull { it.id }
        return of(
            "model" to shown.settings?.model, "effort" to shown.settings?.effort, "mode" to shown.settings?.mode,
            "settings_wrong" to (shown.settings == null), "models" to texts(ids(shown.models) + ids(shown.older).map { "earlier $it" }),
            "efforts" to texts(shown.efforts.filter { it.id != null }.map { it.name }), "modes" to texts(ids(shown.modes)),
            "shown_model" to when (val model = shown.model) {
                SettingsDraft.Model.Standard -> null
                is SettingsDraft.Model.Named -> (shown.models + shown.older).first { it.id == model.name }.name
                SettingsDraft.Model.Other -> "Other: " + d.typed
            },
            "shown_effort" to shown.effort, "shown_mode" to shown.mode,
            "default" to texts(
                listOf("model" to shown.models, "effort" to shown.efforts, "mode" to shown.modes)
                    .filter { (_, picks) -> picks.any { it.id == null } }.map { it.first },
            ),
            "settings" to shown.summary, "changed" to (d.current != null && shown.changed),
        )
    }

    private fun seen(form: ResumeForm) = (if (form.keepsSettings) emptyMap() else seen(form.draft)) + of(
        "keeps_settings" to form.keepsSettings, "reads" to form.opened?.let<AtMac, String>(::atMacLabel), "says" to form.says, "ready" to form.ready,
        "sending" to form.sending, "asks" to form.asking?.let<AtMac, String>(::atMacLabel), "alert" to form.error,
    )

    private fun seen(form: LaunchForm) = seen(form.draft) + of(
        "agent" to form.agent, "query" to form.query.ifEmpty { null },
        "directories" to texts(form.directories.map { it.path + if (it.git) " git" else "" }), "more" to form.more,
        "few" to texts(form.few.map { it.path + if (it.git) " git" else "" }), "further" to form.further, "known" to form.known,
        "loading" to form.loading, "load_error" to form.loadError, "reloaded" to form.reloaded,
        "picked" to form.selected?.path, "worktree" to form.worktree, "prompt" to form.prompt.ifEmpty { null },
        "images" to texts(form.images.chips.map { it.uploadedId ?: "new" }), "shows_conversations" to form.showsHistory,
        "conversations" to items(
            form.past.list.map {
                of(
                    "id" to it.id, "title" to it.title, "updated" to it.updated?.let(::time), "available" to it.available,
                    "mac" to it.mac?.let<AtMac, String>(::atMacLabel),
                )
            },
        ),
        "conversations_more" to form.past.more, "conversations_loading" to form.past.loading, "conversations_error" to form.past.error,
        "conversation" to form.picked?.id, "conversation_title" to form.picked?.title, "written" to form.hasWritten, "reads" to form.opens,
        "ready" to form.ready, "locked" to form.locked, "editing" to form.editing, "launching" to form.launching,
        "tells_unanswered" to form.tellsUnanswered,
        "asks" to form.asking?.let<AtMac, String>(::atMacLabel), "alert" to (host.launching.settled?.refusal ?: form.error),
    )

    private fun tasks(session: SessionModel) = tasks.getOrPut(session.id) { BackgroundTasks(host, session) }

    private fun BackgroundTasks.named(id: String) = tasks.find { it.id == id }

    private fun settings(o: JsonObject) = LaunchSettings(o.str("model"), o.str("effort"), o.str("mode"))

    private fun takeOver(o: JsonObject) = o.str("hold")?.let { TakeOver(it, o.isOn("interrupt"), o.isOn("when_idle")) }

    private fun request(o: JsonObject): LaunchRequest {
        val path = o.str("path")!!
        return LaunchRequest(
            o.str("agent")!!, LaunchCandidate(fileName(path), path, 0, true), o.isOn("worktree"), o.str("text").orEmpty(), o.strings("attachments"),
            settings(o), o.str("resume"), takeOver(o), o.isOn("copy"), o.isOn("read"), draft = o.str("draft"),
        )
    }

    /** What a tap in session [m] sends, by the name of its command. */
    private fun op(o: JsonObject, m: SessionModel): Op? = when (val name = o.str("op")) {
        "prompt.send" ->
            Op.promptSend(m.id, o.str("text")!!, o.strings("attachments"), o.str("command")?.let { PromptCommand(it, o.str("args").orEmpty()) })
        "prompt.cancel" -> Op.promptCancel(m.id, o.str("id")!!)
        "approval.decide" -> m.approval?.let { Op.approvalDecide(m.id, it.n, o.str("decision")!!, o.str("reason"), it.digest) }
        "turn.stop" -> m.stop
        "session.rename" -> Op.sessionRename(m.id, o.str("text")!!)
        "session.rc_off" -> Op.sessionRcOff(m.id)
        "session.end" -> host.endCommand(m)
        "session.unarchive" -> Op.sessionUnarchive(m.id)
        "session.command" -> Op.sessionCommand(m.id, o.str("name")!!, o.str("args").orEmpty())
        "session.take_over" -> Op.sessionTakeOver(m.id, takeOver(o)!!, o.isOn("cancel"))
        "launch.settings" -> Op.launchSettings(m.id, settings(o), o.strings("keep").toSet())
        else -> error("no tap sends $name")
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
        if (!host.online) out["offline"] = JsonPrimitive(true)
        items(sent.toList())?.let { out["sent"] = it }
        form?.let { seen(it).forEach { (key, value) -> out["form $key"] = value } }
        resume?.let { seen(it).forEach { (key, value) -> out["resume $key"] = value } }
        composer?.let { seen(it).forEach { (key, value) -> out["composer $key"] = value } }
        texts(performed.toList())?.let { out["performed"] = it }
        settings?.let { (_, draft) -> seen(draft).forEach { (key, value) -> out["settings $key"] = value } }
        opened?.let { out["opened"] = JsonPrimitive(it) }
        host.launching.unanswered?.let {
            out["unanswered"] =
                of("command" to said(it.commandId), "agent" to it.request.agent, "path" to it.request.candidate.path, "prompt" to it.request.prompt)
        }
        if (host.launching.changeRequest) out["change_request"] = JsonPrimitive(true)
        for ((name, answer) in answers) out["answer $name"] = said(told[name]?.invoke() ?: answer)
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
        // What End Sessions lists, and what it asks of all of them, and of the first.
        val ends = host.ends
        // How titles are sorted is up to the phone.
        val each = ends.sortedBy { buildJsonObject(it.op.fields).toString().substringAfter(':') }
        items(
            each.map {
                of(
                    "sends" to buildJsonObject(it.op.fields), "title" to it.title, "detail" to it.detail, "asks" to it.asks, "stays" to it.ending.isOn("stays_at_mac"),
                    "queued" to it.ending.isOn("queued"), "scheduled" to it.ending.isOn("scheduled"),
                )
            },
        )?.let { out["ends"] = it }
        if (ends.isNotEmpty()) {
            out["ends_say"] = JsonPrimitive(endMessage(ends))
            out["ends_first_says"] = JsonPrimitive(endMessage(each.take(1)))
        }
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
            "chip" to m.summary.takeIf { m.may.settings }?.let { s ->
                val (name, effort) = modelLabel(s.settings, m.replying, m.runs.effort, s.held == "mac", s.agent, host.models[s.agent].orEmpty())
                listOfNotNull(name, effort).joinToString(" ")
            },
            "mode" to m.summary.takeIf { m.may.settings }?.let { it.settings.mode ?: m.runs.mode },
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
                    "unseen" to a.unseen,
                    "options" to JsonArray(a.options.map(::JsonPrimitive)), "digest" to a.digest, "displayable" to a.displayable,
                    "rules_partial" to a.sessionRulesPartial, "rules_say" to texts(a.sessionRules), "rules_known" to a.sessionRulesKnown,
                    "session_exact" to a.sessionExact, "diff" to a.diff,
                    "diff_partial" to a.diffPartial, "exact" to a.exact, "answerable" to m.canAnswer(a),
                )
            },
            "draft" to m.draft.ifEmpty { null }, "draft_images" to texts(m.images.chips.map { it.uploadedId ?: "new" }),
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
            "palette" to texts(m.commands.map { it.name + " " + it.run.name.lowercase() }),
            "palette_state" to when (val state = m.commandsState) {
                CommandsState.NotLoaded -> null
                CommandsState.Loading -> "loading"
                CommandsState.Loaded -> "loaded"
                CommandsState.Unsupported -> "unsupported"
                is CommandsState.Failed -> "failed: " + state.why
            },
            // What the draft names, and what the palette lists while a name is typed.
            "typing" to m.typed?.query,
            "suggests" to texts(
                m.typed?.sections.orEmpty().flatMap { section ->
                    section.commands.map { "${section.title}: ${it.written}${it.tag?.let { tag -> " [$tag]" }.orEmpty()} ${it.about}" }
                },
            ),
            "names" to m.typed?.let { typed ->
                typed.command?.let {
                    of(
                        "command" to it.name, "args" to typed.args.ifEmpty { null }, "app" to it.isLocal, "waits" to it.takesArguments,
                        "now" to it.runsNow, "hint" to typed.hint,
                        "sends" to if (it.run == SlashCommand.Run.AGENT) m.instruction().text else null,
                    )
                }
            },
            // What a device may do with it, and what it is told of that.
            "at_mac" to m.atMac?.let<AtMac, String>(::atMacLabel),
            "open_at_mac" to m.may.openAtMac,
            "elsewhere" to m.elsewhere?.let<AtMac, String>(::atMacLabel),
            "archived" to m.may.archived,
            "endable" to m.may.end,
            "disconnectable" to m.may.disconnect,
            "resumable" to m.may.resume,
            "stays_at_mac" to m.may.staysAtMac,
            "end_asks" to m.may.endAsks,
            "end_says" to if (m.may.end) m.may.endSays else null,
            "disconnect_says" to if (m.may.disconnect) m.may.disconnectSays else null,
            "ended_says" to if (m.summary.closed || !m.summary.rc) m.may.endedSays else null,
            "settings_blocked" to if (m.may.settings) m.may.settingsBlocked else null,
            "has_settings" to m.may.settings,
            "command_at_mac" to m.may.command,
            "fresh" to m.may.freshPath + if (m.may.freshWorktree) " worktree" else "",
            "side" to items(m.side.exchanges.map(::exchange)),
            "side_offered" to m.side.offered,
            "side_unread" to m.side.unread,
            "side_draft" to m.side.draft.ifEmpty { null },
            "side_clearing" to m.side.clearing?.let(::said),
            "rows" to items(m.items.map { row(it, m) }),
            "layout" to texts(m.entries.map(::entry)),
        ).let { JsonObject(it + (tasks[m.id]?.let { t -> background(t, m) } ?: emptyMap())) }
    }

    private fun background(tasks: BackgroundTasks, m: SessionModel): JsonObject {
        val logs = tasks.logs.flatMap { (id, log) ->
            listOf(
                "log $id" to items(
                    log.entries.map {
                        val told = (it as? TimelineEntry.Item)?.item?.kind as? TimelineItem.User
                        if (told != null) of("id" to it.id, "told" to told.text) else JsonPrimitive(entry(it))
                    },
                ),
                "log_rows $id" to items(log.items.filter { it.kind !is TimelineItem.User }.map { row(it, m) }),
                "log_earlier $id" to log.earlier,
            )
        }
        return of(
            "tasks" to items(tasks.tasks.map { task(it, tasks) }),
            "tasks_unsupported" to tasks.unsupported,
            "tasks_ending" to texts(tasks.ending.sorted()),
            "logs_unsupported" to tasks.logsUnsupported,
            *logs.toTypedArray(),
        )
    }

    /** Where it says when, the time itself: how a time is written is up to the phone. */
    private fun task(t: SessionTask, tasks: BackgroundTasks) = of(
        "id" to t.id, "name" to t.name, "kind" to t.kindText, "state" to t.stateText, "command" to t.command, "by" to t.byText,
        "ran" to if (t.running) null else t.elapsed(System.currentTimeMillis()), "work" to t.workText, "can_stop" to t.canStop,
        "ended" to t.endedAt?.let(::time), "next" to t.nextAt?.let(::time), "recurring" to t.recurring, "goes_with" to count(t.together),
        "in" to if (t in tasks.running) "running" else if (t in tasks.scheduled) "scheduled" else "finished",
        "stop_all" to t.stopAll, "agent_asked" to (t.cancel == "ask"),
    )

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
                "command" to command(item.command), "delivery" to item.delivery?.text,
                "failure" to item.failure?.let {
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
                "card" to item.next?.let { of("title" to it.title, "next" to it.next, "hint" to it.hint) },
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
