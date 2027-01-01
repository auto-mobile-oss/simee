// The screen in memory this process shares with simee (simee#6477), for a recording or a stream while the app runs: simee's
// encoder reads each picture where it lies. The lines and the slots: crates/sim-encode/src/run_frames.rs. Nothing is drawn
// for it while nobody watches or nothing changes, and the app waits for no slot: a frame without one is dropped and counted,
// as is one that comes while the last is still drawn, which a thread of this file's does.
package simee.host

import android.graphics.RecordingCanvas
import android.os.Handler
import android.os.Looper
import android.system.Os
import android.system.OsConstants
import android.system.StructMsghdr
import java.io.FileDescriptor
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.ByteOrder

/** This process's standard input, which is a socket of simee's. The app finds nothing where it was. */
fun takeInput(): FileDescriptor {
  val socket = Os.dup(FileDescriptor.`in`)
  // A pipe that is at its end: the sandbox lets nobody open /dev/null.
  val (nothing, end) = Os.pipe()
  Os.dup2(nothing, 0)
  Os.close(nothing)
  Os.close(end)
  return socket
}

class Frames {
  private val socket = takeInput()
  private val out = FileOutputStream(socket)
  private val main = Handler(Looper.getMainLooper())
  private val slots: List<ByteBuffer>

  /** The frame simee has in each slot, or 0. */
  private val had: LongArray
  private val renderers = HashMap<Pair<Int, Int>, OffScreen>()
  private val drawing = java.util.concurrent.Executors.newSingleThreadExecutor { Thread(it, "frame").apply { isDaemon = true } }

  /** Whether the last frame is still drawn. */
  @Volatile private var busy = false
  private var told = 0L
  @Volatile private var last = "0 0"
  private var dropped = 0L

  /** Whether the app's newest frame is still to be drawn. */
  private var late = false

  /** Whether [again] is called when the next frame is [due]. */
  private var waiting = false

  /** When the next frame is to be drawn. */
  private var due = 0L

  /** The longest side and the rate somebody has use for; nobody watches while it is null. */
  @Volatile private var watched: Pair<Int, Int>? = null

  /** Whether simee is to get the screen though nothing on it changed: it has just begun to watch, or a frame was dropped. */
  @Volatile private var owed = false

  init {
    val first = ByteBuffer.allocateDirect(512)
    val message = StructMsghdr(null, arrayOf(first), null, 0)
    val n = Os.recvmsg(socket, message, 0)
    val text = ByteArray(maxOf(n, 0)).also { first.position(0); first.get(it) }.decodeToString()
    val memory = FileDescriptor().apply { set("descriptor", ByteBuffer.wrap(message.msg_control!![0].cmsg_data).order(ByteOrder.nativeOrder()).int) }
    val (count, size) = text.substringBefore('\n').removePrefix("ring ").split(' ').map { it.toInt() }
    val at = Os.mmap(0, count.toLong() * size, OsConstants.PROT_READ or OsConstants.PROT_WRITE, OsConstants.MAP_SHARED, memory, 0)
    Os.close(memory)
    val buffer = Class.forName("java.nio.DirectByteBuffer").getDeclaredConstructor(java.lang.Long.TYPE, Integer.TYPE).apply { isAccessible = true }
    slots = List(count) { buffer.newInstance(at + it * size.toLong(), size) as ByteBuffer }
    had = LongArray(count)
    Thread({ listen(text.substringAfter('\n')) }, "frames").apply { isDaemon = true }.start()
  }

  private fun listen(first: String) {
    var rest = first
    val from = FileInputStream(socket)
    val some = ByteArray(4096)
    try {
      while (true) {
        val lines = rest.split('\n')
        rest = lines.last()
        lines.dropLast(1).forEach(::hear)
        val n = from.read(some)
        if (n < 0) break
        rest += String(some, 0, n)
      }
    } catch (_: IOException) {}
    watched = null
  }

  private fun hear(line: String) {
    when {
      line.startsWith("watch ") -> {
        val (side, rate) = line.split(' ').drop(1).map { it.toInt() }
        owed = rate > 0
        watched = if (rate > 0) side to rate else null
      }
      line.startsWith("release ") -> {
        val seq = line.substring(8).toLong()
        synchronized(had) { had.indexOf(seq).let { if (it >= 0) had[it] = 0 } }
      }
    }
    wake()
  }

  /** Draws the screen again, when it is owed and nothing the app does next may come soon. */
  var again: () -> Unit = {}

  private fun wake() {
    if (owed) main.post { if (owed && !busy) again() }
  }

  val isWatched get() = watched != null

  /** Whether the screen as it is now is to be drawn for simee, when it [changed] or not. */
  fun wants(changed: Boolean) = watched != null && (changed || owed)

  /**
   * Has [paint] draw a screen of [w] by [h] and hands it over, if there is a slot for it, in the size somebody has use for.
   * The frame began at [began], on System.nanoTime()'s clock. The app goes on as soon as the renderer has what it draws
   * from; with [pictures], bitmaps the app may draw into next, only when all is drawn.
   */
  fun show(w: Int, h: Int, began: Long, changed: Boolean, pictures: Boolean, paint: (RecordingCanvas) -> Unit) {
    val (side, rate) = watched ?: return
    owed = true // Until it is drawn: else the last picture before a pause might never come.
    // The app's own frames may come more often: of 100 a second 60 are drawn, and not every other one.
    val each = 1_000_000_000L / rate
    val now = System.nanoTime()
    if (now < due - each / 5) {
      // The app may have nothing more to do: this one is drawn when its time comes.
      if (!waiting) main.postDelayed({ waiting = false; if (owed && !busy) again() }, (due - now) / 1_000_000 + 1)
      waiting = true
      return
    }
    // No room for the one before this either: that one is never drawn.
    if (changed && late) dropped++
    val scale = minOf(1f, side.toFloat() / maxOf(w, h))
    val (pw, ph) = listOf(w, h).map { maxOf(2, (it * scale).toInt() and 1.inv()) }
    val stride = (pw * 4 + 63) / 64 * 64
    if (stride.toLong() * ph > slots[0].capacity()) return
    val slot = if (busy) -1 else synchronized(had) { had.indexOf(0).also { if (it >= 0) had[it] = told + 1 } }
    if (slot < 0) {
      late = true
      return
    }
    due = maxOf(due + each, now)
    owed = false
    late = false
    busy = true
    val missed = dropped
    val seq = ++told
    val to = renderers.getOrPut(pw to ph) { OffScreen(pw, ph, scale) }
    val t0 = System.nanoTime()
    to.record(paint)
    val t1 = System.nanoTime()
    val was = began
    val goOn = java.util.concurrent.CountDownLatch(1)
    drawing.execute {
      try {
        to.render(if (pictures) null else goOn::countDown) {
          val t2 = System.nanoTime()
          copy(it, slots[slot].duplicate(), stride, pw, ph)
          last = "${(t2 - t1) / 1000} ${(System.nanoTime() - t2) / 1000}"
        }
        out.write("frame $seq $slot $pw $ph ${(System.nanoTime() - began) / 1000} $missed 1\n".toByteArray())
      } catch (t: Throwable) {
        // simee is gone, or this screen can't be drawn: the run goes on without its frames.
        if (t !is IOException) println(t.stackTraceToString())
        watched = null
      }
      busy = false
      goOn.countDown()
      wake()
    }
    goOn.await()
    println("TT ${(t0 - was) / 1000} ${(t1 - t0) / 1000} ${(System.nanoTime() - t1) / 1000} $last")
  }

  private fun copy(plane: android.media.Image.Plane, into: ByteBuffer, stride: Int, w: Int, h: Int) {
    val from = plane.buffer.duplicate()
    if (plane.rowStride == stride) {
      from.limit(stride * h)
      into.put(from)
    } else for (y in 0 until h) {
      from.limit(y * plane.rowStride + w * 4).position(y * plane.rowStride)
      into.position(y * stride)
      into.put(from)
    }
  }
}
