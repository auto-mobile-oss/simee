package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.media.MediaMetadataRetriever
import android.util.Log
import java.io.ByteArrayOutputStream
import java.io.File

/** [PrototypeMediaProbe] with the platform's decoders. Blocking; call it off the main thread. */
class AndroidPrototypeMediaProbe(
  private val decoder: BitmapPrototypeImageDecoder = BitmapPrototypeImageDecoder()
) : PrototypeMediaProbe {
  override fun read(file: File, kind: PrototypeMediaKind): PrototypeMediaFacts? =
    if (kind == PrototypeMediaKind.IMAGE) image(file) else track(file, kind)

  private fun image(file: File): PrototypeMediaFacts? {
    val target =
      PrototypeImageTarget(PrototypeDeviceMedia.THUMBNAIL_PX, PrototypeDeviceMedia.THUMBNAIL_PX)
    // The decoder the renderer uses, so an item it takes is one that can be drawn, turned as drawn.
    val image = decoder.probe(file.readBytes(), target) ?: return null
    return PrototypeMediaFacts(image.width, image.height, thumbnail = thumbnail(image.bitmap))
  }

  /** A codec this device lacks leaves the fields out: the item is still there to pull. */
  private fun track(file: File, kind: PrototypeMediaKind): PrototypeMediaFacts {
    val reader = MediaMetadataRetriever()
    return try {
      reader.setDataSource(file.path)
      fun number(key: Int) = reader.extractMetadata(key)?.toLongOrNull()
      val duration = number(MediaMetadataRetriever.METADATA_KEY_DURATION)
      if (kind == PrototypeMediaKind.AUDIO) return PrototypeMediaFacts(durationMs = duration)
      val width = number(MediaMetadataRetriever.METADATA_KEY_VIDEO_WIDTH)?.toInt()
      val height = number(MediaMetadataRetriever.METADATA_KEY_VIDEO_HEIGHT)?.toInt()
      val turned = (number(MediaMetadataRetriever.METADATA_KEY_VIDEO_ROTATION) ?: 0L) % 180 != 0L
      PrototypeMediaFacts(
        width = if (turned) height else width,
        height = if (turned) width else height,
        durationMs = duration,
        thumbnail =
          reader.getFrameAtTime(0, MediaMetadataRetriever.OPTION_CLOSEST_SYNC)?.let(::thumbnail),
      )
    } catch (@Suppress("TooGenericExceptionCaught") error: RuntimeException) {
      // The retriever reports any unreadable container or missing codec as a RuntimeException.
      Log.w(TAG, "Could not read media metadata: ${error.javaClass.simpleName}")
      PrototypeMediaFacts()
    } finally {
      reader.release()
    }
  }

  private fun thumbnail(bitmap: Bitmap): ByteArray {
    val long = maxOf(bitmap.width, bitmap.height)
    val most = PrototypeDeviceMedia.THUMBNAIL_PX
    val scaled =
      if (long <= most) bitmap
      else
        Bitmap.createScaledBitmap(
          bitmap,
          maxOf(1, bitmap.width * most / long),
          maxOf(1, bitmap.height * most / long),
          true,
        )
    // JPEG has no alpha: what was transparent is white, not black.
    val opaque = Bitmap.createBitmap(scaled.width, scaled.height, Bitmap.Config.ARGB_8888)
    Canvas(opaque).run {
      drawColor(Color.WHITE)
      drawBitmap(scaled, 0f, 0f, null)
    }
    return ByteArrayOutputStream()
      .also { opaque.compress(Bitmap.CompressFormat.JPEG, JPEG_QUALITY, it) }
      .toByteArray()
  }

  private companion object {
    const val TAG = "PrototypeMediaProbe"
    const val JPEG_QUALITY = 85
  }
}
