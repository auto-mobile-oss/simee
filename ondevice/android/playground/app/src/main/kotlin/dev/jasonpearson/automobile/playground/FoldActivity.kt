package dev.jasonpearson.automobile.playground

import android.content.res.Configuration
import android.os.Bundle
import android.os.SystemClock
import android.util.Log
import android.view.Gravity
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.FrameLayout
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import androidx.core.view.doOnLayout

/**
 * A page that fits a foldable's screen, or breaks as it folds, for `fold_stress` (simee#6421):
 * `automobile://fold?mode=good`, `crash` (ends when a fold is turned around midway: two screen swaps
 * in a moment) or `stale` (keeps the size of the screen it was opened on).
 */
class FoldActivity : AppCompatActivity() {
  private lateinit var page: FrameLayout
  private var swappedAt: Long? = null
  private val mode: String
    get() = intent?.data?.getQueryParameter("mode") ?: "good"

  override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    page =
      FrameLayout(this).apply {
        id = R.id.fold_page
        addView(
          TextView(context).apply { text = getString(R.string.fold_mode, mode) },
          FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.CENTER),
        )
        addView(
          Button(context).apply { text = getString(R.string.fold_corner) },
          FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.BOTTOM or Gravity.END),
        )
      }
    val root = FrameLayout(this)
    root.addView(page, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
    setContentView(root)
    if (mode == "stale") {
      // The screen's size is taken once, as an app that reads it at launch does.
      val screen = resources.displayMetrics
      root.doOnLayout {
        page.layoutParams = FrameLayout.LayoutParams(screen.widthPixels, root.height)
      }
    }
  }

  override fun onConfigurationChanged(newConfig: Configuration) {
    super.onConfigurationChanged(newConfig)
    val now = SystemClock.uptimeMillis()
    Log.i("FoldActivity", "swapped ${swappedAt?.let { now - it }} ms after the last swap")
    val turnedAround = swappedAt?.let { now - it < TURNED_MS } ?: false
    swappedAt = now
    check(mode != "crash" || !turnedAround) { "the fold was turned around" }
  }

  private companion object {
    /** Two swaps of a whole close and open are further apart, its stop at the end between them. */
    const val TURNED_MS = 900L
  }
}
