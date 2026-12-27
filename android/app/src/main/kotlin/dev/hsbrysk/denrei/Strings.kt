package dev.hsbrysk.denrei

import android.content.Context
import android.content.res.Configuration
import java.util.Locale
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive

/**
 * The app's texts in its language. The English text is the key, written as in the iOS app's string
 * catalogs, which the table is made of (the `stringTable` task): `%@` stands for a text, `%lld`
 * for a number.
 */
object Strings {
    private var table = JsonObject(emptyMap())

    /** The language the app shows. */
    var locale: Locale = Locale.ENGLISH
        private set

    fun load(context: Context) {
        if (table.isEmpty()) {
            val json = context.assets.open("strings.json").use { it.readBytes().decodeToString() }
            table = Json.parseToJsonElement(json).jsonObject
        }
        use(context.resources.configuration)
    }

    fun use(configuration: Configuration) = use(configuration.locales[0])

    fun use(system: Locale) {
        locale = if (system.language == "ja") system else if (system.language == "en") system else Locale.ENGLISH
    }

    /** For tests. */
    fun load(json: String, locale: Locale) {
        table = Json.parseToJsonElement(json).jsonObject
        this.locale = locale
    }

    fun text(key: String, args: Array<out Any>): String {
        val entry = table[key] as? JsonObject
        val form = when (val text = entry?.get(locale.language)) {
            is JsonPrimitive -> text.content
            is JsonObject -> {
                val one = args.firstOrNull { it is Number }.let { it is Number && it.toLong() == 1L }
                (text["one"].takeIf { one } ?: text["other"])?.jsonPrimitive?.content
            }
            else -> null
        } ?: key
        return fill(form, args)
    }

    private val hole = Regex("%(?:(\\d+)\\$)?(@|lld)|%%")

    private fun fill(form: String, args: Array<out Any>): String {
        if (args.isEmpty()) return form
        var next = 0
        return hole.replace(form) { match ->
            if (match.value == "%%") return@replace "%"
            val index = match.groupValues[1].toIntOrNull()?.minus(1) ?: next++
            args.getOrNull(index)?.toString().orEmpty()
        }
    }
}

/** [key] in the app's language, with [args] in its holes. */
fun tr(key: String, vararg args: Any): String = Strings.text(key, args)
