package dev.jasonpearson.automobile.prototype.video.media3

import android.content.Context
import android.net.Uri
import android.view.TextureView
import androidx.media3.datasource.DataSpec
import androidx.test.core.app.ApplicationProvider
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeVideoPlayer
import java.io.File
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner

/** The adapter without decoding: a JVM has no codecs, so playback itself is a device check. */
@RunWith(RobolectricTestRunner::class)
class Media3VideoPlayerTest {
  private val context = ApplicationProvider.getApplicationContext<Context>()

  private object Ignored : PrototypeVideoPlayer.Listener {
    override fun onChanged() = Unit

    override fun onEnded() = Unit

    override fun onError(code: String, note: String) = Unit
  }

  @Test
  fun `a new player is loading, paused and of unknown length`() {
    val player = Media3VideoPlayer(context, Ignored)
    player.load("file:///nowhere.mp4", startMs = 1500)
    assertEquals(PrototypeVideoPlayer.Phase.LOADING, player.phase)
    assertEquals(
      listOf(false, 1500L, -1L),
      listOf(player.playing, player.positionMs, player.durationMs),
    )
    assertNull(player.aspect)
    player.play()
    assertTrue(player.playing)
    player.release()
  }

  @Test
  fun `release gives up the view, and a second one does nothing`() {
    val player = Media3VideoPlayer(context, Ignored)
    val view = TextureView(context)
    player.show(view)
    assertTrue(view.surfaceTextureListener != null)
    player.release()
    assertNull(view.surfaceTextureListener)
    assertTrue(player.released)
    player.release()
    player.show(view)
    assertNull(view.surfaceTextureListener)
  }

  @Test
  fun `only files and packaged assets are read`() {
    val source = LocalMediaDataSource(context)
    for (url in
      listOf("https://example.com/a.mp4", "http://10.0.2.2/a.mp4", "content://a/b", "rtsp://a")) {
      assertThrows(url, RemoteMediaRefused::class.java) { source.open(DataSpec(Uri.parse(url))) }
    }
    val file = File.createTempFile("media", ".mp4").apply { writeBytes(byteArrayOf(1, 2, 3)) }
    assertEquals(3L, source.open(DataSpec(Uri.fromFile(file))))
    val read = ByteArray(3)
    assertEquals(3, source.read(read, 0, 3))
    assertArrayEquals(byteArrayOf(1, 2, 3), read)
    source.close()
    file.delete()
  }
}
