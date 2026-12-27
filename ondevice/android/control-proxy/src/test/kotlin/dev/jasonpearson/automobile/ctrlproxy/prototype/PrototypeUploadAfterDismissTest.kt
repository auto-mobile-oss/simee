package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.*
import dev.jasonpearson.automobile.protocol.PrototypeMediaLimits
import dev.jasonpearson.automobile.protocol.PrototypeMediaRejection
import dev.jasonpearson.automobile.protocol.PrototypeMediaResult
import java.security.MessageDigest
import java.util.Base64
import kotlin.coroutines.EmptyCoroutineContext
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

/**
 * What a host uploads while a dismissed prototype's window is still leaving belongs to the next
 * prototype (#5545): the delayed cleanup drops only what was there at the dismiss.
 */
@OptIn(ExperimentalCoroutinesApi::class)
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [30])
class PrototypeUploadAfterDismissTest {
  @get:Rule val folder = TemporaryFolder()

  private val worker = TestScope()
  private val host = FakePrototypeHost()
  private val images =
    PrototypeAssetStore(FakePrototypeAssetFiles(), PrototypeAssetLimits(maxCount = 2))
  private val receiver by lazy {
    PrototypeMediaUploadReceiver(
      DirectoryPrototypeMediaFiles(folder.root),
      PrototypeMediaLimits(maxCount = 2),
      decodeBase64 = { Base64.getDecoder().decode(it) },
    )
  }
  private val sink = PrototypeResultSink { _, success, error -> check(success) { error.orEmpty() } }
  private val media by lazy {
    PrototypeMediaUploadController(receiver, sink, io = EmptyCoroutineContext)
  }
  private val controller =
    PrototypeController(
      host,
      sink,
      lifecycle = PrototypeLifecycle(FakePrototypeTimer()),
      retireAssets = { retirePrototypeUploads(images, media) },
      requestScope = worker,
    )
  private val window = Any()

  private fun spec(vararg assets: String) =
    PrototypeSpec(
      "panel",
      PrototypeWindow(PrototypeFullscreenPlacement()),
      root =
        PrototypeColumnNode(
          children = assets.map { PrototypeImageNode(asset = PrototypeModeValue.Single(it)) }
        ),
    )

  private fun mp4(fill: Int) =
    byteArrayOf(0, 0, 0, 0x18) + "ftypisom".toByteArray() + ByteArray(40) { fill.toByte() }

  private suspend fun begin(id: String, bytes: ByteArray) {
    val sha256 =
      MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") {
        (it.toInt() and 0xff).toString(16).padStart(2, '0')
      }
    media.begin(null, id, "video/mp4", bytes.size.toLong(), sha256)
  }

  private suspend fun finish(id: String, bytes: ByteArray) {
    media.chunk(null, id, 0, Base64.getEncoder().encodeToString(bytes))
    media.commit(null, id)
  }

  private suspend fun upload(id: String, fill: Int = 1) {
    begin(id, mp4(fill))
    finish(id, mp4(fill))
  }

  private fun put(id: String, size: Int = 16) {
    val result = images.put(id, "image/png", PrototypeAssetBytes.png(size))
    check(result is PrototypeAssetPutResult.Stored) { result.toString() }
  }

  /** Shows [assets] and dismisses them; the window stays up until [exitEnds]. */
  private suspend fun showAndDismiss(vararg assets: String) {
    controller.show(null, spec(*assets))
    checkNotNull(host.requests.last().exitResources).retain(window)
    controller.dismiss(null, "panel", null)
  }

  private fun exitEnds() {
    checkNotNull(host.requests.last().exitResources).release(window)
    worker.runCurrent()
  }

  @Test
  fun `media begun and an image put before the exit ends are still there after it`() = runTest {
    upload("old-clip")
    put("old-pic")
    showAndDismiss("old-pic")
    begin("clip", mp4(2))
    put("pic")
    // The leaving window still reads its files.
    assertNotNull(images.read("old-pic"))
    assertEquals(true, receiver.file("old-clip")?.isFile)
    exitEnds()
    finish("clip", mp4(2))
    assertEquals(mp4(2).toList(), receiver.file("clip")?.readBytes()?.toList())
    assertEquals(listOf("pic"), images.ids())
    assertNull(receiver.lookup("old-clip"))
    assertEquals(1, folder.root.list()?.size)
  }

  @Test
  fun `an id uploaded again after the dismiss keeps its new bytes`() = runTest {
    upload("clip", fill = 1)
    put("pic", 16)
    showAndDismiss("pic")
    upload("clip", fill = 2)
    put("pic", 20)
    exitEnds()
    assertEquals(mp4(2).toList(), receiver.file("clip")?.readBytes()?.toList())
    assertEquals(20, images.read("pic")?.size)
  }

  @Test
  fun `an upload in flight at the dismiss goes with it`() = runTest {
    begin("clip", mp4(1))
    showAndDismiss()
    exitEnds()
    assertEquals(
      PrototypeMediaRejection.UNKNOWN_UPLOAD,
      (receiver.commit("clip") as PrototypeMediaResult.Rejected).reason,
    )
    assertEquals(0, folder.root.list()?.size)
  }

  @Test
  fun `files waiting for their window do not use up the next prototype's limits`() = runTest {
    listOf("a", "b").forEach {
      upload(it)
      put(it)
    }
    showAndDismiss("a", "b")
    listOf("c", "d").forEach {
      upload(it)
      put(it)
    }
    exitEnds()
    assertEquals(listOf("c", "d"), images.ids())
    assertEquals(2, folder.root.list()?.size)
  }

  @Test
  fun `a prototype shown before the exit ends keeps the old files it names, and only those`() =
    runTest {
      upload("old-clip")
      put("shared")
      put("old-pic")
      showAndDismiss("shared", "old-pic")
      put("pic")
      controller.show(null, spec("shared", "pic"))
      exitEnds()
      assertEquals(setOf("shared", "pic"), images.ids().toSet())
      assertNull(receiver.lookup("old-clip"))
    }

  @Test
  fun `a stopped service drops what arrived after the dismiss too`() = runTest {
    upload("old-clip")
    showAndDismiss()
    upload("clip")
    put("pic")
    controller.destroy()
    upload("later")
    worker.runCurrent()
    assertEquals(0, images.count)
    assertEquals(0, folder.root.list()?.size)
  }
}
