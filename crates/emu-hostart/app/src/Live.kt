// A run that stays (`prototype` on host ART, simee#5769): the app goes on, and takes a changed spec from the host over
// the one socket that is this process's standard input. Its lines are the app's agent's (`AppAttachStreams` in
// ondevice/android/prototype-app-shell); this program adds its own, of the type "host", and reads none.
package simee.host

import android.app.ActivityThread
import android.os.Handler
import android.os.Looper
import android.system.Os
import android.system.OsConstants
import java.io.ByteArrayOutputStream
import java.io.FileDescriptor
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.util.concurrent.LinkedBlockingQueue
import org.json.JSONArray
import org.json.JSONObject

/** The most of one line that is kept while its end hasn't come: the host reads none that is longer. */
private const val MAX_LINE = 16 shl 20

/** How long the app has to end once the host is gone. */
private const val LAST_WORDS_MS = 2000L

/** How long a change gets to come to rest before what is on the screen is told: an animation may never end. */
private const val AT_MOST_MS = 1500L

class Live {
  private val socket: FileDescriptor = Os.dup(FileDescriptor.`in`)
  private val out = FileOutputStream(socket)
  private val main = Handler(Looper.getMainLooper())
  private val given = Given()

  /** The host closed the socket or ended, or the app's agent gave up. */
  @Volatile private var over = false

  /** When the last bytes for the app came. */
  @Volatile private var asked = 0L

  /** How many lines the app has sent, and when the last went. The host counts them too, and so knows which a screen follows. */
  @Volatile private var lines = 0L
  @Volatile private var answered = 0L

  init {
    // The app finds nothing where the socket was.
    val nothing = Os.open("/dev/null", OsConstants.O_RDONLY, 0)
    Os.dup2(nothing, 0)
    Os.close(nothing)
    thread("host-read") {
      val from = FileInputStream(socket)
      val some = ByteArray(1 shl 16)
      try {
        while (true) {
          val n = from.read(some)
          if (n < 0) break
          asked = System.nanoTime()
          given.put(some.copyOf(n))
        }
      } catch (_: IOException) {}
      end()
    }
  }

  private fun thread(name: String, run: () -> Unit) = Thread(run, name).apply { isDaemon = true }.start()

  private fun end() {
    if (over) return
    over = true
    given.close()
    main.post {}
    // The app's main thread may be the one that hangs.
    thread("host-gone") {
      Thread.sleep(LAST_WORDS_MS)
      Runtime.getRuntime().halt(0)
    }
  }

  /** Whole lines only: the app's and this program's come from different threads. */
  @Synchronized
  private fun send(line: ByteArray) =
    try {
      out.write(line)
    } catch (_: IOException) {
      end()
    }

  /** Tells the host what HostApp also writes to the results, and what happens on the screen after. */
  fun tell(event: String, o: JSONObject) = send("${JSONObject(o.toString()).put("type", "host").put("event", event)}\n".toByteArray())

  /** Gives the app its agent's streams, before its first activity: what the app shell's `AppAttachStreams` asks for. */
  fun attach(token: String) {
    val loader = ActivityThread.currentApplication().classLoader
    val streams =
      try {
        loader.loadClass("dev.jasonpearson.automobile.prototype.appshell.AppAttachStreams")
      } catch (_: ClassNotFoundException) {
        error("the app takes no changes while it runs: its template is older than this simee, or it isn't a prototype")
      }
    streams.getMethod("serve", String::class.java, InputStream::class.java, OutputStream::class.java).on(null, token, given, Answers())
  }

  /** Runs the app until the host is gone; [check] is asked after each turn and may throw. */
  fun serve(screen: Screen, check: () -> Unit) {
    var first = 0L
    var last = 0L
    var told = 0L
    while (!over) {
      if (screen.turn()) {
        last = System.nanoTime()
        if (asked != 0L && first < asked) first = last
      }
      check()
      val sent = lines
      if (sent == told || !screen.still() && System.nanoTime() - answered < AT_MOST_MS * 1_000_000) continue
      told = sent
      val changed = first >= asked && asked != 0L
      val o = JSONObject().put("lines", sent).put("asked_ns", asked).put("answered_ns", answered).put("settled", screen.still())
      if (changed) o.put("first_ns", first).put("last_ns", last)
      tell("screen", o.put("texts", JSONArray(screen.texts())).put("stood_in", StoodIn.take()))
    }
  }

  /** What the host sent, for the app to read. Closing it frees a reader, which a pipe of Java's doesn't. */
  private class Given : InputStream() {
    private val some = LinkedBlockingQueue<ByteArray>()
    private var now = ByteArray(0)
    private var at = 0

    fun put(bytes: ByteArray) = some.put(bytes)

    override fun close() = some.put(END)

    override fun read(): Int = ByteArray(1).let { if (read(it, 0, 1) < 0) -1 else it[0].toInt() and 255 }

    override fun available() = now.size - at

    @Synchronized
    override fun read(to: ByteArray, from: Int, most: Int): Int {
      if (most == 0) return 0
      while (at == now.size) {
        if (now === END) return -1
        now = some.take()
        at = 0
      }
      val n = minOf(most, now.size - at)
      now.copyInto(to, from, at, at + n)
      at += n
      return n
    }

    private companion object {
      /** Known by identity: nothing comes after it. */
      val END = ByteArray(0)
    }
  }

  /** What the app answers, passed on a line at a time. When the app closes it, no change can reach the app any more. */
  private inner class Answers : OutputStream() {
    private val line = ByteArrayOutputStream()

    override fun write(b: Int) = write(byteArrayOf(b.toByte()), 0, 1)

    @Synchronized
    override fun write(bytes: ByteArray, from: Int, n: Int) {
      if (over) throw IOException("the host is gone")
      var start = from
      for (i in from until from + n) {
        if (bytes[i] != '\n'.code.toByte()) continue
        line.write(bytes, start, i + 1 - start)
        start = i + 1
        send(line.toByteArray())
        line.reset()
        answered = System.nanoTime()
        lines++ // One writer at a time: this method is synchronized.
        main.post {} // Its last frame may be drawn already, with nothing left to wake the main thread.
      }
      line.write(bytes, start, from + n - start)
      if (line.size() > MAX_LINE) {
        end()
        throw IOException("a line over $MAX_LINE bytes")
      }
    }

    override fun close() = end()
  }
}
