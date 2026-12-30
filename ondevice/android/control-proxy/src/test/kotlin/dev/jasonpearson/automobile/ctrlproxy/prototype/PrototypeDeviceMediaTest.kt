package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.*
import dev.jasonpearson.automobile.prototype.PrototypePlatform as Platform
import java.io.File
import java.util.Base64
import kotlin.coroutines.EmptyCoroutineContext
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.*
import kotlinx.serialization.json.*
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

/** A host's files as device media items (#4055), from the upload to `/data` and the dismissal. */
@OptIn(ExperimentalCoroutinesApi::class)
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [30])
class PrototypeDeviceMediaTest {
  @get:Rule val folder = TemporaryFolder()
  private val json = Json { ignoreUnknownKeys = true }

  private class Reply(val ok: Boolean, val text: String?, val items: List<JsonObject> = listOf())

  private val replies = mutableListOf<Reply>()
  private val chunks = mutableListOf<Pair<ByteArray, Long>>()
  private val removed = mutableListOf<String>()
  private val sink =
    object : PrototypeResultSink {
      override suspend fun send(requestId: String?, success: Boolean, error: String?) {
        replies += Reply(success, error)
      }

      override suspend fun sendMediaRefusal(requestId: String?, code: String, error: String) {
        replies += Reply(false, code)
      }

      override suspend fun sendMediaItems(requestId: String?, items: List<JsonObject>) {
        replies += Reply(true, null, items)
      }

      override suspend fun sendMediaChunk(requestId: String?, dataBase64: String, size: Long) {
        chunks += Base64.getDecoder().decode(dataBase64) to size
      }
    }
  private var nextId = 0
  private val itemRoot by lazy { folder.newFolder("items") }
  private val store by lazy {
    DefaultPrototypeMediaStore(
      PrototypeAssetDirectory(itemRoot),
      newId = { "item-${++nextId}" },
      clock = { "2026-12-26T00:00:00Z" },
    )
  }
  private val media by lazy {
    PrototypeDeviceMedia(
      store,
      { _, kind ->
        when (kind) {
          PrototypeMediaKind.IMAGE -> PrototypeMediaFacts(2, 3, thumbnail = byteArrayOf(9))
          else -> PrototypeMediaFacts(durationMs = 40)
        }
      },
      removed::addAll,
    )
  }
  private val host = FakePrototypeHost()

  private fun TestScope.controller() =
    PrototypeController(
      host,
      sink,
      clock = { testScheduler.currentTime },
      lifecycle = PrototypeLifecycle(FakePrototypeTimer(), 500),
      departedMedia = media::departed,
      requestScope = backgroundScope,
      hostFactory = { FakePrototypeHost() },
      platform = Platform(PrototypeInjectedMediaModule.all(media::lookup)),
    )

  private fun items(controller: PrototypeController) =
    PrototypeMediaItemController(
      media,
      { id ->
        uploads.remove(id)?.let { (mime, bytes) ->
          val file = folder.newFile().apply { writeBytes(bytes) }
          PrototypeTakenMedia(PrototypeMediaInfo(id, mime, bytes.size.toLong(), file.name), file)
        }
      },
      { id, block -> controller.whileShown(id, block) },
      sink,
      { Base64.getEncoder().encodeToString(it) },
      EmptyCoroutineContext,
    )

  private val uploads = mutableMapOf<String, Pair<String, ByteArray>>()

  private suspend fun PrototypeMediaItemController.inject(
    prototype: String = "draft",
    mimeType: String = "image/png",
    bytes: ByteArray = byteArrayOf(1, 2, 3),
  ): Reply {
    uploads["up"] = mimeType to bytes
    put("p", prototype, "up", "a.png")
    return replies.last()
  }

  private fun spec(id: String = "draft", pick: String = """"media":{"value":"images"}""") =
    json.decodeFromString<PrototypeSpec>(
      """{"id":"$id","window":{"placement":{"type":"fullscreen"}},"data":{},
        "requires":{"platform":["mediaLibrary","camera"]},"root":{"type":"column","children":[
        {"type":"button","id":"pick","label":"Pick","onTap":[
          {"type":"platform","call":"mediaLibrary.pick","args":{$pick},"into":"/data/picked"}]},
        {"type":"button","id":"shoot","label":"Shoot","onTap":[
          {"type":"platform","call":"camera.capture","args":{"media":{"value":"video"}},"into":"/data/shot"}]}]}}""",
    )

  private fun outcome(vararg ids: String) =
    Json.parseToJsonElement(
        """{"result":{"media":[${ids.joinToString { "\"$it\"" }}]}}""",
      )
      .jsonObject

  private suspend fun TestScope.tap(controller: PrototypeController, node: String) {
    val runtime = checkNotNull(controller.activeRuntime)
    val button =
      (runtime.current.spec.root as PrototypeColumnNode).children.first { it.id == node }
    controller.interact(runtime, PrototypeInteraction.Tap(checkNotNull(button.onTap)))
    runCurrent()
  }

  private suspend fun PrototypeController.shown(spec: PrototypeSpec, replaceOthers: Boolean = true) {
    show(null, spec, replaceOthers = replaceOthers)
    assertTrue(replies.last().text.orEmpty(), replies.last().ok)
  }

  private fun PrototypeController.data(key: String) =
    checkNotNull(activeRuntime).current.spec.data?.get(key)

  @Test
  fun `a pick gets one item, or a list when it asked for more`() = runTest {
    val controller = controller()
    val items = items(controller)
    controller.shown(spec())
    val one = items.inject().items.single()
    assertEquals("injected", one.getValue("source").jsonPrimitive.content)
    controller.queueCallOutcome(null, "draft", "mediaLibrary.pick", outcome("media:item-1"))
    assertTrue(replies.last().text.orEmpty(), replies.last().ok)
    tap(controller, "pick")
    assertEquals(one, controller.data("picked"))

    controller.shown(spec(pick = """"media":{"value":"imagesAndVideos"},"maxItems":{"value":3}"""))
    // The same prototype keeps what it was given.
    items.list(null, "draft")
    assertEquals(listOf(one), replies.last().items)
    val two = items.inject(mimeType = "video/mp4").items.single()
    controller.queueCallOutcome(
      null,
      "draft",
      "mediaLibrary.pick",
      outcome("media:item-1", "media:item-2"),
    )
    tap(controller, "pick")
    assertEquals(JsonArray(listOf(one, two)), controller.data("picked"))
    // A single file still comes as a list: the call decides the shape, not the count.
    controller.queueCallOutcome(null, "draft", "mediaLibrary.pick", outcome("media:item-2"))
    tap(controller, "pick")
    assertEquals(JsonArray(listOf(two)), controller.data("picked"))
  }

  @Test
  fun `an answer the call didn't ask for fails it and writes nothing`() = runTest {
    val controller = controller()
    val items = items(controller)
    controller.shown(spec())
    items.inject()
    items.inject()
    items.inject(mimeType = "video/mp4")
    for ((ids, want) in
      listOf(
        arrayOf("media:item-1", "media:item-2") to "takes at most 1",
        arrayOf("media:item-3") to "isn't images",
      )) {
      controller.queueCallOutcome(null, "draft", "mediaLibrary.pick", outcome(*ids))
      tap(controller, "pick")
      assertNull(controller.data("picked"))
      val meta = checkNotNull(controller.activeRuntime).current.spec.data.toString()
      assertTrue(meta, want in meta && "platform_error" in meta)
    }
    controller.queueCallOutcome(null, "draft", "camera.capture", outcome("media:item-3"))
    tap(controller, "shoot")
    assertEquals(
      "media:item-3",
      controller.data("shot")?.jsonObject?.get("asset")?.jsonPrimitive?.content,
    )
  }

  @Test
  fun `a queued result names items that are here`() = runTest {
    val controller = controller()
    val items = items(controller)
    controller.shown(spec())
    items.inject()
    items.inject()
    for ((call, result) in
      listOf(
        "mediaLibrary.pick" to outcome(),
        "mediaLibrary.pick" to outcome("media:made-up"),
        "mediaLibrary.pick" to outcome("hero"),
        "mediaLibrary.pick" to buildJsonObject { put("result", "media:item-1") },
        "camera.capture" to outcome("media:item-1", "media:item-2"),
        "camera.takePhoto" to outcome("media:item-1"),
      )) {
      controller.queueCallOutcome(null, "draft", call, result)
      assertFalse("$call $result", replies.last().ok)
    }
    val cancel = Json.parseToJsonElement("""{"error":{"code":"cancelled"}}""").jsonObject
    controller.queueCallOutcome(null, "draft", "camera.capture", cancel)
    assertTrue(replies.last().ok)
  }

  @Test
  fun `a call nobody answered is unavailable`() = runTest {
    val controller = controller()
    controller.shown(spec())
    tap(controller, "pick")
    val data = checkNotNull(controller.activeRuntime).current.spec.data.toString()
    assertTrue(data, "unavailable" in data)
  }

  @Test
  fun `items come back byte for byte, thumbnails too, and only to their prototype`() = runTest {
    val controller = controller()
    val items = items(controller)
    controller.shown(spec())
    val bytes = ByteArray(1024 * 1024 + 7) { it.toByte() }
    items.inject(bytes = bytes)
    items.read(null, "draft", "media:item-1", 0)
    items.read(null, "draft", "media:item-1", chunks.last().first.size.toLong())
    assertArrayEquals(bytes, chunks[0].first + chunks[1].first)
    assertEquals(listOf(bytes.size.toLong(), bytes.size.toLong()), chunks.map { it.second })
    items.read(null, "draft", "media:item-1/thumb", 0)
    assertArrayEquals(byteArrayOf(9), chunks.last().first)

    controller.shown(spec("other"), replaceOthers = false)
    items.read(null, "other", "media:item-1", 0)
    assertEquals("unknown_item", replies.last().text)
    items.remove(null, "other", listOf("media:item-1"))
    items.list(null, "draft")
    assertEquals(1, replies.last().items.size)
    items.list(null, "gone")
    assertEquals("unknown_prototype", replies.last().text)
  }

  @Test
  fun `an item is refused without a shown prototype or a committed upload`() = runTest {
    val controller = controller()
    val items = items(controller)
    assertEquals("unknown_prototype", items.inject().text)
    controller.shown(spec())
    items.put(null, "draft", "never", null)
    assertEquals("unknown_upload", replies.last().text)
    assertEquals("unsupported_mime_type", items.inject(mimeType = "text/vtt").text)
    assertTrue(store.list().isEmpty())
    assertTrue(itemRoot.list().orEmpty().isEmpty())
  }

  @Test
  fun `a dismissal drops its own items once its window is gone`() = runTest {
    val controller = controller()
    val items = items(controller)
    controller.shown(spec())
    items.inject()
    val exits = checkNotNull(host.requests.last().exitResources)
    val window = Any()
    exits.retain(window)
    controller.dismiss(null, "draft", null)
    runCurrent()
    // The window on its way out still draws the picture.
    assertNotNull(store.lookup("media:item-1"))
    // A new prototype of the same id has its own items, and the old cleanup leaves them.
    controller.shown(spec())
    items.list(null, "draft")
    assertTrue(replies.last().items.isEmpty())
    items.inject()
    exits.release(window)
    runCurrent()
    assertEquals(listOf("media:item-2"), store.list().map { it.id })
    assertEquals(listOf("media:item-1", "media:item-1/thumb"), removed)
    assertEquals(2, itemRoot.list().orEmpty().size)

    // Replaced by another id: the same.
    controller.shown(spec("other"))
    runCurrent()
    assertTrue(store.list().isEmpty())
  }

  @Test
  fun `the image source answers for items and leaves uploads alone`() = runTest {
    val controller = controller()
    val items = items(controller)
    controller.shown(spec())
    items.inject()
    items.inject(mimeType = "video/mp4")
    val assets = PrototypeAssetStore(FakePrototypeAssetFiles())
    assets.put("hero", "image/png", PrototypeAssetBytes.png())
    val source = PrototypeMediaAssetSource(assets, store)
    assertEquals("image/png", source.lookup("media:item-1")?.mimeType)
    assertArrayEquals(byteArrayOf(1, 2, 3), source.read("media:item-1"))
    assertEquals("image/jpeg", source.lookup("media:item-1/thumb")?.mimeType)
    // A video is no picture, and this one has no first frame.
    assertNull(source.lookup("media:item-2"))
    assertNull(source.lookup("media:item-2/thumb"))
    assertNull(source.lookup("media:nope"))
    assertNotNull(source.lookup("hero"))
  }

  @Test
  fun `a player finds a picked video, and no picture`() = runTest {
    val controller = controller()
    val items = items(controller)
    controller.shown(spec())
    items.inject()
    items.inject(mimeType = "video/mp4", bytes = byteArrayOf(4, 5))
    val uri = requireNotNull(media.playableUri("media:item-2"))
    assertArrayEquals(byteArrayOf(4, 5), File(java.net.URI(uri)).readBytes())
    listOf("media:item-1", "media:item-1/thumb", "media:nope").forEach {
      assertNull(it, media.playableUri(it))
    }
    media.remove("draft", listOf("media:item-2"))
    assertNull(media.playableUri("media:item-2"))
  }

  @Test
  fun `a cameraPreview is refused, since nothing here has a live camera`() = runTest {
    val controller = controller()
    val preview =
      json.decodeFromString<PrototypeSpec>(
        """{"id":"cam","window":{"placement":{"type":"fullscreen"}},
          "requires":{"platform":["camera"],"permissions":[{"name":"camera","purpose":"Scan"}]},
          "root":{"type":"column","children":[{"type":"cameraPreview","id":"view"}]}}""",
      )
    controller.show(null, preview)
    assertTrue(replies.last().text.orEmpty(), "live camera" in replies.last().text.orEmpty())
  }

  @Test
  fun `leftovers of an earlier process go at the start`() {
    File(itemRoot, "asset-0").writeBytes(byteArrayOf(1))
    media.purgeLeftovers()
    assertTrue(itemRoot.list().orEmpty().isEmpty())
  }
}
