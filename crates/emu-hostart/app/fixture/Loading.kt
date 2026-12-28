// A screen that is empty until another thread has made what it shows, then has a spinner that never stops.
package simee.fixture.broadcasts

import android.app.Activity
import android.os.Bundle
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.TextView
import kotlin.concurrent.thread

class Loading : Activity() {
  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    val lines = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; setPadding(0, 300, 0, 0) }
    setContentView(lines)
    thread {
      // What Android does after a collection happens on a thread of its own, meanwhile.
      Runtime.getRuntime().gc()
      val end = System.nanoTime() + 700_000_000
      var n = 0L
      while (System.nanoTime() < end) n++
      runOnUiThread {
        lines.addView(TextView(this).apply { text = if (n > 0) "LOADED" else "NOTHING" })
        lines.addView(ProgressBar(this))
      }
    }
  }
}
