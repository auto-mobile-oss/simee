package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.PrototypeDataPointer
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull

/** What a contract `mediaSource` names, once resolved: a file the player opens, or why not. */
internal sealed interface PrototypePlayableMedia {
  data class Playable(val uri: String) : PrototypePlayableMedia

  /** [code] is the contract's; [note] says why in words. */
  data class Refused(val code: String, val note: String) : PrototypePlayableMedia

  companion object {
    /**
     * `{asset}` is an uploaded file, and `{data}` a `/data` string that names one. A URL is refused
     * here, before any player sees it: no fetch goes around the prototype's egress policy.
     */
    fun resolve(
      source: JsonObject?,
      data: JsonElement?,
      files: PrototypeMediaUris,
    ): PrototypePlayableMedia {
      source ?: return Refused(PrototypeMediaError.UNSUPPORTED_FORMAT, "the player has no source")
      source.text("asset")?.let {
        return file(it, files)
      }
      if ("url" in source) return REMOTE
      source.text("sample")?.let {
        return missing("the built-in sample '$it' isn't generated yet")
      }
      val pointer = source.text("data") ?: return missing("the source names nothing")
      val value = PrototypeDataPointer.resolve(data, pointer.removePrefix("/data"))
      if (value is JsonObject && "data" !in value) return resolve(value, data, files)
      val named = (value as? JsonPrimitive)?.takeIf { it.isString }?.content
      return when {
        named == null -> missing("$pointer names no media")
        "://" in named -> REMOTE
        else -> file(named, files)
      }
    }

    private val REMOTE =
      Refused(PrototypeMediaError.BLOCKED_EGRESS, "media from a URL isn't played yet, only uploads")

    private fun file(id: String, files: PrototypeMediaUris) =
      files.find(id)?.let(::Playable) ?: missing("no uploaded media '$id'")

    private fun missing(note: String) = Refused(PrototypeMediaError.SOURCE_NOT_FOUND, note)

    private fun JsonObject.text(key: String): String? =
      (get(key) as? JsonPrimitive)?.takeIf { it.isString }?.contentOrNull
  }
}
