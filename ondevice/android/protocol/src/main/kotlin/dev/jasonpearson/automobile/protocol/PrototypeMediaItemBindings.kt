package dev.jasonpearson.automobile.protocol

import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

/**
 * Device media items (#14192): an `image` `asset`, or a tab item `image`, of the form `{data:
 * "/pointer"}` names a device media item held in `/data`. The spec-language gate
 * `prototype_platform_media_items_v1` covers it; it is not a platform module.
 */
internal object PrototypeMediaItemBindings {
  fun usedBy(node: JsonObject): Boolean =
    (node["type"]?.let { (it as? JsonPrimitive)?.content } == "image" && bound(node["asset"])) ||
      (node["items"] as? JsonArray).orEmpty().any { bound((it as? JsonObject)?.get("image")) }

  /**
   * [node] with each binding replaced by the item id its pointer names in [data] (#4055). A pointer
   * to anything else keeps its binding, which draws the placeholder: only the device mints these
   * ids, so an uploaded asset's id does not stand for one.
   */
  fun resolve(node: JsonObject, data: JsonObject?): JsonObject {
    if (!usedBy(node)) return node
    val fields = node.toMutableMap()
    if (node["type"] == JsonPrimitive("image")) {
      itemId(node["asset"], data)?.let { fields["asset"] = it }
    }
    (node["items"] as? JsonArray)?.let { items ->
      fields["items"] =
        JsonArray(
          items.map { item ->
            val entry = item as? JsonObject
            itemId(entry?.get("image"), data)?.let { JsonObject(entry.orEmpty() + ("image" to it)) }
              ?: item
          },
        )
    }
    return JsonObject(fields)
  }

  private fun itemId(value: JsonElement?, data: JsonObject?): JsonPrimitive? {
    val pointer = ((value as? JsonObject)?.get("data") as? JsonPrimitive)?.content ?: return null
    val id = PrototypeDataPointer.resolve(data, pointer) as? JsonPrimitive ?: return null
    return id.takeIf { it.isString && PrototypeAssetContract.isMediaId(it.content) }
  }

  private fun bound(value: JsonElement?) = (value as? JsonObject)?.containsKey("data") == true
}
