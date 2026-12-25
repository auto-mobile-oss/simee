package dev.jasonpearson.automobile.protocol

import dev.jasonpearson.automobile.protocol.PrototypeSpecInput.canonicalString
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.doubleOrNull

internal object PrototypeValidationPaths {
  fun fail(path: String, message: String) = PrototypeSpecError(path.ifEmpty { "$" }, message)

  /**
   * The contract's `pathKey` pattern, by hand: [keyPath] asks for every key it visits, and on
   * Android each regular expression match allocates a native matcher (#4717).
   */
  fun isPathKey(key: String): Boolean =
    key.isNotEmpty() &&
      key[0] !in '0'..'9' &&
      key.all { it in 'a'..'z' || it in 'A'..'Z' || it in '0'..'9' || it == '_' }

  fun keyPath(path: String, key: String): String =
    if (isPathKey(key)) {
      if (path.isEmpty()) key else "$path.$key"
    } else "${path.ifEmpty { "$" }}[${canonicalString(key)}]"

  fun JsonObject.flag(key: String): Boolean = (get(key) as? JsonPrimitive)?.booleanOrNull == true

  fun JsonObject.number(key: String, fallback: Double): Double =
    (get(key) as? JsonPrimitive)?.doubleOrNull ?: fallback

  fun JsonObject.text(key: String): String? =
    (get(key) as? JsonPrimitive)?.takeIf { it.isString }?.content
}
