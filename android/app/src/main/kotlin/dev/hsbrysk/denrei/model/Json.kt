package dev.hsbrysk.denrei.model

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonObjectBuilder
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.longOrNull
import kotlinx.serialization.json.put

// Messages are read leniently, so a newer Mac doesn't break an older app: what is unknown is
// ignored, and a field that is missing or of another type reads as absent
// (docs/spec/05-protocol.md#application-messages).

fun parseObject(json: String): JsonObject? = runCatching { Json.parseToJsonElement(json) as? JsonObject }.getOrNull()

val JsonElement?.text: String? get() = (this as? JsonPrimitive)?.takeIf { it.isString }?.content

/** A whole number, not a text of one. */
val JsonElement?.number: Long? get() = (this as? JsonPrimitive)?.takeIf { !it.isString }?.content?.toLongOrNull()

fun JsonObject.str(key: String): String? = this[key].text

/** A text that isn't empty. */
fun JsonObject.some(key: String): String? = str(key)?.takeIf { it.isNotEmpty() }

fun JsonObject.long(key: String): Long? = (this[key] as? JsonPrimitive)?.takeIf { !it.isString }?.longOrNull

fun JsonObject.int(key: String): Int? = long(key)?.takeIf { it in Int.MIN_VALUE..Int.MAX_VALUE }?.toInt()

fun JsonObject.bool(key: String): Boolean? = (this[key] as? JsonPrimitive)?.takeIf { !it.isString }?.booleanOrNull

fun JsonObject.isOn(key: String): Boolean = bool(key) == true

fun JsonObject.obj(key: String): JsonObject? = this[key] as? JsonObject

fun JsonObject.list(key: String): List<JsonElement>? = this[key] as? JsonArray

fun JsonObject.objects(key: String): List<JsonObject> = list(key).orEmpty().filterIsInstance<JsonObject>()

fun JsonObject.strings(key: String): List<String> = list(key).orEmpty().mapNotNull { it.text }

/** Absent when null. */
fun JsonObjectBuilder.some(key: String, value: String?) {
    if (value != null) put(key, value)
}

private val indented = Json {
    prettyPrint = true
    @OptIn(kotlinx.serialization.ExperimentalSerializationApi::class)
    prettyPrintIndent = "  "
}

private fun sorted(e: JsonElement): JsonElement = when (e) {
    is JsonObject -> JsonObject(e.toSortedMap().mapValues { sorted(it.value) })
    is JsonArray -> JsonArray(e.map(::sorted))
    else -> e
}

/** The whole value as indented JSON with sorted keys. Numbers are as they were sent. */
val JsonElement.indentedJson: String get() = indented.encodeToString(JsonElement.serializer(), sorted(this))

/** On one line, with sorted keys. */
val JsonElement.compactJson: String get() = sorted(this).toString()

/** For showing a tool's input: its only text as it is, anything else as JSON. */
val JsonElement.pretty: String
    get() = (this as? JsonObject)?.values?.singleOrNull()?.text ?: if (this is JsonNull) "" else indentedJson

/** Whether a string anywhere in it, keys included, contains [needle]. */
fun JsonElement.containsText(needle: String): Boolean = when (this) {
    is JsonObject -> any { needle in it.key || it.value.containsText(needle) }
    is JsonArray -> any { it.containsText(needle) }
    is JsonPrimitive -> isString && needle in content
}

/**
 * Whether no object in [json] has two keys that read as the same: only one of the values would
 * show. An approval that has such isn't allowed from what is shown of it. (Numbers show as they
 * were sent, digit for digit.)
 */
fun readsBack(json: String): Boolean {
    /** The keys of each open object, and null for an array. */
    val open = ArrayDeque<MutableSet<String>?>()
    var key = false
    var i = 0
    while (i < json.length) {
        when (json[i]) {
            '"' -> {
                val from = i++
                while (i < json.length && json[i] != '"') i += if (json[i] == '\\') 2 else 1
                if (i >= json.length) return false
                if (key) {
                    val name = runCatching { Json.parseToJsonElement(json.substring(from, i + 1)).text }.getOrNull()
                    if (name == null || open.last()?.add(name) != true) return false
                }
            }
            '{' -> {
                open.addLast(mutableSetOf())
                key = true
            }
            '[' -> {
                open.addLast(null)
                key = false
            }
            '}', ']' -> {
                if (open.isEmpty()) return false
                open.removeLast()
                key = false
            }
            ',' -> key = open.lastOrNull() != null
            ':' -> key = false
        }
        i++
    }
    return open.isEmpty()
}
