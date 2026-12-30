// A screen that decodes a tone in AAC and in Opus, 440 Hz on the left and 1000 Hz on the right, and plays silence on tracks. It
// says what each call answered, which a phone says too: times are rounded to what a phone keeps to.
package simee.fixture.broadcasts

import android.app.Activity
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioTimestamp
import android.media.AudioTrack
import android.media.MediaCodec
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Bundle
import android.util.Base64
import android.widget.TextView
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread
import kotlin.math.PI
import kotlin.math.cos
import kotlin.math.hypot
import kotlin.math.sin

class Sounding : Activity() {
  private val clips =
    listOf(
      "audio/mp4a-latm" to
        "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",
      "audio/opus" to
        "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" +
        "R3zwB9WFvXRaQH65uPEOvehKxe0B",
    )

  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    val text = TextView(this).apply { setPadding(0, 200, 0, 0); textSize = 9f }
    setContentView(text)
    thread {
      val all: List<Pair<String, () -> String>> = clips.map { (type, clip) -> type.substringAfter('/') to { decoded(type, clip) } } +
        listOf("least" to ::least, "stream" to ::streamed, "fixed" to ::fixed, "marks" to ::marked, "focus" to ::focus)
      // At once, as most of it is waiting for a track to play.
      val said = arrayOfNulls<String>(all.size)
      all.mapIndexed { i, (name, what) -> thread { said[i] = tried(name, what) } }.forEach { it.join() }
      runOnUiThread { text.text = "SOUND\n" + said.joinToString("\n") }
    }
  }

  private fun tried(name: String, what: () -> String) = name + " " + try { what() } catch (e: Exception) { e.toString() }

  private fun units(clip: String): List<ByteArray> {
    val b = ByteBuffer.wrap(Base64.decode(clip, 0))
    return generateSequence { if (b.hasRemaining()) ByteArray(b.short.toInt() and 0xffff).also { b.get(it) } else null }.toList()
  }

  private fun formatOf(type: String): MediaFormat {
    val aac = type == "audio/mp4a-latm"
    return MediaFormat.createAudioFormat(type, if (aac) 44_100 else 48_000, 2).apply {
      if (aac) setByteBuffer("csd-0", ByteBuffer.wrap(byteArrayOf(0x12, 0x10)))
      else {
        fun ns(n: Long) = ByteBuffer.allocate(8).order(ByteOrder.nativeOrder()).putLong(0, n)
        setByteBuffer("csd-0", ByteBuffer.wrap("OpusHead".toByteArray() + byteArrayOf(1, 2, 0x38, 1, 0x80.toByte(), 0xbb.toByte(), 0, 0, 0, 0, 0)))
        setByteBuffer("csd-1", ns(6_500_000))
        setByteBuffer("csd-2", ns(80_000_000))
      }
    }
  }

  private fun decoded(type: String, clip: String): String {
    val info = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos.first { !it.isEncoder && type in it.supportedTypes }
    val can = info.getCapabilitiesForType(type).audioCapabilities!!
    val codec = MediaCodec.createDecoderByType(type)
    codec.configure(formatOf(type), null, null, 0)
    codec.start()
    val all = units(clip)
    val whole = run(codec, all)
    codec.flush()
    val again = run(codec, all)
    codec.flush()
    run(codec, all.take(6), false)
    codec.flush()
    val sought = run(codec, all)
    codec.release()
    return "${info.name} ${can.maxInputChannelCount} ${can.supportedSampleRates?.size} ${can.bitrateRange}\n $whole\n flushed $again\n sought $sought"
  }

  /** What comes out of [units]: the format, the sizes, the times, and how much of each tone each side has in the middle. */
  private fun run(codec: MediaCodec, units: List<ByteArray>, whole: Boolean = true): String {
    val info = MediaCodec.BufferInfo()
    val (sizes, times) = ArrayList<Int>() to ArrayList<Long>()
    val pcm = java.io.ByteArrayOutputStream()
    var (at, format) = 0 to ""
    while (whole || times.size < 3) {
      if (at < units.size || whole && at == units.size) codec.dequeueInputBuffer(10_000).takeIf { it >= 0 }?.let { i ->
        val unit = units.getOrNull(at)
        unit?.let { codec.getInputBuffer(i)!!.put(it) }
        codec.queueInputBuffer(i, 0, unit?.size ?: 0, at * 20_000L, if (unit == null) MediaCodec.BUFFER_FLAG_END_OF_STREAM else 0)
        at++
      }
      val o = codec.dequeueOutputBuffer(info, 10_000)
      if (o == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) codec.outputFormat.run {
        format += "[${getString("mime")} ${getInteger("sample-rate")} ${getInteger("channel-count")} ${getInteger("pcm-encoding", -1)}]"
      }
      if (o < 0) continue
      if (info.size > 0) {
        sizes += info.size
        times += info.presentationTimeUs / 1000
        pcm.write(ByteArray(info.size).also { codec.getOutputBuffer(o)!!.apply { position(info.offset) }.get(it) })
      }
      codec.releaseOutputBuffer(o, false)
      if (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0) break
    }
    val samples = ByteBuffer.wrap(pcm.toByteArray()).order(ByteOrder.nativeOrder()).asShortBuffer().let { b -> ShortArray(b.remaining()).also { b.get(it) } }
    val rate = codec.outputFormat.getInteger("sample-rate")
    val heard = listOf(440, 1000).map { tone -> (0..1).map { side -> "%.1f".format(heard(samples, side, rate, tone)) } }
    return "$format $sizes $times $heard"
  }

  private fun heard(s: ShortArray, side: Int, rate: Int, tone: Int): Double {
    val (from, to) = s.size / 2 / 3 to s.size / 2 * 2 / 3
    var (a, b) = 0.0 to 0.0
    for (i in from until to) {
      val at = 2 * PI * tone * i / rate
      a += s[i * 2 + side] / 32768.0 * sin(at)
      b += s[i * 2 + side] / 32768.0 * cos(at)
    }
    return 2 * hypot(a, b) / (to - from)
  }

  private fun least() =
    listOf(8_000, 22_050, 44_100, 48_000, 96_000).joinToString(" ") { AudioTrack.getMinBufferSize(it, AudioFormat.CHANNEL_OUT_STEREO, AudioFormat.ENCODING_PCM_16BIT).toString() } +
      " mono ${AudioTrack.getMinBufferSize(48_000, AudioFormat.CHANNEL_OUT_MONO, AudioFormat.ENCODING_PCM_16BIT)}" +
      " float ${AudioTrack.getMinBufferSize(48_000, AudioFormat.CHANNEL_OUT_STEREO, AudioFormat.ENCODING_PCM_FLOAT)}" +
      " 5.1 ${AudioTrack.getMinBufferSize(48_000, AudioFormat.CHANNEL_OUT_5POINT1, AudioFormat.ENCODING_PCM_16BIT)}" +
      " wrong ${AudioTrack.getMinBufferSize(1, AudioFormat.CHANNEL_OUT_STEREO, AudioFormat.ENCODING_PCM_16BIT)}" +
      " native ${AudioTrack.getNativeOutputSampleRate(AudioManager.STREAM_MUSIC)}"

  private fun track(frames: Int, mode: Int = AudioTrack.MODE_STREAM) =
    AudioTrack.Builder()
      .setAudioAttributes(AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).setContentType(AudioAttributes.CONTENT_TYPE_MUSIC).build())
      .setAudioFormat(AudioFormat.Builder().setSampleRate(48_000).setChannelMask(AudioFormat.CHANNEL_OUT_STEREO).setEncoding(AudioFormat.ENCODING_PCM_16BIT).build())
      .setBufferSizeInBytes(frames * 4).setTransferMode(mode).build()

  /** How long [what] took, to the nearest 100 ms. */
  private fun took(what: () -> Unit): Long {
    val began = System.nanoTime()
    what()
    return Math.round((System.nanoTime() - began) / 1e8) * 100
  }

  private fun near(frames: Int, of: Int) = if (Math.abs(frames - of) < 6000) "~$of" else "$frames"

  private fun streamed(): String {
    val t = track(24_000)
    val out = StringBuilder("${t.state} ${t.playState} ${t.sampleRate} ${t.channelCount} ${t.audioFormat} ${t.streamType} ${t.bufferSizeInFrames} ${t.bufferCapacityInFrames} session ${t.audioSessionId > 0}")
    val sound = ShortArray(96_000)
    // Before it plays it takes a buffer, and no more even when it may wait.
    out.append(" before ${t.write(sound, 0, sound.size)} ${t.write(sound, 0, 100, AudioTrack.WRITE_NON_BLOCKING)} ${t.playbackHeadPosition}")
    t.play()
    var wrote = 0
    out.append(" a second ${took { wrote = t.write(sound, 0, sound.size) }} ms $wrote")
    out.append(" at ${near(t.playbackHeadPosition, 48_000)}")
    val time = AudioTimestamp()
    out.append(" time ${t.getTimestamp(time)} ${Math.abs(System.nanoTime() - time.nanoTime) < 200_000_000} gaps ${t.underrunCount}")
    t.pause()
    val stood = t.playbackHeadPosition
    Thread.sleep(200)
    out.append(" paused ${t.playState} ${Math.abs(t.playbackHeadPosition - stood) < 3000}")
    t.flush()
    out.append(" flushed ${t.playbackHeadPosition}")
    t.play()
    t.write(ByteBuffer.allocateDirect(96_000), 96_000, AudioTrack.WRITE_BLOCKING)
    Thread.sleep(900)
    out.append(" ran out ${near(t.playbackHeadPosition, 24_000)} ${t.underrunCount}")
    t.stop()
    out.append(" stopped ${t.playState} ${t.playbackHeadPosition}")
    t.playbackParams = t.playbackParams.setSpeed(2f)
    t.play()
    out.append(" twice as fast ${t.playbackParams.speed} ${took { t.write(sound, 0, sound.size); t.write(sound, 0, sound.size) }} ms")
    t.release()
    out.append(" released ${t.state}")
    try { t.play() } catch (e: IllegalStateException) { out.append(" ${e.message}") }
    return out.toString()
  }

  private fun fixed(): String {
    val t = track(12_000, AudioTrack.MODE_STATIC)
    val out = StringBuilder("${t.state} ${t.write(ShortArray(24_000), 0, 24_000)} ${t.state}")
    out.append(" loop ${t.setLoopPoints(0, 6_000, 2)}")
    t.play()
    Thread.sleep(800)
    out.append(" at ${near(t.playbackHeadPosition, 24_000)} ${t.playState}")
    t.stop()
    out.append(" again ${t.reloadStaticData()} ${t.setPlaybackHeadPosition(3_000)} ${t.setPlaybackHeadPosition(99_000)}")
    t.release()
    return out.toString()
  }

  private fun marked(): String {
    val t = track(12_000)
    val (marks, periods) = CountDownLatch(1) to CountDownLatch(3)
    t.setPlaybackPositionUpdateListener(object : AudioTrack.OnPlaybackPositionUpdateListener {
      override fun onMarkerReached(t: AudioTrack) = marks.countDown()
      override fun onPeriodicNotification(t: AudioTrack) = periods.countDown()
    }, android.os.Handler(mainLooper))
    val set = "${t.setNotificationMarkerPosition(9_600)} ${t.setPositionNotificationPeriod(4_800)}"
    t.play()
    t.write(ShortArray(48_000), 0, 48_000)
    return "$set ${marks.await(2, TimeUnit.SECONDS)} ${periods.await(2, TimeUnit.SECONDS)}".also { t.release() }
  }

  private fun focus(): String {
    val m = getSystemService(AudioManager::class.java)
    val asked = android.media.AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN).setOnAudioFocusChangeListener {}.build()
    return "${m.requestAudioFocus(asked)} ${m.abandonAudioFocusRequest(asked)} ${m.getStreamMaxVolume(AudioManager.STREAM_MUSIC)} " +
      "${m.getProperty(AudioManager.PROPERTY_OUTPUT_SAMPLE_RATE)} ${m.getProperty(AudioManager.PROPERTY_OUTPUT_FRAMES_PER_BUFFER)}"
  }
}
