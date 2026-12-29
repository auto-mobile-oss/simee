// What Back does in an app built for Android 16: the callbacks of an OnBackInvokedDispatcher get it, and onBackPressed
// only on a screen whose manifest entry says so.
package simee.fixture.broadcasts

import android.app.Activity
import android.os.Bundle
import android.widget.TextView
import android.window.OnBackInvokedCallback
import android.window.OnBackInvokedDispatcher

open class Back : Activity() {
  private lateinit var view: TextView
  private val lines = ArrayList<String>()

  private fun say(line: String) {
    lines += line
    view.text = lines.joinToString("\n")
    android.util.Log.i("simee.fixture", line)
  }

  private val callback =
    object : OnBackInvokedCallback {
      override fun onBackInvoked() {
        say("invoked")
        onBackInvokedDispatcher.unregisterOnBackInvokedCallback(this)
      }
    }

  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    view = TextView(this).apply { fitsSystemWindows = true }
    setContentView(view)
    onBackInvokedDispatcher.registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT, callback)
    say("${javaClass.simpleName}: open")
  }

  @Suppress("DEPRECATION") override fun onBackPressed() = say("pressed")
}

class BackOff : Back()

class BackOn : Back()

class BackLast : Activity() {
  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    setContentView(TextView(this).apply { text = "last" })
    startActivity(android.content.Intent(this, Back::class.java))
  }
}
