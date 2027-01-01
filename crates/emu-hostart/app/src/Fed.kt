// A run that stays (`host_app` with `keep`, simee#5838): after its start the app goes on, and does the steps the host sends, a
// JSON line each, over this process's standard input. What each did goes to the results as any step's does. The run ends when
// the host closes its end, as it does by ending too.
package simee.host

import android.os.Handler
import android.os.Looper
import android.system.Os
import android.system.OsConstants
import java.io.FileDescriptor
import java.io.FileInputStream
import java.util.concurrent.LinkedBlockingQueue
import org.json.JSONObject

/** How long the app has to end once the host is gone. */
const val LAST_WORDS_MS = 2000L

/** What this process's standard input was. The app finds nothing there from now on. */
fun takeInput(): FileDescriptor {
  val input = Os.dup(FileDescriptor.`in`)
  val nothing = Os.open("/dev/null", OsConstants.O_RDONLY, 0)
  Os.dup2(nothing, 0)
  Os.close(nothing)
  return input
}

/** Ends the process soon, whatever holds the app's main thread, which may be the one that hangs. */
fun endSoon() {
  Thread(
      {
        Thread.sleep(LAST_WORDS_MS)
        Runtime.getRuntime().halt(0)
      },
      "host-gone",
    )
    .apply { isDaemon = true }
    .start()
}

class Fed {
  private val steps = LinkedBlockingQueue<JSONObject>()
  private val main = Handler(Looper.getMainLooper())

  /** The host closed its end or ended. */
  @Volatile private var over = false

  init {
    val input = FileInputStream(takeInput())
    Thread(
        {
          try {
            input.bufferedReader().forEachLine {
              steps.put(JSONObject(it))
              main.post {}
            }
          } catch (_: Exception) {} // A line torn by the host's end.
          over = true
          main.post {}
          endSoon()
        },
        "host-read",
      )
      .apply { isDaemon = true }
      .start()
  }

  /** Runs the app until the next step comes, or null once the host is gone; [check] is asked after each turn and may throw. */
  fun next(screen: Screen, check: () -> Unit): JSONObject? {
    while (true) {
      check()
      if (over) return null
      steps.poll()?.let { return it }
      screen.turn()
    }
  }
}
