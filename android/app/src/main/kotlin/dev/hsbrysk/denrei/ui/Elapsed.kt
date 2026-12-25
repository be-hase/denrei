package dev.hsbrysk.denrei.ui

import android.icu.text.MeasureFormat
import android.icu.text.RelativeDateTimeFormatter
import android.icu.util.Measure
import android.icu.util.MeasureUnit
import dev.hsbrysk.denrei.Strings
import dev.hsbrysk.denrei.tr

/** How long [millis] is, in one unit rounded down ("15 min", "3 hr"), and "now" under a minute. */
fun elapsed(millis: Long): String {
    val (count, unit) = unit(millis) ?: return tr("now")
    val measure = when (unit) {
        RelativeDateTimeFormatter.RelativeUnit.DAYS -> MeasureUnit.DAY
        RelativeDateTimeFormatter.RelativeUnit.HOURS -> MeasureUnit.HOUR
        else -> MeasureUnit.MINUTE
    }
    return MeasureFormat.getInstance(Strings.locale, MeasureFormat.FormatWidth.SHORT).format(Measure(count, measure))
}

/** As the time that has passed: "15 minutes ago". */
fun ago(millis: Long): String {
    val (count, unit) = unit(millis) ?: return tr("now")
    val text = RelativeDateTimeFormatter.getInstance(Strings.locale)
        .format(count.toDouble(), RelativeDateTimeFormatter.Direction.LAST, unit)
    // The formatter puts a space after the number in Japanese too, which the app's texts don't have.
    return if (Strings.locale.language == "ja") text.filterNot { it.isWhitespace() } else text
}

private fun unit(millis: Long): Pair<Long, RelativeDateTimeFormatter.RelativeUnit>? {
    val minutes = maxOf(0, millis) / 60_000
    return when {
        minutes >= 24 * 60 -> minutes / (24 * 60) to RelativeDateTimeFormatter.RelativeUnit.DAYS
        minutes >= 60 -> minutes / 60 to RelativeDateTimeFormatter.RelativeUnit.HOURS
        minutes >= 1 -> minutes to RelativeDateTimeFormatter.RelativeUnit.MINUTES
        else -> null
    }
}
