// A screen whose library does what an app's own libraries do through JNI (jnidemo.cpp): a string each way, an exception thrown
// from it, a C++ exception caught inside it, a thread-local, and a thread of its own that calls Java.
package simee.fixture.broadcasts

import android.app.Activity
import android.os.Bundle
import android.widget.LinearLayout
import android.widget.TextView

class Native : Activity() {
  companion object {
    init {
      System.loadLibrary("jnidemo")
    }

    @JvmStatic external fun greet(name: String): String

    @JvmStatic external fun thrower(n: Int): Int

    @JvmStatic external fun cppThrow(): String

    @JvmStatic external fun counter(): Int

    @JvmStatic external fun attached(): String

    /** Called by the library's own thread. */
    @JvmStatic
    fun fromThread(text: String, n: Int, d: Double): String = "$text $n $d"
  }

  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    val lines = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; setPadding(0, 300, 0, 0) }
    setContentView(lines)
    fun say(text: String) = lines.addView(TextView(this).apply { this.text = text })
    say("greet: ${greet("simee")}")
    say("doubled: ${thrower(21)}")
    say("exception: ${try { thrower(-1).toString() } catch (e: IllegalStateException) { "caught ${e.message}" }}")
    say("cpp: ${cppThrow()}")
    val here = listOf(counter(), counter())
    val there = ArrayList<Int>()
    val t = Thread { there.add(counter()) }
    t.start()
    t.join()
    say("counter: $here then $there")
    say("thread: ${attached()}")
  }
}
