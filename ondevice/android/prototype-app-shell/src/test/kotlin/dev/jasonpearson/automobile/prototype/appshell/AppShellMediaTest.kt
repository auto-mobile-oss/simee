package dev.jasonpearson.automobile.prototype.appshell

import dev.jasonpearson.automobile.ctrlproxy.prototype.InternalAutoMobilePrototypeApi
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMediaFacts
import java.io.File
import java.net.URI
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment

/** What a stamped app keeps of a voice note, and for how long (#5704). */
@OptIn(InternalAutoMobilePrototypeApi::class)
@RunWith(RobolectricTestRunner::class)
class AppShellMediaTest {
  @get:Rule val folder = TemporaryFolder()

  private fun media() = AppShellMedia(folder.root) { _, _ -> PrototypeMediaFacts(durationMs = 40) }

  private suspend fun AppShellMedia.record(wanted: Boolean = true) =
    keep(recordings.create().apply { writeBytes(byteArrayOf(1, 2, 3)) }, 50, "note") { wanted }

  private fun files() = folder.root.walk().filter { it.isFile }.toList()

  @Test
  fun `a recording can be played by its id, and is no picture`() = runTest {
    val media = media()
    val item = checkNotNull(media.record())
    assertEquals(item, media.lookup(item.id))
    assertEquals("audio/mp4" to 40L, item.mimeType to item.durationMs)
    val uris = appShellMediaFiles(RuntimeEnvironment.getApplication().assets, media)
    val uri = URI(checkNotNull(uris.find(item.id)))
    assertEquals("file", uri.scheme)
    assertArrayEquals(byteArrayOf(1, 2, 3), File(uri.path).readBytes())
    assertNull(uris.find("media:other"))
    assertNull(media.image(item.id))
  }

  @Test
  fun `a recording goes with its prototype, and one that comes too late isn't kept`() = runTest {
    val media = media()
    val item = checkNotNull(media.record())
    media.clear()
    assertNull(media.lookup(item.id))
    assertNull(media.record(wanted = false))
    assertEquals(emptyList<File>(), files())
    assertNotNull("the next one records again", media.record())
  }

  @Test
  fun `what an earlier process left goes at the start`() = runTest {
    val before = media()
    val item = checkNotNull(before.record())
    val unfinished = before.recordings.create()
    val after = media()
    assertFalse(unfinished.exists())
    assertNull(after.lookup(item.id))
    assertEquals(emptyList<File>(), files())
  }
}
