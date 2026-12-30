package dev.jasonpearson.automobile.protocol

import java.io.ByteArrayOutputStream
import java.io.File
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.Base64
import kotlinx.serialization.json.*

internal object PrototypeBundleCorpus {
  data class Case(val value: JsonObject, private val archive: () -> ByteArray) {
    /** Decoded once for a small case; a recipe's archive is large, so each read builds it. */
    val bytes: ByteArray
      get() = archive()

    val name = value.getValue("name").jsonPrimitive.content
    val accepted = value.getValue("expect").jsonPrimitive.content == "accept"
  }

  val root: JsonObject by lazy {
    val relative = "test/fixtures/prototype-bundle/corpus.json"
    val file =
      sequenceOf(File(relative), File("../$relative"), File("../../$relative")).first { it.isFile }
    Json.parseToJsonElement(file.readText()).jsonObject
  }
  val cases: List<Case> by lazy {
    root
      .getValue("cases")
      .jsonArray
      .map { it.jsonObject }
      .map { case ->
        val recipe = case["recipe"]?.jsonObject
        if (recipe != null) Case(case) { build(recipe) }
        else decode(case.getValue("bundleBase64")).let { bytes -> Case(case) { bytes } }
      }
  }

  /**
   * The stored zip a recipe describes (`scripts/bundle-media-corpus.py`): each entry is a head, a
   * fill and a tail.
   */
  private fun build(recipe: JsonObject): ByteArray {
    val entries = recipe.getValue("entries").jsonArray.map { it.jsonObject }
    val local = ByteArrayOutputStream(entries.sumOf { number(it, "size") + 200 }.toInt())
    val central = ByteArrayOutputStream()
    for (entry in entries) {
      val name = entry.getValue("name").jsonPrimitive.content.toByteArray()
      val size = number(entry, "size").toInt()
      val head = decode(entry.getValue("headBase64"))
      val tail = decode(entry.getValue("tailBase64"))
      val offset = local.size()
      val fields: ByteBuffer.(Int) -> Unit = { at ->
        putShort(at, 20)
        putShort(at + 8, 0x21)
        putInt(at + 10, number(entry, "crc32").toInt())
        putInt(at + 14, size)
        putInt(at + 18, size)
        putShort(at + 22, name.size.toShort())
      }
      local.write(
        header(30) {
          putInt(0, 0x04034b50)
          fields(4)
        },
      )
      local.write(name)
      local.write(head)
      val fill = ByteArray(PrototypeContent.CHUNK_BYTES) { number(entry, "fill").toByte() }
      var left = size - head.size - tail.size
      while (left > 0) {
        local.write(fill, 0, minOf(left, fill.size))
        left -= fill.size
      }
      local.write(tail)
      central.write(
        header(46) {
          putInt(0, 0x02014b50)
          putShort(4, 20)
          fields(6)
          putInt(42, offset)
        },
      )
      central.write(name)
    }
    val directory = local.size()
    central.writeTo(local)
    local.write(
      header(22) {
        putInt(0, 0x06054b50)
        putShort(8, entries.size.toShort())
        putShort(10, entries.size.toShort())
        putInt(12, central.size())
        putInt(16, directory)
      },
    )
    return local.toByteArray()
  }

  private fun number(value: JsonObject, key: String): Long = value.getValue(key).jsonPrimitive.long

  private fun header(size: Int, fill: ByteBuffer.() -> Unit): ByteArray =
    ByteBuffer.allocate(size).order(ByteOrder.LITTLE_ENDIAN).apply(fill).array()

  fun decode(value: JsonElement): ByteArray =
    Base64.getDecoder().decode(value.jsonPrimitive.content)

  fun input(value: JsonObject): PrototypeBundleExportInput {
    fun assets(key: String): Map<String, PrototypeBundleAsset> =
      value.getValue(key).jsonArray.associate {
        val obj = it.jsonObject
        obj.getValue("id").jsonPrimitive.content to
          PrototypeBundleAsset(
            obj.getValue("mediaType").jsonPrimitive.content,
            decode(obj.getValue("base64")),
          )
      }
    val images = assets("assets")
    val fonts = assets("fonts")
    val media =
      if ("media" in value) {
        assets("media").mapValues {
          PrototypeMediaAsset(it.value.mediaType, PrototypeContent.of(it.value.bytes))
        }
      } else emptyMap()
    return PrototypeBundleExportInput(
      decode(value.getValue("specBase64")),
      images::get,
      fonts::get,
      media::get,
    )
  }
}
