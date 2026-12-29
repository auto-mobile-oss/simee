package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.media.ExifInterface
import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.shadows.ShadowBitmapFactory

/** What the device reads from a host's file before it becomes an item (#4055). */
@RunWith(RobolectricTestRunner::class)
class AndroidPrototypeMediaProbeTest {
  @get:Rule val folder = TemporaryFolder()
  private val probe = AndroidPrototypeMediaProbe()

  private fun jpeg(width: Int, height: Int, orientation: Int): File {
    val file = folder.newFile("$width-$orientation.jpg")
    val bitmap = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888)
    file.outputStream().use { bitmap.compress(Bitmap.CompressFormat.JPEG, 90, it) }
    ExifInterface(file.path).apply {
      setAttribute(ExifInterface.TAG_ORIENTATION, orientation.toString())
      saveAttributes()
    }
    return file
  }

  @Test
  fun `a turned photo reports the size it is drawn at, and so does its thumbnail`() {
    val facts = checkNotNull(probe.read(jpeg(1200, 600, 6), PrototypeMediaKind.IMAGE))
    assertEquals(600 to 1200, facts.width to facts.height)
    val thumbnail = checkNotNull(facts.thumbnail)
    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeByteArray(thumbnail, 0, thumbnail.size, bounds)
    assertEquals(256 to 512, bounds.outWidth to bounds.outHeight)
    val upright = checkNotNull(probe.read(jpeg(40, 20, 1), PrototypeMediaKind.IMAGE))
    assertEquals(40 to 20, upright.width to upright.height)
  }

  @Test
  fun `an image that isn't one has no facts, and an unreadable video still has an item`() {
    // Robolectric otherwise makes a bitmap up for bytes that are no image.
    ShadowBitmapFactory.setAllowInvalidImageData(false)
    val broken = folder.newFile().apply { writeBytes(byteArrayOf(1, 2, 3)) }
    assertNull(probe.read(broken, PrototypeMediaKind.IMAGE))
    assertNotNull(probe.read(broken, PrototypeMediaKind.VIDEO))
  }
}
