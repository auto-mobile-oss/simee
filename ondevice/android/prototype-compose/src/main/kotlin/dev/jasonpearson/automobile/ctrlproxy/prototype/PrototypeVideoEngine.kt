package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.view.TextureView
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.net.URI

/** The `error` values of `/platform/media/players/<id>` (#4078). */
@InternalAutoMobilePrototypeApi
object PrototypeMediaError {
  const val SOURCE_NOT_FOUND = "source_not_found"
  const val DECODE = "decode"
  const val NETWORK = "network"
  const val UNSUPPORTED_FORMAT = "unsupported_format"
  const val BLOCKED_EGRESS = "blocked_egress"
  val CODES = setOf(SOURCE_NOT_FOUND, DECODE, NETWORK, UNSUPPORTED_FORMAT, BLOCKED_EGRESS)
}

/** Where a host keeps uploaded media: the `file:` or `asset:` URI of an asset id, or null. */
@InternalAutoMobilePrototypeApi
fun interface PrototypeMediaUris {
  fun find(id: String): String?

  /** The text of the caption file [id], or null without one. A host with `asset:` URIs opens them. */
  fun captions(id: String): String? {
    val uri = find(id)?.takeIf { it.startsWith("file:") } ?: return null
    return readCaptions { File(URI(uri)).inputStream() }
  }

  companion object {
    val None = PrototypeMediaUris { null }

    /** The most bytes of a caption file, as an upload may have. */
    private const val MAX_CAPTION_BYTES = 262_144

    /** What [open] gives as text; null when it can't be read or is too long to be captions. */
    fun readCaptions(open: () -> InputStream): String? =
      try {
        val bytes = open().use { it.readNBytesCompat(MAX_CAPTION_BYTES + 1) }
        if (bytes.size > MAX_CAPTION_BYTES) null else bytes.decodeToString()
      } catch (_: IOException) {
        null
      }

    /** `InputStream.readNBytes`, which Android has from API 33 on. */
    private fun InputStream.readNBytesCompat(most: Int): ByteArray {
      val buffer = ByteArray(most)
      var size = 0
      while (size < most) {
        val read = read(buffer, size, most - size)
        if (read < 0) break
        size += read
      }
      return buffer.copyOf(size)
    }
  }
}

/** One native player: what a session needs from a media library. Main thread only. */
@InternalAutoMobilePrototypeApi
interface PrototypeVideoPlayer {
  enum class Phase {
    LOADING,
    READY,
    ENDED,
  }

  val phase: Phase
  /** Whether it plays, or will as soon as it has loaded enough. */
  val playing: Boolean
  val buffering: Boolean
  val positionMs: Long
  /** -1 while unknown. */
  val durationMs: Long
  /** The picture's width over its height, or null before the first frame's size is known. */
  val aspect: Float?

  /** Loads [uri] paused at [startMs]. Called once, before anything else. */
  fun load(uri: String, startMs: Long)

  fun play()

  fun pause()

  fun seek(positionMs: Long)

  fun setRate(rate: Double)

  fun setVolume(volume: Double)

  fun setLoop(loop: Boolean)

  /** Draws into [view], or nowhere. The player gives up the view it had. */
  fun show(view: TextureView?)

  /** Frees the decoder and gives up the view. Idempotent; the player is unusable afterwards. */
  fun release()

  interface Listener {
    /** [phase], [playing], [buffering], [durationMs] or [aspect] may have changed. */
    fun onChanged()

    /** Playback reached the end of a source that doesn't loop. */
    fun onEnded()

    fun onError(code: String, note: String)
  }
}

/** A media library behind the `media` module; the one that ships is Media3's ExoPlayer. */
@InternalAutoMobilePrototypeApi
fun interface PrototypeVideoEngine {
  /** Builds a player. Called on the main thread, as every call on what it returns. */
  fun create(listener: PrototypeVideoPlayer.Listener): PrototypeVideoPlayer
}
