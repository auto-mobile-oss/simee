// Android's AudioTrack (#5702), on a phone whose speaker nobody hears. A track takes sound at the pace a speaker would and
// throws it away, so an app that keeps time by its sound, as every player does, goes on at the right speed. A phone does
// this in its audio server; what is asked of a track here is answered as that answers. There is no microphone.
package simee.host

import android.media.AudioFormat
import android.media.AudioSystem
import android.media.AudioTrack
import android.media.PlaybackParams
import android.media.VolumeShaper
import java.lang.ref.WeakReference
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.ScheduledThreadPoolExecutor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

object Sounds {
  /** What the speaker plays at, and how much at a time. */
  private const val RATE = 48_000
  private const val PERIOD = 960
  /** From the mixer to the speaker, in ms. */
  private const val LATENCY = 40

  // AudioTrack.java's events.
  private const val MARKER = 3
  private const val NEW_POSITION = 4

  private class Track(val owner: WeakReference<*>, val own: Int, val channels: Int, val encoding: Int, val capacity: Int, val fixed: Boolean) {
    val lock = ReentrantLock()
    val changed = lock.newCondition()!!
    val frame = channels * sizeOf(encoding)
    var size = capacity
    var threshold = capacity
    var playing = false
    var rate = own
    var params = PlaybackParams().allowDefaults()
    /** Frames given and played since the start, and when [read] was right. */
    var written = 0L
    var read = 0L
    var since = 0L
    /** Enough has been given for it to sound. */
    var going = false
    /** It ran out, and has been given nothing since. */
    var dry = false
    var gaps = 0
    /** A track that keeps its sound: where it begins, and what it repeats. */
    var from = 0
    var loopStart = 0
    var loopEnd = 0
    var loops = 0
    var marker = 0
    /** It has not been told of. */
    var marking = false
    var period = 0
    var told = 0L
    var teller: ScheduledFuture<*>? = null
    val shapers = AtomicInteger()

    fun pace() = rate.toDouble() * params.speed

    /** What there is to play, all repeats told; for ever is far enough. */
    fun end(): Long = if (!fixed) written else if (loops < 0) Long.MAX_VALUE else (written - from).coerceAtLeast(0) + loops.toLong() * (loopEnd - loopStart)

    /** Brings [read] up to now. */
    fun at(now: Long = System.nanoTime()) {
      if (!playing || !going) return
      val due = read + ((now - since) * pace() / 1e9).toLong()
      val end = end()
      if (due < end) {
        since += ((due - read) * 1e9 / pace()).toLong()
        read = due
      } else {
        if (due > end && !dry && !fixed) gaps++
        dry = dry || due > end
        read = end
        since = now
      }
    }

    fun go(now: Long = System.nanoTime()) {
      if (going || !playing || !(fixed || written - read >= minOf(threshold, size))) return
      going = true
      since = now
    }

    fun empty() {
      written = if (fixed) written else 0
      read = 0
      told = 0
      going = false
      dry = false
      changed.signalAll()
    }

    fun room() = (size - (written - read)).coerceAtLeast(0).toInt()

    /** Until [frames] more were played, in ns. */
    fun lasts(frames: Long) = (frames * 1e9 / pace()).toLong().coerceAtLeast(1)
  }

  private val all = ConcurrentHashMap<Long, Track>()
  private val last = AtomicInteger()
  private val sessions = AtomicInteger(1)
  private val context by lazy { field(AudioTrack::class.java, "mNativeTrackInJavaObj") }
  private val stream by lazy { field(AudioTrack::class.java, "mStreamType") }
  private val state by lazy { VolumeShaper.State::class.java.getDeclaredConstructor(Float::class.java, Float::class.java).apply { isAccessible = true } }
  private val post by lazy { method(AudioTrack::class.java, "postEventFromNative", 5) }
  private val events by lazy { ScheduledThreadPoolExecutor(1) { r -> Thread(r, "sound").apply { isDaemon = true } }.apply { removeOnCancelPolicy = true } }

  fun install() {
    check(Natives.sounds(AudioTrack::class.java, AudioSystem::class.java, javaClass)) { "AudioTrack's natives were not replaced" }
  }

  /** Bytes of a sample, or 0 for what is no plain sound. */
  private fun sizeOf(encoding: Int) =
    when (encoding) {
      AudioFormat.ENCODING_PCM_8BIT -> 1
      AudioFormat.ENCODING_PCM_16BIT -> 2
      AudioFormat.ENCODING_PCM_24BIT_PACKED -> 3
      AudioFormat.ENCODING_PCM_FLOAT, AudioFormat.ENCODING_PCM_32BIT -> 4
      else -> 0
    }

  private inline fun <T> on(t: AudioTrack, what: Track.() -> T): T {
    val track = all[context.getLong(t)] ?: throw IllegalStateException("Unable to retrieve AudioTrack pointer")
    return track.lock.withLock { track.at(); track.what() }
  }

  // AudioTrack's natives, each under its own name (hostapp.c).

  @JvmStatic
  fun setup(t: AudioTrack, self: Any, attributes: Any?, rates: IntArray, mask: Int, indexMask: Int, encoding: Int, bytes: Int, mode: Int, session: IntArray): Int {
    val channels = Integer.bitCount(if (indexMask != 0) indexMask else mask)
    val frame = channels * sizeOf(encoding)
    // What a phone's mixer can't play goes to a decoder behind it, which there is none of here.
    if (frame == 0) return ERROR_INIT
    val rate = rates[0].takeIf { it != 0 } ?: RATE
    val fixed = mode == AudioTrack.MODE_STATIC
    val least = if (fixed) 1 else least(rate)
    if (session[0] == 0) session[0] = session()
    rates[0] = rate
    val id = last.incrementAndGet().toLong()
    all[id] = Track(self as WeakReference<*>, rate, channels, encoding, maxOf(bytes / frame, least), fixed)
    context.setLong(t, id)
    (attributes as? android.media.AudioAttributes)?.let { stream.setInt(t, android.media.AudioAttributes.toLegacyStreamType(it)) }
    return AudioSystem.SUCCESS
  }

  private const val ERROR_INIT = -20

  /** The least a track of [rate] holds: what the speaker needs while it is given more. */
  private fun least(rate: Int): Int {
    val periods = maxOf(2, LATENCY * RATE / 1000 / PERIOD)
    return periods * ((PERIOD.toLong() * rate + RATE - 1) / RATE + if (rate == RATE) 0 else 2).toInt()
  }

  @JvmStatic
  fun leastBytes(rate: Int, channels: Int, encoding: Int): Int = if (sizeOf(encoding) == 0) -1 else least(rate) * channels * sizeOf(encoding)

  @JvmStatic fun outputRate(@Suppress("UNUSED_PARAMETER") stream: Int) = RATE

  @JvmStatic
  fun release(t: AudioTrack) {
    val was = all.remove(context.getLong(t)) ?: return
    context.setLong(t, 0)
    was.lock.withLock {
      was.teller?.cancel(false)
      was.playing = false
      was.changed.signalAll()
    }
  }

  @JvmStatic
  fun start(t: AudioTrack) =
    on(t) {
      if (playing) return
      playing = true
      since = System.nanoTime()
      go(since)
      tell()
    }

  /** The rest of it still sounds on a phone, but its position is 0 at once. */
  @JvmStatic
  fun stop(t: AudioTrack) =
    on(t) {
      playing = false
      empty()
    }

  @JvmStatic
  fun pause(t: AudioTrack) =
    on(t) {
      playing = false
      changed.signalAll()
    }

  @JvmStatic fun flush(t: AudioTrack) = on(t) { if (!playing && !fixed) empty() }

  /** Takes [size] units of [unit] bytes, and says how many it took. */
  @JvmStatic
  fun write(t: AudioTrack, size: Int, unit: Int, wait: Boolean): Int =
    on(t) {
      val frames = size * unit / frame
      if (fixed) {
        val n = minOf(frames, capacity)
        written = n.toLong()
        return n * frame / unit
      }
      var left = frames
      while (true) {
        val n = minOf(left, room())
        if (n > 0) {
          if (dry) since = System.nanoTime()
          dry = false
          written += n
          left -= n
          go()
        }
        // A track that doesn't play makes no room: what it took is all it takes.
        if (left == 0 || !wait || !playing) break
        changed.awaitNanos(lasts(minOf(left, size() / 2 + 1).toLong()))
        if (all[context.getLong(t)] !== this) break
        at()
      }
      (frames - left) * frame / unit
    }

  private fun Track.size() = size

  @JvmStatic
  fun reload(t: AudioTrack): Int =
    on(t) {
      if (!fixed || playing) return AudioSystem.INVALID_OPERATION
      from = 0
      read = 0
      told = 0
      going = false
      AudioSystem.SUCCESS
    }

  @JvmStatic
  fun number(t: AudioTrack, which: Int): Int =
    on(t) {
      when (which) {
        0 -> size
        1 -> capacity
        2 -> rate
        3 -> marker
        4 -> period
        5 -> read.toInt()
        6 -> (capacity * 1000L / own).toInt() + LATENCY
        7 -> gaps
        8 -> threshold
        else -> error("no number $which")
      }
    }

  @JvmStatic
  fun change(t: AudioTrack, which: Int, to: Int): Int =
    on(t) {
      when (which) {
        0 -> {
          if (fixed) return AudioSystem.INVALID_OPERATION
          size = to.coerceIn(minOf(least(own), capacity), capacity)
          changed.signalAll()
          return size
        }
        2 -> {
          if (to <= 0 || to > RATE * 2) return AudioSystem.BAD_VALUE
          rate = to
        }
        3 -> {
          marker = to
          marking = to > 0
        }
        4 -> {
          period = to
          told = read
        }
        5 -> {
          if (!fixed || playing || to !in 0..written) return AudioSystem.BAD_VALUE
          from = to
          read = 0
        }
        8 -> {
          threshold = to.coerceIn(1, capacity)
          go()
          return threshold
        }
      }
      tell()
      AudioSystem.SUCCESS
    }

  @JvmStatic
  fun loop(t: AudioTrack, start: Int, end: Int, count: Int): Int =
    on(t) {
      if (!fixed || playing) return AudioSystem.INVALID_OPERATION
      if (count != 0 && (start < 0 || end > written || end <= start || count < -1)) return AudioSystem.BAD_VALUE
      loopStart = start
      loopEnd = end
      loops = count
      AudioSystem.SUCCESS
    }

  /** The frame that sounds now, and when: nothing to tell before the first. */
  @JvmStatic
  fun time(t: AudioTrack, out: LongArray): Int =
    on(t) {
      if (!going || read == 0L) return AudioSystem.WOULD_BLOCK
      out[0] = read
      out[1] = System.nanoTime()
      AudioSystem.SUCCESS
    }

  @JvmStatic fun params(t: AudioTrack): PlaybackParams = on(t) { params }

  @JvmStatic
  fun setParams(t: AudioTrack, to: PlaybackParams) =
    on(t) {
      fun of(what: () -> Float, was: Float) = try { what() } catch (_: IllegalStateException) { was }
      val (speed, pitch) = of(to::getSpeed, params.speed) to of(to::getPitch, params.pitch)
      require(speed in 0.01f..20f && pitch in 0.01f..20f) { "arguments out of range" }
      params = PlaybackParams().allowDefaults().setSpeed(speed).setPitch(pitch)
      tell()
    }

  /** Nobody hears how loud it is: a shape is at its end at once. */
  @JvmStatic fun shape(t: AudioTrack, shape: VolumeShaper.Configuration): Int = on(t) { shape.id.takeIf { it >= 0 } ?: shapers.getAndIncrement() }

  @JvmStatic fun shaped(@Suppress("UNUSED_PARAMETER") id: Int) = state.newInstance(1f, 1f)

  /** Android's go up by 8 and are odd. */
  @JvmStatic fun session() = sessions.getAndAdd(8)

  @JvmStatic fun player() = last.incrementAndGet()

  /** Has the app told when its marker or its next period is reached. */
  private fun Track.tell() {
    teller?.cancel(false)
    if (!playing || (!marking && period <= 0)) return
    val next = listOfNotNull(marker.toLong().takeIf { marking }, (told + period).takeIf { period > 0 }).minOrNull() ?: return
    // Where it hasn't begun or ran out, as often as a phone's looks.
    val wait = if (going && !dry) lasts((next - read).coerceAtLeast(0)).coerceAtMost(TimeUnit.SECONDS.toNanos(1)) else TimeUnit.MILLISECONDS.toNanos(20)
    teller = events.schedule({ lock.withLock { reached() } }, wait, TimeUnit.NANOSECONDS)
  }

  private fun Track.reached() {
    at()
    val owner = owner.takeIf { it.get() != null } ?: return
    if (marking && marker <= read) {
      marking = false
      post.on(null, owner, MARKER, 0, 0, null)
    }
    while (period > 0 && told + period <= read) {
      told += period
      post.on(null, owner, NEW_POSITION, 0, 0, null)
    }
    tell()
  }
}
