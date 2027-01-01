// The screen in memory this process shares with simee (simee#6477), for a recording or a stream while the app runs: simee's
// encoder reads each picture where it lies. The lines and the slots: crates/sim-encode/src/run_frames.rs. Nothing is drawn
// for it while nobody watches or nothing changes, and the app waits for no slot: a frame without one is dropped and counted.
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
  val nothing = Os.open("/dev/null", OsConstants.O_RDONLY, 0)
  Os.dup2(nothing, 0)
  Os.close(nothing)
  return socket
}

/** How many frames a second are drawn at most: an encoder's 60, with room for a clock that is off. */
private const val LEAST_BETWEEN_NS = 1_000_000_000L / 75

class Frames {
  private val socket = takeInput()
  private val out = FileOutputStream(socket)
  private val main = Handler(Looper.getMainLooper())
  private val slots: List<ByteBuffer>

  /** The frame simee has in each slot, or 0. */
  private val had: LongArray
  private var renderer: OffScreen? = null
  private var told = 0L
  private var dropped = 0L
  private var last = 0L

  @Volatile private var watched = false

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
    watched = false
  }

  private fun hear(line: String) {
    when {
      line == "watch 1" -> { owed = true; watched = true }
      line == "watch 0" -> watched = false
      line.startsWith("release ") -> {
        val seq = line.substring(8).toLong()
        synchronized(had) { had.indexOf(seq).let { if (it >= 0) had[it] = 0 } }
      }
    }
    // The main thread may wait for a message with nothing to do.
    if (owed) main.post {}
  }

  /** Whether the screen as it is now is to be drawn for simee, when it [changed] or not. */
  fun wants(changed: Boolean) = watched && (changed || owed)

  /**
   * Has [paint] draw a screen of [w] by [h] and hands it over, if there is a slot for it. The frame began at [began], on
   * System.nanoTime()'s clock.
   */
  fun show(w: Int, h: Int, began: Long, paint: (RecordingCanvas) -> Unit) {
    val stride = (w * 4 + 63) / 64 * 64
    if (stride.toLong() * h > slots[0].capacity()) return
    owed = true // Until it is drawn: else the last picture before a pause might never come.
    if (began - last < LEAST_BETWEEN_NS) return
    val slot = synchronized(had) { had.indexOf(0).also { if (it >= 0) had[it] = told + 1 } }
    if (slot < 0) {
      dropped++
      last = began
      return
    }
    last = began
    owed = false
    val to = renderer?.takeIf { it.w == w && it.h == h } ?: OffScreen(w, h).also { renderer = it }
    Spans.of("frame") {
      to.render(paint) { plane ->
        val from = plane.buffer.duplicate()
        val into = slots[slot].duplicate()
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
    val age = (System.nanoTime() - began) / 1000
    try {
      out.write("frame ${++told} $slot $w $h $age $dropped 1\n".toByteArray())
    } catch (_: IOException) {
      watched = false
    }
  }
}
