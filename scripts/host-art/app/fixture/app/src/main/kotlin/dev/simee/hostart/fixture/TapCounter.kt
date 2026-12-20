package dev.simee.hostart.fixture

import android.content.Context
import android.util.AttributeSet
import android.view.GestureDetector
import android.view.MotionEvent
import android.widget.TextView

/** A view that counts single and double taps with a GestureDetector, as an app would. */
class TapCounter @JvmOverloads constructor(context: Context, attrs: AttributeSet? = null) :
  TextView(context, attrs) {
  private var singles = 0
  private var doubles = 0

  private val detector =
    GestureDetector(
      context,
      object : GestureDetector.SimpleOnGestureListener() {
        override fun onDown(e: MotionEvent) = true

        override fun onSingleTapConfirmed(e: MotionEvent): Boolean {
          singles++
          show()
          return true
        }

        override fun onDoubleTap(e: MotionEvent): Boolean {
          doubles++
          show()
          return true
        }
      },
    )

  init {
    show()
  }

  private fun show() {
    text = "single=$singles double=$doubles"
  }

  override fun onTouchEvent(event: MotionEvent): Boolean = detector.onTouchEvent(event)
}
