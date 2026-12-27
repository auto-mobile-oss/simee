package dev.jasonpearson.automobile.protocol

import java.nio.file.Files
import java.security.MessageDigest
import java.util.Base64
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject

/** How host files become device media items (#4055), and how a spec's bindings find them. */
class PrototypeDeviceMediaTest {
  private val directory = Files.createTempDirectory("device-media").toFile()
  private val receiver =
    PrototypeMediaUploadReceiver(
      DirectoryPrototypeMediaFiles(directory),
      decodeBase64 = Base64.getDecoder()::decode,
    )
  private val png =
    byteArrayOf(0x89.toByte(), 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a) + ByteArray(20) { 3 }

  private fun sha256(bytes: ByteArray) =
    MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }

  private fun code(result: PrototypeMediaResult) =
    (result as? PrototypeMediaResult.Rejected)?.reason?.code

  private fun begin(mimeType: String, bytes: ByteArray, item: Boolean) =
    receiver.begin("up", mimeType, bytes.size.toLong(), sha256(bytes), item)

  @Test
  fun `an image travels in chunks only as an item, and only with its own signature`() {
    assertEquals("unsupported_mime_type", code(begin("image/png", png, item = false)))
    assertEquals("unsupported_mime_type", code(begin("image/gif", png, item = true)))
    assertIs<PrototypeMediaResult.Accepted>(begin("image/png", png, item = true))
    receiver.chunk("up", 0, png)
    assertIs<PrototypeMediaResult.Stored>(receiver.commit("up"))
    assertIs<PrototypeMediaResult.Accepted>(begin("image/webp", png, item = true))
    assertEquals("content_mismatch", code(receiver.chunk("up", 0, png)))
    assertEquals(
      "too_large",
      code(receiver.begin("big", "image/jpeg", 32L * 1024 * 1024 + 1, "a".repeat(64), true)),
    )
  }

  @Test
  fun `a taken upload is the caller's and survives the receiver's cleanup`() {
    begin("image/png", png, item = true)
    receiver.chunk("up", 0, png)
    assertNull(receiver.take("up"))
    receiver.commit("up")
    val taken = assertNotNull(receiver.take("up"))
    assertEquals("image/png", taken.info.mimeType)
    assertNull(receiver.lookup("up"))
    assertNull(receiver.take("up"))
    receiver.clear()
    assertContentEquals(png, taken.file.readBytes())
  }

  private fun resolve(root: String, data: String): JsonObject =
    PrototypeDataResolver.resolveRoot(
      Json.parseToJsonElement(root).jsonObject,
      Json.parseToJsonElement(data).jsonObject,
    )

  @Test
  fun `a binding becomes the item its pointer names`() {
    val image = """{"type":"image","asset":{"data":"/photo/asset"}}"""
    assertEquals(
      """{"type":"image","asset":"media:1"}""",
      resolve(image, """{"photo":{"asset":"media:1"}}""").toString(),
    )
    // Nothing there yet, the object rather than its id, or an id the device never minted.
    for (data in listOf("{}", """{"photo":"media:1"}""", """{"photo":{"asset":"hero"}}""")) {
      assertEquals(image, resolve(image, data).toString())
    }
    val tabs =
      """{"type":"tabBar","items":[{"label":"Me","image":{"data":"/me"}},{"label":"All","image":"a"}]}"""
    assertEquals(
      """[{"label":"Me","image":"media:2/thumb"},{"label":"All","image":"a"}]""",
      resolve(tabs, """{"me":"media:2/thumb"}""").getValue("items").jsonArray.toString(),
    )
  }

  @Test
  fun `the spec's own resolution sees a tree whose only binding is an item`() {
    val spec =
      PrototypeSpecValidator.json.decodeFromString<PrototypeSpec>(
        """{"id":"p","window":{"placement":{"type":"fullscreen"}},"data":{"photo":"media:1"},
          "root":{"type":"column","children":[{"type":"image","asset":{"data":"/photo"}}]}}""",
      )
    val root = PrototypeDataResolver.resolve(spec).root
    val text = PrototypeSpecValidator.json.encodeToString(PrototypeNode.serializer(), root)
    assertTrue("\"asset\":\"media:1\"" in text, text)
  }

  @Test
  fun `requests that carry a file name or bytes don't print them`() {
    val request = PutPrototypeMediaItem("r", "draft", "up", "my-passport.png")
    assertTrue("passport" !in request.toString())
  }
}
