package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.view.TextureView
import java.io.File
import java.io.IOException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch

/**
 * Downloads media from a URL for a player, through the host's own transport: its egress policy
 * holds for the URL and every redirect. A host without one plays no URL.
 */
@InternalAutoMobilePrototypeApi
fun interface PrototypeRemoteMedia {
  /** The whole file, or [PrototypeRemoteMediaException]. May be called on any thread. */
  suspend fun fetch(url: String): File
}

/** [code] is one of [PrototypeMediaError]; [note] says why in words, and never the URL. */
@InternalAutoMobilePrototypeApi
class PrototypeRemoteMediaException(val code: String, val note: String) : IOException(note)

/**
 * A player whose file is still on its way. It takes every call as a loaded one would, stays
 * `loading` meanwhile, and hands what it was told to a player of [engine] once the file is there.
 */
internal class PrototypeRemoteVideoPlayer(
  private val engine: PrototypeVideoEngine,
  private val remote: PrototypeRemoteMedia,
  private val scope: CoroutineScope,
  private val listener: PrototypeVideoPlayer.Listener,
) : PrototypeVideoPlayer {
  private var player: PrototypeVideoPlayer? = null
  private var download: Job? = null
  private var wantsPlay = false
  private var startMs = 0L
  private var rate = 1.0
  private var volume = 1.0
  private var loop = false
  private var view: TextureView? = null

  override val phase
    get() = player?.phase ?: PrototypeVideoPlayer.Phase.LOADING

  override val playing
    get() = player?.playing ?: wantsPlay

  override val buffering
    get() = player?.buffering ?: true

  override val positionMs
    get() = player?.positionMs ?: startMs

  override val durationMs
    get() = player?.durationMs ?: -1L

  override val aspect
    get() = player?.aspect

  override fun load(uri: String, startMs: Long) {
    this.startMs = startMs
    download =
      scope.launch {
        val file =
          try {
            remote.fetch(uri)
          } catch (error: PrototypeRemoteMediaException) {
            listener.onError(error.code, error.note)
            return@launch
          }
        start(file)
      }
  }

  private fun start(file: File) {
    val loaded = engine.create(listener)
    player = loaded
    loaded.setVolume(volume)
    loaded.setRate(rate)
    loaded.setLoop(loop)
    loaded.show(view)
    loaded.load(file.toURI().toString(), startMs)
    if (wantsPlay) loaded.play()
    listener.onChanged()
  }

  override fun play() {
    wantsPlay = true
    player?.play()
  }

  override fun pause() {
    wantsPlay = false
    player?.pause()
  }

  override fun seek(positionMs: Long) {
    startMs = positionMs
    player?.seek(positionMs)
  }

  override fun setRate(rate: Double) {
    this.rate = rate
    player?.setRate(rate)
  }

  override fun setVolume(volume: Double) {
    this.volume = volume
    player?.setVolume(volume)
  }

  override fun setLoop(loop: Boolean) {
    this.loop = loop
    player?.setLoop(loop)
  }

  override fun show(view: TextureView?) {
    this.view = view
    player?.show(view)
  }

  override fun release() {
    download?.cancel()
    view = null
    player?.release()
  }
}
