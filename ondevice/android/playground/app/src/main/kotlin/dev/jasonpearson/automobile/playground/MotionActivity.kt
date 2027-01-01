package dev.jasonpearson.automobile.playground

import android.os.Bundle
import android.view.Gravity
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import androidx.core.graphics.Insets
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsAnimationCompat
import androidx.core.view.WindowInsetsCompat

/**
 * A list over a text field, whose motion `recording_motion` compares (simee#6418):
 * `automobile://motion?mode=good`, `lag` (the list goes where the finger took it, a moment later) or
 * `jump` (the page is at its new place at once as the keyboard comes, instead of moving with it).
 */
class MotionActivity : AppCompatActivity() {
  private val mode: String
    get() = intent?.data?.getQueryParameter("mode") ?: "good"

  override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    WindowCompat.setDecorFitsSystemWindows(window, false)
    val dp = resources.displayMetrics.density
    val rowHeight = (ROW_DP * dp).toInt()
    val rows =
      LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        for (row in 1..ROWS) {
          addView(
            TextView(context).apply {
              text = line(row)
              textSize = ROW_SP
              gravity = Gravity.CENTER_VERTICAL
            },
            LinearLayout.LayoutParams(MATCH_PARENT, rowHeight),
          )
        }
      }
    // The list is moved by hand, where an empty scroller over it says: that is what the modes do wrong.
    val scroller =
      ScrollView(this).apply {
        overScrollMode = ScrollView.OVER_SCROLL_NEVER
        isVerticalScrollBarEnabled = false
        addView(FrameLayout(context).apply { minimumHeight = rowHeight * ROWS })
        setOnScrollChangeListener { _, _, y, _, _ ->
          val move = Runnable { rows.translationY = -y.toFloat() }
          if (mode == "lag") postDelayed(move, LATE_MS) else move.run()
        }
      }
    val list = FrameLayout(this)
    list.addView(rows, FrameLayout.LayoutParams(MATCH_PARENT, rowHeight * ROWS))
    list.addView(scroller, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
    val page =
      LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        addView(list, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
        addView(
          EditText(context).apply { hint = getString(R.string.motion_field) },
          LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT),
        )
      }
    val root = FrameLayout(this).apply { addView(page, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT)) }
    setContentView(root)
    movesWithKeyboard(root, page)
  }

  /** The whole page goes up by the keyboard's height: frame by frame with it, or in `jump` at once. */
  private fun movesWithKeyboard(root: FrameLayout, page: LinearLayout) {
    var animating = false
    fun place(insets: WindowInsetsCompat) {
      val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars())
      val keyboard = insets.getInsets(WindowInsetsCompat.Type.ime())
      val fits = Insets.of(bars.left, bars.top, bars.right, bars.bottom)
      page.setPadding(fits.left, fits.top, fits.right, fits.bottom)
      page.translationY = -maxOf(0, keyboard.bottom - bars.bottom).toFloat()
    }
    ViewCompat.setOnApplyWindowInsetsListener(root) { _, insets ->
      if (!animating) place(insets)
      WindowInsetsCompat.CONSUMED
    }
    if (mode == "jump") return
    ViewCompat.setWindowInsetsAnimationCallback(
      root,
      object : WindowInsetsAnimationCompat.Callback(DISPATCH_MODE_STOP) {
        override fun onPrepare(animation: WindowInsetsAnimationCompat) {
          animating = true
        }

        override fun onProgress(
          insets: WindowInsetsCompat,
          runningAnimations: MutableList<WindowInsetsAnimationCompat>,
        ): WindowInsetsCompat {
          place(insets)
          return insets
        }

        override fun onEnd(animation: WindowInsetsAnimationCompat) {
          animating = false
          ViewCompat.requestApplyInsets(root)
        }
      },
    )
  }

  private companion object {
    const val ROWS = 80
    const val ROW_DP = 52
    const val ROW_SP = 17f
    const val LATE_MS = 180L
    val WORDS =
      listOf("amber", "birch", "cobalt", "delta", "ember", "fjord", "grove", "harbor", "iris", "juniper", "kelp")

    /** Uneven lines: rows that look alike can't be told apart. */
    fun line(row: Int): String {
      val words = (0 until 2 + row * 7 % 4).map { WORDS[(row * (3 + it) + it * it) % WORDS.size] }
      return "$row  " + words.joinToString(" ")
    }
  }
}
