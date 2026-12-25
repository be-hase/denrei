package dev.hsbrysk.denrei.model

/** One line of a unified diff, with its line numbers on each side. */
data class DiffLine(val kind: Kind, val text: String, val old: Int? = null, val new: Int? = null) {
    enum class Kind { CONTEXT, ADDED, REMOVED, HUNK, FILE }
}

object UnifiedDiff {
    private val hunk = Regex("""@@ -(\d+)(?:,\d+)? \+(\d+)""")
    private val fileMarks = listOf("+++", "---", "diff ", "index ", "\\")

    fun parse(diff: String): List<DiffLine> {
        var old = 0
        var new = 0
        val out = diff.split("\n").map { raw ->
            when {
                raw.startsWith("@@") -> {
                    hunk.find(raw)?.destructured?.let { (a, b) ->
                        old = a.toIntOrNull() ?: 0
                        new = b.toIntOrNull() ?: 0
                    }
                    DiffLine(DiffLine.Kind.HUNK, raw)
                }
                fileMarks.any(raw::startsWith) -> DiffLine(DiffLine.Kind.FILE, raw)
                raw.startsWith("+") -> DiffLine(DiffLine.Kind.ADDED, raw.drop(1), new = new++)
                raw.startsWith("-") -> DiffLine(DiffLine.Kind.REMOVED, raw.drop(1), old = old++)
                else -> DiffLine(DiffLine.Kind.CONTEXT, raw.removePrefix(" "), old++, new++)
            }
        }
        return out.dropLastWhile { it.kind == DiffLine.Kind.CONTEXT && it.text.isEmpty() }
    }

    /** One file's part of a diff of several. */
    data class File(val path: String, val diff: String)

    /** A diff split by file, at each `diff --git` line. */
    fun files(diff: String): List<File> {
        val parts = mutableListOf<MutableList<String>>()
        for (line in diff.split("\n")) {
            if (line.startsWith("diff --git ") || parts.isEmpty()) parts += mutableListOf<String>()
            parts.last() += line
        }
        return parts.mapNotNull { lines ->
            val text = lines.joinToString("\n").trim('\n')
            if (text.isEmpty()) return@mapNotNull null
            fun side(prefix: String): String? = lines.find { it.startsWith(prefix) }
                ?.drop(prefix.length)?.substringBefore('\t')?.takeIf { it != "/dev/null" }
                ?.let { if (it.startsWith("a/") || it.startsWith("b/")) it.drop(2) else it }
            val git = lines.first().takeIf { it.startsWith("diff --git ") }?.substringAfterLast(' ')?.drop(2)
            // The header lines say what the path says: the diff starts at its first hunk.
            val from = lines.indexOfFirst { it.startsWith("@@") }
            File(
                side("+++ ") ?: side("--- ") ?: git.orEmpty(),
                if (from < 0) text else lines.drop(from).joinToString("\n").trim('\n'),
            )
        }
    }

    /** Added and removed line counts. */
    fun stats(lines: List<DiffLine>): Pair<Int, Int> =
        lines.count { it.kind == DiffLine.Kind.ADDED } to lines.count { it.kind == DiffLine.Kind.REMOVED }
}
