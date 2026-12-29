package dev.jasonpearson.automobile.protocol

import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.doubleOrNull

/**
 * A `videoPlayer`'s captions (#4078): the cues of an uploaded WebVTT file or of a `/data` array, and
 * what shows at a position. The twin of Swift's `PrototypeCaptions`; both replay
 * `test/fixtures/prototype-captions`. Tags are dropped and cue settings ignored: every cue is plain
 * text at the bottom.
 */
object PrototypeCaptions {
  data class Cue(val startMs: Long, val endMs: Long, val text: String)

  private const val HEADER = "WEBVTT"
  private val TIME = Regex("(?:([0-9]{2,3}):)?([0-5][0-9]):([0-5][0-9])\\.([0-9]{3})")
  private val TIMING = Regex("[ \\t]*([^ \\t]+)[ \\t]+-->[ \\t]+([^ \\t]+)(?:[ \\t].*)?")
  private val TAG = Regex("<[^>]*>")
  private val ENTITIES =
    listOf(
      "&lt;" to "<",
      "&gt;" to ">",
      "&nbsp;" to "\u00a0",
      "&lrm;" to "\u200e",
      "&rlm;" to "\u200f",
      // Last, so that `&amp;lt;` stays `&lt;`.
      "&amp;" to "&",
    )

  /** The cues of a WebVTT file, or null when [text] isn't one. A cue that can't be read is left out. */
  fun webVtt(text: String): List<Cue>? {
    val lines = text.removePrefix("\ufeff").replace("\r\n", "\n").replace('\r', '\n').split('\n')
    val header = lines.first()
    if (header != HEADER && !header.startsWith("$HEADER ") && !header.startsWith("$HEADER\t"))
      return null
    val cues = mutableListOf<Cue>()
    var block = mutableListOf<String>()
    // The header is a block too; it has no timing, so it gives no cue.
    for (line in lines + "") {
      if (line.isNotEmpty()) block += line
      else {
        cue(block)?.let(cues::add)
        block = mutableListOf()
      }
    }
    return cues
  }

  private fun cue(block: List<String>): Cue? {
    val at = block.take(2).indexOfFirst { "-->" in it }
    if (at < 0) return null
    val (start, end) = TIMING.matchEntire(block[at])?.destructured ?: return null
    val text = plain(block.drop(at + 1).joinToString("\n"))
    return valid(ms(start) ?: return null, ms(end) ?: return null, text)
  }

  private fun ms(time: String): Long? {
    val groups = TIME.matchEntire(time)?.groupValues ?: return null
    val (hours, minutes, seconds, millis) = groups.drop(1).map { it.toLongOrNull() ?: 0 }
    return ((hours * 60 + minutes) * 60 + seconds) * 1000 + millis
  }

  private fun plain(text: String) =
    ENTITIES.fold(TAG.replace(text, "")) { left, (name, value) -> left.replace(name, value) }

  private fun valid(startMs: Long, endMs: Long, text: String) =
    Cue(startMs, endMs, text).takeIf { endMs > startMs && text.isNotBlank() }

  /** The cues of a `/data` array of `{startMs, endMs, text}`, or null when [value] is no array. */
  fun cues(value: JsonElement?): List<Cue>? =
    (value as? JsonArray)?.mapNotNull { item ->
      val fields = item as? JsonObject ?: return@mapNotNull null
      val start = (fields["startMs"] as? JsonPrimitive)?.doubleOrNull
      val end = (fields["endMs"] as? JsonPrimitive)?.doubleOrNull
      val text = (fields["text"] as? JsonPrimitive)?.takeIf { it.isString }?.content
      if (start == null || end == null || text == null) null
      else valid(start.toLong(), end.toLong(), text)
    }

  /** What shows at [positionMs]: every cue under way, a line or more each, or null. */
  fun shown(cues: List<Cue>, positionMs: Long): String? =
    cues
      .filter { positionMs >= it.startMs && positionMs < it.endMs }
      .joinToString("\n") { it.text }
      .ifEmpty { null }
}
