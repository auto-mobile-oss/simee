package dev.jasonpearson.automobile.prototype.video.media3

import android.content.Context
import android.os.Looper
import android.view.TextureView
import androidx.annotation.OptIn
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.PlaybackParameters
import androidx.media3.common.Player
import androidx.media3.common.VideoSize
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.DataSource
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.source.ProgressiveMediaSource
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeVideoEngine
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeVideoPlayer

/**
 * Plays uploaded video and audio with Media3's ExoPlayer, from files only. Register it in a
 * `PrototypeMediaModule` and the host advertises `prototype_platform_media_v1`.
 */
class Media3PrototypeVideoEngine(private val context: Context) : PrototypeVideoEngine {
  override fun create(listener: PrototypeVideoPlayer.Listener): PrototypeVideoPlayer =
    Media3VideoPlayer(context, listener)
}

@OptIn(UnstableApi::class)
internal class Media3VideoPlayer(
  context: Context,
  private val listener: PrototypeVideoPlayer.Listener,
) : PrototypeVideoPlayer {
  private val files =
    ProgressiveMediaSource.Factory(DataSource.Factory { LocalMediaDataSource(context) })
  private val player = ExoPlayer.Builder(context, files).setLooper(Looper.getMainLooper()).build()
  private var view: TextureView? = null
  private var ended = false

  /**
   * At the end, and moved back to its last picture for a new view: a player that ended draws
   * nothing. It still counts as ended, until a seek or a play.
   */
  private var resting = false
  private var playsOn = false

  var released = false
    private set

  init {
    player.addListener(
      object : Player.Listener {
        override fun onEvents(player: Player, events: Player.Events) {
          if (released) return
          listener.onChanged()
          val over = phase == PrototypeVideoPlayer.Phase.ENDED
          val justEnded = over && !ended
          ended = over
          if (justEnded) listener.onEnded()
        }

        // A new view's surface comes later than the view, and a picture drawn before it is lost.
        override fun onSurfaceSizeChanged(width: Int, height: Int) {
          if (width > 0 && !released && phase == PrototypeVideoPlayer.Phase.ENDED) drawLast()
        }

        override fun onPlayerError(error: PlaybackException) {
          if (released) return
          val cause = generateSequence<Throwable>(error) { it.cause }.last()
          val detail = cause.message ?: cause.javaClass.simpleName
          listener.onError(mediaErrorCode(error.errorCode), "${error.errorCodeName}: $detail")
        }
      },
    )
  }

  override val phase
    get() =
      when {
        resting || player.playbackState == Player.STATE_ENDED -> PrototypeVideoPlayer.Phase.ENDED
        // Before the first load finishes the length is unknown; a later stall is `buffering`.
        player.playbackState == Player.STATE_READY || player.duration != C.TIME_UNSET ->
          PrototypeVideoPlayer.Phase.READY
        else -> PrototypeVideoPlayer.Phase.LOADING
      }

  override val playing
    get() = player.playWhenReady

  override val buffering
    get() = !resting && player.playbackState == Player.STATE_BUFFERING

  override val positionMs
    get() = player.currentPosition.coerceAtLeast(0L)

  override val durationMs
    get() = player.duration.takeIf { it != C.TIME_UNSET } ?: -1L

  override val aspect: Float?
    get() {
      val size: VideoSize = player.videoSize
      if (size.width == 0 || size.height == 0) return null
      return size.width * size.pixelWidthHeightRatio / size.height
    }

  override fun load(uri: String, startMs: Long) {
    player.setMediaItem(MediaItem.fromUri(uri), startMs)
    player.prepare()
  }

  override fun play() {
    resting = false
    player.play()
  }

  override fun pause() {
    playsOn = false
    player.pause()
  }

  override fun seek(positionMs: Long) {
    ended = false
    player.seekTo(positionMs)
    if (resting && playsOn) player.play()
    resting = false
  }

  override fun setRate(rate: Double) {
    // The pitch stays: speech at another speed is still that voice.
    player.playbackParameters = PlaybackParameters(rate.toFloat())
  }

  override fun setVolume(volume: Double) {
    // A silent player takes no audio focus, so a muted feed doesn't stop the person's music.
    player.setAudioAttributes(ATTRIBUTES, volume > 0)
    player.volume = volume.toFloat()
  }

  override fun setLoop(loop: Boolean) {
    player.repeatMode = if (loop) Player.REPEAT_MODE_ONE else Player.REPEAT_MODE_OFF
  }

  override fun show(view: TextureView?) {
    if (released || this.view === view) return
    this.view?.let(player::clearVideoTextureView)
    this.view = view
    view?.let(player::setVideoTextureView)
  }

  private fun drawLast() {
    if (!resting) playsOn = player.playWhenReady
    resting = true
    player.pause()
    // ExoPlayer skips a seek to where it already is, and then draws nothing for the next view.
    val last = durationMs - 1
    player.seekTo((if (player.currentPosition == last) last - 1 else last).coerceAtLeast(0L))
  }

  override fun release() {
    if (released) return
    show(null)
    released = true
    player.release()
  }

  private companion object {
    val ATTRIBUTES: AudioAttributes =
      AudioAttributes.Builder()
        .setUsage(C.USAGE_MEDIA)
        .setContentType(C.AUDIO_CONTENT_TYPE_MOVIE)
        .build()
  }
}
