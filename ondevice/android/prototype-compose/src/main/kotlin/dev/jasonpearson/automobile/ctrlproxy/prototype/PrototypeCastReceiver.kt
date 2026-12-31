package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.view.TextureView

/**
 * The player on the simulated cast receiver (#4091): a clock that plays, pauses and seeks. It has no
 * picture, holds no decoder and fetches nothing.
 */
internal class PrototypeCastReceiverPlayer(
  private val length: Long,
  private val now: () -> Long = { System.nanoTime() / NANOS_PER_MS },
) : PrototypeVideoPlayer {
  private var anchorMs = 0L
  private var since = 0L
  private var rate = 1.0
  private var loop = false
  private var running = false

  private fun raw() = anchorMs + if (running) ((now() - since) * rate).toLong() else 0L

  override val positionMs: Long
    get() {
      val at = raw()
      return when {
        length <= 0 -> at
        loop && running -> at % length
        else -> at.coerceAtMost(length)
      }
    }

  override val phase
    get() =
      if (!loop && length > 0 && raw() >= length) PrototypeVideoPlayer.Phase.ENDED
      else PrototypeVideoPlayer.Phase.READY

  override val playing
    get() = running

  override val buffering = false
  override val durationMs
    get() = if (length > 0) length else -1L

  override val aspect: Float? = null

  override fun load(uri: String, startMs: Long) = seek(startMs)

  override fun play() = change { running = true }

  override fun pause() = change { running = false }

  override fun seek(positionMs: Long) {
    anchorMs = positionMs
    since = now()
  }

  override fun setRate(rate: Double) = change { this.rate = rate }

  override fun setVolume(volume: Double) = Unit

  override fun setLoop(loop: Boolean) = change { this.loop = loop }

  override fun show(view: TextureView?) = Unit

  override fun release() = change { running = false }

  /** Keeps the position across a change of how it moves. */
  private fun change(apply: () -> Unit) {
    seek(positionMs)
    apply()
  }

  private companion object {
    const val NANOS_PER_MS = 1_000_000L
  }
}
