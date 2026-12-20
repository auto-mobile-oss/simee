package dev.jasonpearson.automobile.prototype.map.maplibre

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PlainMapStyleTest {
  private val style = Json.parseToJsonElement(PlainMapStyle.json).jsonObject

  @Test
  fun `the style is a version 8 style with one background layer and no source`() {
    assertEquals("8", style.getValue("version").jsonPrimitive.content)
    assertTrue(style.getValue("sources").jsonObject.isEmpty())
    val layer = style.getValue("layers").jsonArray.single().jsonObject
    assertEquals("background", layer.getValue("type").jsonPrimitive.content)
    assertEquals(
      PlainMapStyle.BACKGROUND,
      layer.getValue("paint").jsonObject.getValue("background-color").jsonPrimitive.content,
    )
  }

  @Test
  fun `the style names no url, no sprite, no glyphs and no tile source`() {
    // A style that fetches anything names a URL somewhere; this one has none, so it asks for
    // nothing, and no tile source or key is bundled.
    assertFalse("://" in PlainMapStyle.json)
    for (key in listOf("sprite", "glyphs", "tiles", "url", "data", "bundle")) {
      assertFalse("the style has a $key", hasKey(style, key))
    }
  }

  private fun hasKey(element: Any?, key: String): Boolean =
    when (element) {
      is JsonObject -> key in element || element.values.any { hasKey(it, key) }
      is kotlinx.serialization.json.JsonArray -> element.any { hasKey(it, key) }
      is JsonPrimitive -> false
      else -> false
    }
}
