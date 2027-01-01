package dev.hsbrysk.denrei

import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.obj
import dev.hsbrysk.denrei.model.parseObject
import dev.hsbrysk.denrei.model.str
import kotlin.math.sin

/** A Mac with something of everything, for the pictures of [ScreensTest]. [now] is when they are taken. */
class MadeUpMac(private val now: Long) {
    private fun ago(minutes: Int) = now - minutes * 60_000L

    /** What it says once connected. */
    fun messages(): List<String> = listOf(
        """{"t":"welcome","host":{"name":"Desk","version":"0.2.13","side_chat":true,"prompt_cancel":true},"clock":$now,"sessions":[
          {"id":"claude:shop","agent":"claude","cwd":"/Users/me/src/shop","surface":"launched","rc":true,"status":"active","turn":"idle","title":"Add a coupon field","launch":{"id":"l1","held":"daemon","model":"model-large","effort":"medium","mode":"auto","attach_hint":"claude --resume shop"},
            "background":[{"id":"b1","kind":"shell","description":"npm run dev"},{"id":"a1","kind":"subagent","description":"Look for unused styles","agent_type":"Explore"}]},
          {"id":"codex:notes","agent":"codex","cwd":"/Users/me/src/notes","surface":"launched","rc":true,"status":"active","turn":"running","title":"Sort the notes by date","launch":{"id":"l2","held":"daemon"}},
          {"id":"claude:api","agent":"claude","cwd":"/Users/me/src/api","surface":"launched","rc":true,"status":"active","turn":"awaiting_approval","title":"Clean the build","launch":{"id":"l3","held":"daemon"}},
          {"id":"claude:old","agent":"claude","cwd":"/Users/me/src/shop","surface":"launched","rc":false,"status":"ended","turn":"idle","title":"Speed up the image upload","launch":{"id":"l4","held":"daemon"}}]}""",
        event("claude:shop", 1, 30, "message.user", """"origin":"device","text":"Add a coupon field to the cart, with a test.""""),
        event("claude:shop", 2, 29, "tool.started", """"tool_use_id":"t1","name":"Bash","summary":"Bash: npm test","input":{"command":"npm test"}"""),
        event("claude:shop", 3, 28, "tool.finished", """"tool_use_id":"t1","ok":true,"excerpt":"48 passed""""),
        event("claude:shop", 4, 27, "tool.started", """"tool_use_id":"t2","name":"Edit","summary":"Edit: cart.ts","input":{"file_path":"/Users/me/src/shop/cart.ts","old_string":"total(items)","new_string":"total(items, coupon)"}"""),
        event("claude:shop", 5, 26, "tool.finished", """"tool_use_id":"t2","ok":true"""),
        event("claude:shop", 6, 25, "message.assistant", """"final":true,"markdown":${quoted(REPLY)},"files":[{"path":"/Users/me/src/shop/report.html","mime":"text/html","bytes":6120}]"""),
        event("codex:notes", 1, 4, "message.user", """"origin":"mac","text":"Sort the notes by date""""),
        event("codex:notes", 2, 3, "tool.started", """"tool_use_id":"t1","name":"shell","summary":"ls notes","input":{"command":"ls notes"}"""),
        event("claude:api", 1, 2, "approval.requested", """"n":1,"tool":"Bash","summary":"Bash: rm -r build","command":"rm -r build","input":{"command":"rm -r build"},"options":["allow","allow_session","deny"],"displayable":true,"digest":"d1""""),
        event("claude:old", 1, 3000, "message.user", """"origin":"device","text":"Speed up the image upload""""),
        """{"t":"caught_up"}""",
    )

    /** ...and another Mac, with a few sessions. */
    fun another(name: String): List<String> = listOf(
        """{"t":"welcome","host":{"name":"$name","version":"0.2.13"},"clock":$now,"sessions":[
          {"id":"claude:site","agent":"claude","cwd":"/Users/me/src/site","surface":"launched","rc":true,"status":"active","turn":"awaiting_approval","title":"Shorten the page titles","launch":{"id":"l1","held":"daemon"}},
          {"id":"codex:media","agent":"codex","cwd":"/Users/me/src/media","surface":"launched","rc":true,"status":"active","turn":"idle","title":"Convert the pictures","launch":{"id":"l2","held":"daemon"}}]}""",
        event("claude:site", 1, 6, "approval.requested", """"n":1,"tool":"Bash","summary":"Bash: npm run build","command":"npm run build","input":{"command":"npm run build"},"options":["allow","deny"],"displayable":true,"digest":"d1""""),
        event("codex:media", 1, 90, "message.assistant", """"final":true,"markdown":"All 120 pictures are converted.""""),
        """{"t":"caught_up"}""",
    )

    private fun event(session: String, seq: Int, minutes: Int, kind: String, fields: String) =
        """{"t":"event","s":"$session","seq":$seq,"at":${ago(minutes)},"kind":"$kind",$fields}"""

    /** How many GB of its disk are free; with few, it has much to do too. */
    var free = 95

    /** Its battery: how full, and whether it is plugged in and charging. */
    var battery = Triple(0.58, true, true)

    /** How much of it is in use at [at]. */
    fun usage(at: Long): String {
        val t = at / 1000.0
        val cpu = (if (free < 50) 0.72 else 0.27) + sin(t / 9) * 0.12 + sin(t / 3.1) * 0.07 + sin(t / 23) * 0.08
        val memory = ((if (free < 50) 14.6 else 10.9) * (1L shl 30) * (1 + sin(t / 31) * 0.03)).toLong()
        return """{"cpu":$cpu,"memory":{"used":$memory,"total":17179869184},"disk":{"free":${free * 1_000_000_000L},"total":494384795648},"battery":{"charge":${battery.first},"plugged_in":${battery.second},"charging":${battery.third}}}"""
    }

    /** What it answers to a command, or null: then none comes. */
    fun answer(json: String): String? {
        val command = parseObject(json) ?: return null
        val op = command.str("op") ?: command.obj("op")?.str("op")
        val data = when (op) {
            "launch.candidates" -> """{"candidates":[{"name":"shop","path":"/Users/me/src/shop","git":true,"last_used":${ago(5)}},{"name":"notes","path":"/Users/me/src/notes","git":false,"last_used":${ago(4000)}},{"name":"website","path":"/Users/me/src/website","git":true,"last_used":${ago(5000)}},{"name":"feed-reader","path":"/Users/me/src/feed-reader","git":true,"last_used":${ago(6000)}},{"name":"dotfiles","path":"/Users/me/dotfiles","git":true,"last_used":${ago(9000)}}]}"""
            "launch.models" -> """{"models":[{"model":"model-large","name":"Large","efforts":["low","medium","high"],"default":true},{"model":"model-small","name":"Small","efforts":["low","high"]}],"permission_modes":["manual","acceptEdits","plan","auto"],"resume":true}"""
            "launch.defaults" -> """{"defaults":{"model":"model-large","effort":"medium","mode":"auto"}}"""
            "launch.history" -> """{"conversations":[{"id":"c1","title":"Fix the login redirect","updated_at":${ago(20)}},{"id":"c2","title":"Write the release notes","updated_at":${ago(40)},"running":true,"at_mac":true,"mac":{"place":"terminal","state":"idle","take_over":true,"hold":"h1"}},{"id":"c3","updated_at":${ago(9000)}}]}"""
            "commands.list" -> """{"commands":[{"name":"review-pr","description":"Review a pull request","kind":"custom","source":"project","hint":"[number]","run":"agent"},{"name":"compact","description":"Clear the history but keep a summary","kind":"builtin","run":"daemon"},{"name":"deploy","description":"Deploy to staging","kind":"custom","source":"user","run":"none","why":"user_only"}],"fresh_at":$now}"""
            "tasks.list" -> """{"tasks":[{"id":"b1","kind":"shell","state":"running","title":"Start the server","command":"npm run dev","started_at":${ago(12)},"can_stop":true},{"id":"a1","kind":"subagent","state":"running","title":"Look for unused styles","agent_type":"Explore","started_at":${ago(3)},"can_stop":true,"calls":7,"tool":"Grep"},{"id":"m1","kind":"schedule","state":"scheduled","title":"Check the deploy","next_at":${now + 1_800_000},"recurring":true,"cancel":"together"},{"id":"b0","kind":"shell","state":"failed","title":"Run the tests","command":"npm test","started_at":${ago(50)},"ended_at":${ago(48)},"exit":1}]}"""
            "task.output" -> """{"text":"ready on http://localhost:3000\ncompiled in 812 ms","state":"running","truncated":true}"""
            "host.usage" -> usage(System.currentTimeMillis())
            "task.log" -> """{"items":[],"state":"running"}"""
            else -> return null
        }
        return """{"t":"result","id":"${command.str("id")}","ok":true,"data":$data}"""
    }

    private companion object {
        fun quoted(text: String) = kotlinx.serialization.json.JsonPrimitive(text).toString()

        val REPLY = """
            The cart takes a **coupon** now, and the report is in `report.html`.

            ## What changed

            1. `cart.ts` lowers the total
            2. The test covers an expired coupon

            | Coupon | Total |
            | --- | ---: |
            | none | ¥1,200 |
            | `HALF` | ¥600 |

            ```ts
            export const total = (items: Item[], coupon?: Coupon) => sum(items) * (coupon?.rate ?? 1)
            ```

            > Coupons can't be combined.
        """.trimIndent()
    }
}

fun HostConnection.connects(mac: MadeUpMac) = mac.messages().forEach(::says)
