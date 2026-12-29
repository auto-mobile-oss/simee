// How long an animation takes: as long as it says, or no time at all where the phone's animations are off.
package simee.fixture.broadcasts

import android.animation.Animator
import android.animation.AnimatorListenerAdapter
import android.animation.ValueAnimator
import android.app.Activity
import android.os.Bundle
import android.os.SystemClock
import android.provider.Settings
import android.widget.TextView

class Moving : Activity() {
  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    val view = TextView(this).apply { text = "moving" }
    setContentView(view)
    // Once the window is there: that is when an app's process learns the scale.
    view.post {
      val began = SystemClock.uptimeMillis()
      ValueAnimator.ofFloat(0f, 1f).apply {
        duration = 600
        addListener(
          object : AnimatorListenerAdapter() {
            override fun onAnimationEnd(animation: Animator) {
              val took = if (SystemClock.uptimeMillis() - began < 600) "at once" else "in its time"
              val set = Settings.Global.getFloat(contentResolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1f)
              view.text = "setting $set, scale ${ValueAnimator.getDurationScale()}, ended $took"
            }
          }
        )
        start()
      }
    }
  }
}
