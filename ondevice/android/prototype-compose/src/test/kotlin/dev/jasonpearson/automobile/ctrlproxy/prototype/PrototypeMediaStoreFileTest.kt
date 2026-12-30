package dev.jasonpearson.automobile.ctrlproxy.prototype

import java.io.File
import java.io.IOException
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

/** Items whose bytes are already on disk (#4055). */
class PrototypeMediaStoreFileTest {
  @get:Rule val folder = TemporaryFolder()
  private var failAdopt = false

  private inner class Files(private val root: File) : PrototypeAssetFiles {
    override fun write(name: String, bytes: ByteArray) = File(root, name).writeBytes(bytes)

    override fun read(name: String): ByteArray? = File(root, name).takeIf { it.isFile }?.readBytes()

    override fun adopt(name: String, source: File) {
      if (failAdopt || !source.renameTo(File(root, name))) throw IOException("fake adopt failure")
    }

    override fun delete(name: String) {
      File(root, name).delete()
    }

    override fun deleteAll() = root.listFiles().orEmpty().forEach { it.delete() }

    override fun file(name: String) = File(root, name)
  }

  private val root by lazy { folder.newFolder("items") }

  private fun store(limits: PrototypeMediaLimits = PrototypeMediaLimits()) =
    DefaultPrototypeMediaStore(Files(root), { "one" }, { "2026-12-26T00:00:00Z" }, limits)

  private fun upload(size: Int) = folder.newFile().apply { writeBytes(ByteArray(size) { 5 }) }

  private fun put(store: PrototypeMediaStore, file: File) =
    store.putFile(
      PrototypeMediaKind.VIDEO,
      "video/mp4",
      file,
      PrototypeMediaSource.INJECTED,
      width = 16,
      height = 9,
      durationMs = 100,
      name = "clip.mp4",
      thumbnail = byteArrayOf(1),
    )

  @Test
  fun `a file moves in whole and its item says what it is`() {
    val store = store()
    val file = upload(9)
    val item = (put(store, file) as PrototypeMediaPutResult.Stored).item
    assertFalse(file.exists())
    assertEquals(
      """{"asset":"media:one","kind":"video","mimeType":"video/mp4","width":16,"height":9,""" +
        """"bytes":9,"durationMs":100,"name":"clip.mp4","source":"injected",""" +
        """"createdAt":"2026-12-26T00:00:00Z","thumbnail":"media:one/thumb"}""",
      item.toJson().toString(),
    )
    assertArrayEquals(ByteArray(9) { 5 }, store.file(item.id)?.readBytes())
    assertArrayEquals(byteArrayOf(1), store.file("media:one/thumb")?.readBytes())
    store.remove(item.id)
    assertTrue(root.list().orEmpty().isEmpty())
  }

  @Test
  fun `a rejected file stays the caller's and leaves nothing behind`() {
    val file = upload(9)
    val limited = put(store(PrototypeMediaLimits(maxVideoBytes = 8)), file)
    assertEquals(
      PrototypeMediaRejection.MEDIA_LIMIT,
      (limited as PrototypeMediaPutResult.Rejected).reason,
    )
    failAdopt = true
    val failed = put(store(), file)
    assertEquals(
      PrototypeMediaRejection.STORAGE_FAILURE,
      (failed as PrototypeMediaPutResult.Rejected).reason,
    )
    assertTrue(file.exists())
    assertTrue(root.list().orEmpty().isEmpty())
  }
}
