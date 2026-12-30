// Android's video decoders (#5702). A phone's are in a system process of their own; here a process of simee's decodes,
// confined as the app is, and is asked over two named pipes in the run's folder (src/codecs.rs has them made, and
// crates/sim-camera/src/codec.rs says what goes through). This has a MediaCodec's states, buffers and callbacks, and
// gives its pictures to the app's Surface when the app says. Sound goes the same way, as 16-bit samples. There are no
// encoders: the list of codecs doesn't have any, which is what an app looks at.
package simee.host

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecInfo.CodecCapabilities
import android.media.MediaCodecInfo.CodecProfileLevel
import android.media.MediaCodecList
import android.media.MediaFormat
import android.view.Surface
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.lang.ref.WeakReference
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.channels.FileChannel
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ConcurrentLinkedDeque
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.ScheduledThreadPoolExecutor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.thread
import kotlin.concurrent.withLock

/** The process that decodes. */
private object Decoding {
  const val OPEN = 1
  const val DECODE = 2
  const val DRAIN = 3
  const val RESET = 4
  const val CLOSE = 5
  private const val FAILED = -1

  /** [colors] is as in codec.rs. Of sound, [width] is the rate and [height] the number of channels. */
  class Picture(val width: Int, val height: Int, val time: Long, val colors: Int, val bytes: ByteBuffer)

  lateinit var folder: File
  private var said: FileChannel? = null
  private var asked: FileChannel? = null

  /** Buffers of pictures that were shown. */
  private val spare = ConcurrentLinkedDeque<ByteBuffer>()

  private fun numbers(size: Int) = ByteBuffer.allocateDirect(size).order(ByteOrder.LITTLE_ENDIAN)

  private fun read(into: ByteBuffer): ByteBuffer {
    while (into.hasRemaining()) if (said!!.read(into) < 0) throw IOException("the process that decodes ended")
    return into.apply { flip() }
  }

  private fun int() = read(numbers(4)).int

  @Synchronized
  fun ask(what: Int, id: Int, flag: Int = 0, time: Long = 0, bytes: ByteArray = ByteArray(0)): List<Picture> {
    if (said == null) {
      // The answers' first: opening waits until the pipe is there at its other end.
      said = FileInputStream(File(folder, "codecs.say")).channel
      asked = FileOutputStream(File(folder, "codecs.ask")).channel
    }
    val request = numbers(18 + bytes.size).put(what.toByte()).putInt(id).put(flag.toByte()).putLong(time).putInt(bytes.size).put(bytes)
    request.flip()
    while (request.hasRemaining()) asked!!.write(request)
    val n = int()
    if (n == FAILED) throw IOException(ByteArray(int()).also { read(ByteBuffer.allocateDirect(it.size)).get(it) }.decodeToString())
    return List(n) {
      val head = read(numbers(24))
      val (width, height) = head.int to head.int
      val time = head.long
      Picture(width, height, time, head.int, read(taken(head.int)))
    }
  }

  private fun taken(size: Int): ByteBuffer {
    val b = spare.poll()?.takeIf { it.capacity() >= size } ?: ByteBuffer.allocateDirect(size).order(ByteOrder.nativeOrder())
    return b.apply { clear(); limit(size) }
  }

  fun give(back: ByteBuffer) {
    if (spare.size < 8) spare += back
  }
}

object Codecs {
  private const val CONFIG = MediaCodec.BUFFER_FLAG_CODEC_CONFIG
  private const val END = MediaCodec.BUFFER_FLAG_END_OF_STREAM
  private const val INPUTS = 4
  private const val OUTPUTS = 4
  private const val LEAST_INPUT = 1 shl 20
  private const val LEAST_SOUND = 1 shl 15
  private const val MOST_INPUT = 16 shl 20

  // MediaCodec.java's events.
  private const val CALLBACK = 1
  private const val RENDERED = 3
  private const val ON_INPUT = 1
  private const val ON_OUTPUT = 2
  private const val ON_ERROR = 3
  private const val ON_FORMAT = 4

  /** A decoder an app can find: named as Android names its own in software. */
  private class Kind(val name: String, val type: String, val profiles: IntArray, val level: Int, val sound: Map<String, Any>? = null)

  private val known =
    listOf(
      Kind("c2.android.avc.decoder", MediaFormat.MIMETYPE_VIDEO_AVC,
        intArrayOf(CodecProfileLevel.AVCProfileBaseline, CodecProfileLevel.AVCProfileConstrainedBaseline, CodecProfileLevel.AVCProfileMain,
          CodecProfileLevel.AVCProfileHigh, CodecProfileLevel.AVCProfileConstrainedHigh), CodecProfileLevel.AVCLevel51),
      Kind("c2.android.vp8.decoder", MediaFormat.MIMETYPE_VIDEO_VP8, intArrayOf(CodecProfileLevel.VP8ProfileMain), CodecProfileLevel.VP8Level_Version0),
      Kind("c2.android.vp9.decoder", MediaFormat.MIMETYPE_VIDEO_VP9, intArrayOf(CodecProfileLevel.VP9Profile0), CodecProfileLevel.VP9Level51),
      Kind("c2.android.av1.decoder", MediaFormat.MIMETYPE_VIDEO_AV1, intArrayOf(CodecProfileLevel.AV1ProfileMain8), CodecProfileLevel.AV1Level51),
      Kind("c2.android.aac.decoder", MediaFormat.MIMETYPE_AUDIO_AAC,
        intArrayOf(CodecProfileLevel.AACObjectLC, CodecProfileLevel.AACObjectHE, CodecProfileLevel.AACObjectHE_PS, CodecProfileLevel.AACObjectLD,
          CodecProfileLevel.AACObjectELD), 0,
        mapOf("sample-rate-ranges" to "7350,8000,11025,12000,16000,22050,24000,32000,44100,48000", "max-channel-count" to "8", "bitrate-range" to "8000-960000")),
      Kind("c2.android.opus.decoder", MediaFormat.MIMETYPE_AUDIO_OPUS, IntArray(0), 0,
        mapOf("sample-rate-ranges" to "8000,12000,16000,24000,48000", "max-channel-count" to "8", "bitrate-range" to "6000-510000")),
    )
  private var kinds = emptyList<Kind>()

  private enum class State { NEW, CONFIGURED, RUNNING, FLUSHED, FAILED, RELEASED }

  private class Output(val time: Long, val flags: Int, val picture: Decoding.Picture?, val format: Map<String, Any>?)

  /** What the app queued; [bytes] is a copy. */
  private class Job(val round: Int, val input: Int, val bytes: ByteArray, val time: Long, val flags: Int)

  private class Codec(val owner: WeakReference<MediaCodec>, val kind: Kind, val id: Int) {
    val lock = ReentrantLock()
    val changed = lock.newCondition()!!
    var state = State.NEW
    var format = emptyMap<String, Any>()
    var surface: Long? = null
    var async = false
    var tellRendered = false
    var inputs = emptyList<ByteBuffer>()
    /** Those the app may fill, and those it has been given. */
    val free = ArrayDeque<Int>()
    val filling = HashSet<Int>()
    val outputs = arrayOfNulls<Output>(OUTPUTS)
    /** Outputs nobody asked for yet, and a new format as MediaCodec.INFO_OUTPUT_FORMAT_CHANGED. */
    val ready = ArrayDeque<Int>()
    var shape: Map<String, Any>? = null
    /** Another after each flush and stop: what was asked for before is for nobody then. */
    var round = 0
    var jobs = LinkedBlockingQueue<Job>()
    /** The next unit is the first since the start or a flush. */
    var first = true
    /** The process that decodes knows what the format says of the sound. */
    var told = false
    var failure: Throwable? = null

    /** What a stream needs before its first picture, when the format has it: H.264's parameter sets. */
    fun head() = if (kind.type != MediaFormat.MIMETYPE_VIDEO_AVC) ByteArray(0) else said().fold(ByteArray(0)) { all, b -> all + b }

    /** What the format has of what its container says of a stream. */
    fun said(): List<ByteArray> =
      generateSequence(0) { it + 1 }.map { format["csd-$it"] as? ByteBuffer }.takeWhile { it != null }
        .map { b -> ByteArray(b!!.limit()).also { b.duplicate().apply { position(0) }.get(it) } }.toList()
  }

  private val all = ConcurrentHashMap<Long, Codec>()
  private val last = AtomicInteger()
  private val post by lazy { method(MediaCodec::class.java, "postEventFromNative", 4) }
  private val context by lazy { field(MediaCodec::class.java, "mNativeContext") }
  private val screen by lazy { ScheduledThreadPoolExecutor(1) { r -> Thread(r, "video").apply { isDaemon = true } } }

  fun install(work: File) {
    Decoding.folder = work
    val here = File(work, "codecs.txt").takeIf { it.isFile }?.readLines().orEmpty()
    kinds = known.filter { it.type in here }
    check(Natives.codecs(MediaCodec::class.java, MediaCodecList::class.java, javaClass)) { "MediaCodec's natives were not replaced" }
  }

  private fun of(c: MediaCodec): Codec = all[context.getLong(c)] ?: throw IllegalStateException("the codec is released already")

  private inline fun <T> on(c: MediaCodec, vararg states: State, what: Codec.() -> T): T =
    of(c).run {
      lock.withLock {
        if (state == State.FAILED && State.FAILED !in states) throw error(failure)
        check(state in states) { "the codec is $state" }
        what()
      }
    }

  private fun error(e: Throwable?): MediaCodec.CodecException =
    MediaCodec.CodecException::class.java.getDeclaredConstructor(Int::class.java, Int::class.java, String::class.java).apply { isAccessible = true }
      .newInstance(Int.MIN_VALUE, 0, e?.message ?: "it failed")

  private fun Codec.tell(what: Int, kind: Int, index: Int, with: Any?) {
    owner.get()?.let { post.on(it, what, kind, index, with) }
  }

  // MediaCodec's natives, each under its own name (hostapp.c).

  @JvmStatic
  fun setup(c: MediaCodec, name: String, isType: Boolean, encoder: Boolean) {
    val kind = kinds.firstOrNull { if (isType) it.type.equals(name, true) && !encoder else it.name == name }
      ?: throw IllegalArgumentException("Failed to initialize $name, error 0xfffffffe (NAME_NOT_FOUND)")
    val id = last.incrementAndGet()
    all[id.toLong()] = Codec(WeakReference(c), kind, id)
    context.setLong(c, id.toLong())
  }

  @JvmStatic
  fun configure(c: MediaCodec, keys: Array<String>?, values: Array<Any>?, surface: Surface?, flags: Int) =
    on(c, State.NEW) {
      require(flags and MediaCodec.CONFIGURE_FLAG_ENCODE == 0) { "${kind.name} is a decoder" }
      val format = keys.orEmpty().zip(values.orEmpty()).toMap()
      fun has(key: String) = (format[key] as? Int ?: 0) > 0
      if (kind.sound != null) require(has("sample-rate") && has("channel-count")) { "a sound has a rate and channels" }
      else require(has("width") && has("height")) { "a video has a width and a height" }
      this.format = format
      show(surface)
      state = State.CONFIGURED
    }

  private fun Codec.show(on: Surface?) {
    val number = on?.let { Surfaces.numberOf(it) ?: throw IllegalArgumentException("The surface has been released") }
    number?.let { Surfaces.hold(it) }
    surface?.let { Surfaces.release(it) }
    surface = number
  }

  @JvmStatic fun surface(c: MediaCodec, to: Surface) = on(c, State.CONFIGURED, State.RUNNING, State.FLUSHED) { show(to) }

  @JvmStatic
  fun start(c: MediaCodec) =
    on(c, State.CONFIGURED, State.FLUSHED) {
      if (state == State.CONFIGURED) {
        try {
          Decoding.ask(Decoding.OPEN, id, (if (surface != null) 1 else 0) or colors(), 0, kind.type.toByteArray())
        } catch (e: IOException) {
          throw error(e)
        }
        val size = maxOf(format["max-input-size"] as? Int ?: 0, (format["width"] as? Int ?: 0) * (format["height"] as? Int ?: 0) * 3 / 4, if (kind.sound != null) LEAST_SOUND else LEAST_INPUT).coerceAtMost(MOST_INPUT)
        inputs = List(INPUTS) { ByteBuffer.allocateDirect(size).order(ByteOrder.nativeOrder()) }
        val queue = LinkedBlockingQueue<Job>().also { jobs = it }
        thread(name = "MediaCodec_$id", isDaemon = true) { while (true) work(queue.take().takeIf { it.round >= 0 } ?: break) }
      }
      state = State.RUNNING
      offer()
    }

  /** What the app says of the video's colors, as codec.rs takes it: which red, green and blue there are to its planes, and their range. */
  private fun Codec.colors(): Int {
    val standard = when (format["color-standard"]) {
      MediaFormat.COLOR_STANDARD_BT709 -> 4
      MediaFormat.COLOR_STANDARD_BT601_PAL, MediaFormat.COLOR_STANDARD_BT601_NTSC -> 2
      else -> 0
    }
    return standard or when (format["color-range"]) {
      MediaFormat.COLOR_RANGE_LIMITED -> 8
      MediaFormat.COLOR_RANGE_FULL -> 16
      else -> 0
    }
  }

  /** Has the app fill every input. */
  private fun Codec.offer() = inputs.indices.forEach { offer(it) }

  private fun Codec.offer(input: Int) {
    if (async) {
      filling += input
      tell(CALLBACK, ON_INPUT, input, null)
    } else free += input
    changed.signalAll()
  }

  @JvmStatic
  fun flush(c: MediaCodec) =
    on(c, State.RUNNING, State.FLUSHED) {
      forget()
      try {
        Decoding.ask(Decoding.RESET, id)
      } catch (e: IOException) {
        throw error(e)
      }
      // With callbacks, the app says when it goes on.
      if (async) state = State.FLUSHED else offer()
    }

  private fun Codec.forget() {
    round++
    first = true
    jobs.clear()
    free.clear()
    filling.clear()
    ready.clear()
    outputs.fill(null)
    changed.signalAll()
  }

  /** Back to before it was configured. */
  @JvmStatic
  fun reset(c: MediaCodec) = of(c).run { lock.withLock { end(State.NEW) } }

  @JvmStatic
  fun stop(c: MediaCodec) = reset(c)

  @JvmStatic
  fun release(c: MediaCodec) {
    val was = all.remove(context.getLong(c)) ?: return
    context.setLong(c, 0)
    was.lock.withLock { was.end(State.RELEASED) }
  }

  private fun Codec.end(to: State) {
    val ran = state != State.NEW && state != State.CONFIGURED
    forget()
    jobs.add(Job(-1, 0, ByteArray(0), 0, 0))
    // It has closed already when the process that decodes is gone.
    if (ran) runCatching { Decoding.ask(Decoding.CLOSE, id) }
    show(null)
    shape = null
    told = false
    failure = null
    async = false
    state = to
  }

  @JvmStatic
  fun queue(c: MediaCodec, index: Int, offset: Int, size: Int, time: Long, flags: Int) =
    on(c, State.RUNNING) {
      if (!filling.remove(index)) throw error(IllegalArgumentException("input $index is not the app's"))
      val from = inputs[index].duplicate()
      require(offset >= 0 && size >= 0 && offset + size <= from.capacity()) { "$size bytes from $offset are not in the buffer" }
      from.clear()
      from.position(offset)
      jobs.add(Job(round, index, ByteArray(size).also { from.get(it) }, time, flags))
      Unit
    }

  private fun Codec.work(job: Job) {
    val unit =
      lock.withLock {
        if (job.round != round || state != State.RUNNING) return
        // Its bytes were copied: the app can fill it again.
        offer(job.input)
        if (first && job.bytes.isNotEmpty() && job.flags and CONFIG == 0) (head() + job.bytes).also { first = false } else job.bytes
      }
    try {
      if (kind.sound != null && !told) {
        said().forEach { ask(job, Decoding.DECODE, it, 1) ?: return }
        told = true
      }
      val flag = if (kind.sound != null && job.flags and CONFIG != 0) 1 else 0
      if (unit.isNotEmpty()) ask(job, Decoding.DECODE, unit, flag)?.forEach { if (!out(job, it)) return }
      if (job.flags and END != 0) {
        ask(job, Decoding.DRAIN, ByteArray(0))?.forEach { if (!out(job, it)) return }
        put(job, Output(job.time, END, null, shape))
      }
    } catch (e: IOException) {
      lock.withLock {
        if (job.round != round) return
        state = State.FAILED
        failure = e
        if (async) tell(CALLBACK, ON_ERROR, 0, error(e))
        changed.signalAll()
      }
    }
  }

  /** Asks, unless the codec was flushed or ended: then nobody waits for it, and what it is asked next must not come after this. */
  private fun Codec.ask(job: Job, what: Int, bytes: ByteArray, flag: Int = 0): List<Decoding.Picture>? =
    synchronized(Decoding) { if (job.round != round) null else Decoding.ask(what, id, flag, job.time, bytes) }

  private fun Codec.out(job: Job, p: Decoding.Picture): Boolean {
    val now = shape
    val sound = kind.sound != null
    if (now == null || now[if (sound) "sample-rate" else "width"] != p.width || now[if (sound) "channel-count" else "height"] != p.height) {
      lock.withLock {
        if (job.round != round) return false
        val made = if (sound) mapOf<String, Any>("mime" to "audio/raw", "sample-rate" to p.width, "channel-count" to p.height)
        else mapOf<String, Any>("mime" to "video/raw", "width" to p.width, "height" to p.height, "stride" to p.width, "slice-height" to p.height,
          "crop-left" to 0, "crop-top" to 0, "crop-right" to p.width - 1, "crop-bottom" to p.height - 1,
          "color-format" to CodecCapabilities.COLOR_FormatYUV420Planar, "color-standard" to if (p.colors and 4 != 0) MediaFormat.COLOR_STANDARD_BT709 else MediaFormat.COLOR_STANDARD_BT601_NTSC,
          "color-range" to if (p.colors and 16 != 0) MediaFormat.COLOR_RANGE_FULL else MediaFormat.COLOR_RANGE_LIMITED, "color-transfer" to MediaFormat.COLOR_TRANSFER_SDR_VIDEO)
        shape = made
        if (async) tell(CALLBACK, ON_FORMAT, 0, HashMap(made)) else ready += MediaCodec.INFO_OUTPUT_FORMAT_CHANGED
      }
    }
    return put(job, Output(p.time, 0, p, shape))
  }

  /** Has the app take [o] once there is room, as a phone's codec waits for its buffers; false when it was flushed meanwhile. */
  private fun Codec.put(job: Job, o: Output): Boolean =
    lock.withLock {
      while (job.round == round && outputs.none { it == null }) changed.await()
      if (job.round != round) return false
      val at = outputs.indexOfFirst { it == null }
      outputs[at] = o
      if (async) tell(CALLBACK, ON_OUTPUT, at, MediaCodec.BufferInfo().apply { fill(o) }) else ready += at
      changed.signalAll()
      true
    }

  private fun MediaCodec.BufferInfo.fill(o: Output) = set(0, o.picture?.run { if (colors == 0) bytes.limit() else width * height * 3 / 2 } ?: 0, o.time, o.flags)

  /** Waits as long as [us] says, or for ever below 0, until [what] is there. */
  private fun Codec.await(us: Long, what: () -> Boolean): Boolean {
    var left = if (us < 0) Long.MAX_VALUE else TimeUnit.MICROSECONDS.toNanos(us)
    val was = round
    while (!what()) {
      if (left <= 0) return false
      left = changed.awaitNanos(left)
      if (state == State.FAILED) throw error(failure)
      check(round == was) { "the codec was flushed or stopped" }
    }
    return true
  }

  @JvmStatic
  fun input(c: MediaCodec, us: Long): Int =
    on(c, State.RUNNING) {
      check(!async) { "a codec with callbacks gives no buffers itself" }
      if (await(us) { free.isNotEmpty() }) free.removeFirst().also { filling += it } else MediaCodec.INFO_TRY_AGAIN_LATER
    }

  @JvmStatic
  fun output(c: MediaCodec, info: MediaCodec.BufferInfo, us: Long): Int =
    on(c, State.RUNNING) {
      check(!async) { "a codec with callbacks gives no buffers itself" }
      if (!await(us) { ready.isNotEmpty() }) return MediaCodec.INFO_TRY_AGAIN_LATER
      ready.removeFirst().also { if (it >= 0) info.fill(outputs[it]!!) }
    }

  /** Gives an output back; [render] shows it first, at System.nanoTime()'s [at] when [timed]. */
  @JvmStatic
  fun show(c: MediaCodec, index: Int, render: Boolean, timed: Boolean, at: Long) =
    on(c, State.RUNNING) {
      val o = outputs.getOrNull(index)?.takeIf { index !in ready } ?: throw error(IllegalArgumentException("output $index is not the app's"))
      outputs[index] = null
      changed.signalAll()
      val p = o.picture ?: return
      val to = surface
      if (!render || to == null) return Decoding.give(p.bytes)
      // No farther than a second, as Android has it: a time beyond that is no time.
      val wait = if (timed) (at - System.nanoTime()).takeIf { it in 0..1_000_000_000 } ?: 0 else 0
      screen.schedule({
        Surfaces.give(to, p.bytes, p.width, p.height, android.graphics.PixelFormat.RGBA_8888)
        Decoding.give(p.bytes)
        if (tellRendered) tell(RENDERED, 0, 0, hashMapOf<String, Any>("0-media-time-us" to o.time, "0-system-nano" to System.nanoTime()))
      }, wait, TimeUnit.NANOSECONDS)
      Unit
    }

  @JvmStatic
  fun format(c: MediaCodec, input: Boolean): Map<String, Any> =
    on(c, State.CONFIGURED, State.RUNNING, State.FLUSHED) { HashMap(if (input) format + ("mime" to kind.type) else shape ?: (format + ("mime" to if (kind.sound != null) "audio/raw" else "video/raw"))) }

  @JvmStatic
  fun formatOf(c: MediaCodec, index: Int): Map<String, Any> = on(c, State.RUNNING) { HashMap(requireNotNull(outputs.getOrNull(index)) { "no output $index" }.format ?: format) }

  /** What an app gets of [b]: MediaCodec.java frees that later, which must not free [b] itself, so it only has the address, as a phone's. */
  private fun view(b: ByteBuffer): ByteBuffer =
    (viewed.newInstance(address.getLong(b), b.limit()) as ByteBuffer).order(ByteOrder.nativeOrder())

  private val address by lazy { field(java.nio.Buffer::class.java, "address") }
  private val viewed by lazy { Class.forName("java.nio.DirectByteBuffer").getDeclaredConstructor(Long::class.java, Int::class.java).apply { isAccessible = true } }

  @JvmStatic
  fun buffer(c: MediaCodec, input: Boolean, index: Int): ByteBuffer? =
    on(c, State.RUNNING) {
      val b = if (input) inputs.getOrNull(index)?.takeIf { index in filling } else outputs.getOrNull(index)?.takeIf { surface == null }?.picture?.bytes
      b?.let(::view)
    }

  @JvmStatic
  fun buffers(c: MediaCodec, input: Boolean): Array<ByteBuffer?> =
    on(c, State.RUNNING) { if (input) Array(INPUTS) { view(inputs[it]) } else Array(OUTPUTS) { outputs[it]?.picture?.bytes?.let(::view) } }

  @JvmStatic fun name(c: MediaCodec): String = of(c).kind.name

  @JvmStatic fun info(c: MediaCodec): MediaCodecInfo = method(MediaCodecList::class.java, "getInfoFor", 1).on(null, name(c)) as MediaCodecInfo

  @JvmStatic fun callback(c: MediaCodec, to: MediaCodec.Callback?) = on(c, State.NEW, State.CONFIGURED) { async = to != null }

  @JvmStatic fun rendered(c: MediaCodec, on: Boolean) = of(c).run { lock.withLock { tellRendered = on } }

  /** What an app may ask of one that runs (a bit rate, a priority, how it scales) changes nothing here. */
  @JvmStatic fun parameters(c: MediaCodec) = on(c, State.CONFIGURED, State.RUNNING, State.FLUSHED) {}

  // MediaCodecList's.

  @JvmStatic fun count() = kinds.size

  @JvmStatic fun nameAt(i: Int) = kinds[i].name

  /** In software only. */
  @JvmStatic fun attributes(@Suppress("UNUSED_PARAMETER") i: Int) = 4

  @JvmStatic fun types(i: Int) = arrayOf(kinds[i].type)

  @JvmStatic
  fun capabilities(i: Int, type: String): CodecCapabilities {
    val k = kinds[i]
    require(k.type.equals(type, true)) { "${k.name} has no $type" }
    val profiles = k.profiles.map { p -> CodecProfileLevel().apply { profile = p; level = k.level } }.toTypedArray()
    val colors = if (k.sound != null) IntArray(0) else intArrayOf(CodecCapabilities.COLOR_FormatYUV420Flexible, CodecCapabilities.COLOR_FormatYUV420Planar, CodecCapabilities.COLOR_FormatSurface)
    val limits = if (k.sound != null) HashMap(k.sound + ("max-concurrent-instances" to "32")) else hashMapOf<String, Any>("size-range" to "2x2-4096x4096", "alignment" to "2x2", "block-size" to "16x16", "block-count-range" to "1-36864",
      "blocks-per-second-range" to "1-983040", "bitrate-range" to "1-120000000", "feature-adaptive-playback" to 0, "max-concurrent-instances" to "16")
    return CodecCapabilities::class.java.getDeclaredConstructor(Array<CodecProfileLevel>::class.java, IntArray::class.java, Boolean::class.java, Map::class.java, Map::class.java)
      .apply { isAccessible = true }.newInstance(profiles, colors, false, hashMapOf<String, Any>("mime" to k.type), limits)
  }

  @JvmStatic fun settings(): Map<String, Any> = HashMap()

  @JvmStatic fun find(name: String) = kinds.indexOfFirst { it.name == name }.also { require(it >= 0) { "no codec $name" } }
}
