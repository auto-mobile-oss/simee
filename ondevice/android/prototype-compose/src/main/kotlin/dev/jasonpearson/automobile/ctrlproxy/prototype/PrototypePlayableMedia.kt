package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.PrototypeDataPointer
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull

/** What a contract `mediaSource` names, once resolved: a file or URL to play, or why not. */
internal sealed interface PrototypePlayableMedia {
  data class Playable(val uri: String) : PrototypePlayableMedia {
    val remote
      get() = uri.startsWith("http", ignoreCase = true)
  }

  /** [code] is the contract's; [note] says why in words. */
  data class Refused(val code: String, val note: String) : PrototypePlayableMedia

  companion object {
    /**
     * `{asset}` is an uploaded file, and `{data}` a `/data` string that names one or is a URL. With
     * no [urls] a URL is refused here, before any player sees it: a host that has no transport with
     * an egress policy plays none.
     */
    fun resolve(
      source: JsonObject?,
      data: JsonElement?,
      urls: Boolean,
      files: PrototypeMediaUris,
    ): PrototypePlayableMedia {
      source ?: return Refused(PrototypeMediaError.UNSUPPORTED_FORMAT, "the player has no source")
      source.text("asset")?.let {
        return file(it, files)
      }
      if ("url" in source) return remote(source.text("url").orEmpty(), urls)
      source.text("sample")?.let {
        return missing("the built-in sample '$it' isn't generated yet")
      }
      val pointer = source.text("data") ?: return missing("the source names nothing")
      val value = PrototypeDataPointer.resolve(data, pointer.removePrefix("/data"))
      if (value is JsonObject && "data" !in value) return resolve(value, data, urls, files)
      val named = (value as? JsonPrimitive)?.takeIf { it.isString }?.content
      return when {
        named == null -> missing("$pointer names no media")
        "://" in named -> remote(named, urls)
        else -> file(named, files)
      }
    }

    private fun remote(url: String, urls: Boolean) =
      when {
        !urls -> Refused(PrototypeMediaError.BLOCKED_EGRESS, "this app plays no media from a URL")
        !url.startsWith("http://", true) && !url.startsWith("https://", true) ->
          Refused(PrototypeMediaError.BLOCKED_EGRESS, "only an https URL is played")
        else -> Playable(url)
      }

    private fun file(id: String, files: PrototypeMediaUris) =
      files.find(id)?.let(::Playable) ?: missing("no uploaded media '$id'")

    private fun missing(note: String) = Refused(PrototypeMediaError.SOURCE_NOT_FOUND, note)

    private fun JsonObject.text(key: String): String? =
      (get(key) as? JsonPrimitive)?.takeIf { it.isString }?.contentOrNull
  }
}
