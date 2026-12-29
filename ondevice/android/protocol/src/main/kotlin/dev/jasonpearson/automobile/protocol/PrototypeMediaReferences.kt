package dev.jasonpearson.automobile.protocol

import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

/**
 * The asset ids a spec's players name: [media] are video, audio and caption files, [images] the
 * posters and queue artwork. They come from `videoPlayer` nodes, the declared `media.players` and
 * the `/data` arrays their queues point at. A `media:` id is the device's own and an id with a
 * `{placeholder}` is a template, so neither is a file somebody has to supply; a `url`, a `sample`
 * and a `data` source name no file at all.
 */
class PrototypeMediaReferences private constructor() {
  private val mediaIds = linkedSetOf<String>()
  private val imageIds = linkedSetOf<String>()
  val media: Set<String>
    get() = mediaIds

  val images: Set<String>
    get() = imageIds

  private fun source(value: JsonElement?) = add((value as? JsonObject)?.get("asset"), mediaIds)

  private fun node(node: JsonObject) {
    if (string(node["type"]) != "videoPlayer") return
    add(node["poster"], imageIds)
    source(node["source"])
    for (caption in (node["captions"] as? JsonArray).orEmpty()) source(
      (caption as? JsonObject)?.get("source"),
    )
  }

  private fun players(spec: JsonObject) {
    val players = (spec["media"] as? JsonObject)?.get("players") as? JsonObject ?: return
    for (player in players.values) {
      if (player !is JsonObject) continue
      source(player["source"])
      val pointer = string(player["queue"])?.takeIf { it.startsWith("/data/") } ?: continue
      val items = PrototypeDataPointer.resolve(spec["data"], pointer.removePrefix("/data"))
      for (item in (items as? JsonArray).orEmpty()) {
        source((item as? JsonObject)?.get("source"))
        add((item as? JsonObject)?.get("artwork"), imageIds)
      }
    }
  }

  companion object {
    private val PLACEHOLDER = Regex("""\{[^{}]+\}""")

    /** The references of a validated [spec]. */
    fun of(spec: JsonObject): PrototypeMediaReferences {
      val references = PrototypeMediaReferences()
      PrototypeBundleSpec.nodes(spec).forEach(references::node)
      references.players(spec)
      return references
    }

    /** Whether [id] is a file the sender supplies. */
    internal fun isSupplied(id: String): Boolean =
      !PrototypeAssetContract.isMediaId(id) && !PLACEHOLDER.containsMatchIn(id)

    private fun add(value: JsonElement?, ids: MutableSet<String>) {
      string(value)?.takeIf(::isSupplied)?.let(ids::add)
    }

    private fun string(value: JsonElement?): String? =
      (value as? JsonPrimitive)?.takeIf { it.isString }?.content
  }
}
