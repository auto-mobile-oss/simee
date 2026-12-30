package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.view.TextureView
import kotlinx.coroutines.flow.MutableStateFlow

/**
 * A media library without media: [Player.advance] is its only clock, and it counts what it holds.
 */
internal class FakeVideoEngine(private val durationMs: Long = 10_000) : PrototypeVideoEngine {
  val players = mutableListOf<Player>()

  /** Players made and not released: each would hold a decoder on a device. */
  val live
    get() = players.filter { it.releases == 0 }

  /** The most players that were ever live at once. */
  var peak = 0
    private set

  override fun create(listener: PrototypeVideoPlayer.Listener): PrototypeVideoPlayer =
    Player(listener).also {
      players += it
      peak = maxOf(peak, live.size)
    }

  inner class Player(private val listener: PrototypeVideoPlayer.Listener) : PrototypeVideoPlayer {
    var uri = ""
      private set

    var releases = 0
      private set

    var view: TextureView? = null
      private set

    var volume = 1.0
      private set

    var rate = 1.0
      private set

    var loop = false
      private set

    val seeks = mutableListOf<Long>()

    override var phase = PrototypeVideoPlayer.Phase.LOADING
      private set

    override var playing = false
      private set

    override var buffering = false
    override var positionMs = 0L
      private set

    override val durationMs
      get() =
        if (phase == PrototypeVideoPlayer.Phase.LOADING) -1L else this@FakeVideoEngine.durationMs

    override var aspect: Float? = null
      private set

    private fun used() = check(releases == 0) { "A released player was used" }

    override fun load(uri: String, startMs: Long) {
      used()
      this.uri = uri
      positionMs = startMs
    }

    /** The file is open and the first frame decoded. */
    fun ready(aspect: Float = 2f) {
      phase = PrototypeVideoPlayer.Phase.READY
      this.aspect = aspect
      listener.onChanged()
    }

    fun advance(ms: Long) {
      if (!playing || phase != PrototypeVideoPlayer.Phase.READY) return
      positionMs += (ms * rate).toLong()
      if (positionMs < this@FakeVideoEngine.durationMs) return
      if (loop) positionMs %= this@FakeVideoEngine.durationMs
      else {
        positionMs = this@FakeVideoEngine.durationMs
        phase = PrototypeVideoPlayer.Phase.ENDED
        listener.onChanged()
        listener.onEnded()
      }
    }

    /** Reports the end, as a player does that was loaded there. */
    fun ended() {
      phase = PrototypeVideoPlayer.Phase.ENDED
      listener.onChanged()
      listener.onEnded()
    }

    fun fail(code: String, note: String) = listener.onError(code, note)

    /** What a library still says after its release, on a message already queued. */
    fun late() {
      listener.onChanged()
      listener.onEnded()
      listener.onError(PrototypeMediaError.DECODE, "late")
    }

    override fun play() {
      used()
      playing = true
    }

    override fun pause() {
      used()
      playing = false
    }

    override fun seek(positionMs: Long) {
      used()
      seeks += positionMs
      this.positionMs = positionMs
      if (phase == PrototypeVideoPlayer.Phase.ENDED) phase = PrototypeVideoPlayer.Phase.READY
    }

    override fun setRate(rate: Double) {
      used()
      this.rate = rate
    }

    override fun setVolume(volume: Double) {
      used()
      this.volume = volume
    }

    override fun setLoop(loop: Boolean) {
      used()
      this.loop = loop
    }

    override fun show(view: TextureView?) {
      used()
      this.view = view
    }

    override fun release() {
      releases++
      view = null
      playing = false
    }
  }
}

/** A host's small window: opens on `enter`, unless it [refuses]. */
internal class FakePictureInPicture : PrototypePictureInPicture {
  override val available = true
  override val active = MutableStateFlow(false)
  var refuses = false
  var asked: Float? = null
  var onLeave = false

  override fun enter(aspect: Float?): Boolean {
    asked = aspect
    if (!refuses) active.value = true
    return !refuses
  }

  override fun follow(aspect: Float?, onLeave: Boolean) {
    this.onLeave = onLeave
  }
}
