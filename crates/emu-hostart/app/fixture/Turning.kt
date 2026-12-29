// Activities that ask for the screen upright or sideways, and say what they find.
package simee.fixture.broadcasts

import android.app.Activity
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.res.Configuration
import android.os.Bundle
import android.view.View
import android.view.WindowInsets
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView

/** Doesn't say it handles a turned screen, so Android starts it again. */
open class Turning : Activity() {
  private lateinit var view: TextView
  private var made = 0
  private var told = 0
  private var result = "none"

  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    made = (state?.getInt("made") ?: 0) + 1
    result = state?.getString("result") ?: result
    view = TextView(this)
    val all = object : LinearLayout(this) {
      override fun onLayout(changed: Boolean, l: Int, t: Int, r: Int, b: Int) {
        super.onLayout(changed, l, t, r, b)
        post { say(this) }
      }
    }.apply { orientation = LinearLayout.VERTICAL; addView(view) }
    // Not a lambda: the build doesn't know this interface, and would drop the method.
    fun button(name: String, does: () -> Unit) {
      val click = object : View.OnClickListener { override fun onClick(v: View) = does() }
      all.addView(Button(this).apply { text = name; isAllCaps = false; setOnClickListener(click) })
    }
    button("sideways") { requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE }
    button("other side") { requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_REVERSE_LANDSCAPE }
    button("upright") { requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_PORTRAIT }
    button("open wide") { startActivityForResult(Intent(this, Wide::class.java), 1) }
    button("done") { setResult(7); finish() }
    setContentView(all)
  }

  private fun say(all: LinearLayout) {
    val c = resources.configuration
    val shown = all.rootWindowInsets?.getInsets(WindowInsets.Type.systemBars())
    val app = applicationContext.resources.configuration
    val bounds = windowManager.currentWindowMetrics.bounds
    val text =
      "${javaClass.simpleName}: ${if (c.orientation == Configuration.ORIENTATION_LANDSCAPE) "landscape" else "portrait"} ${c.screenWidthDp}x${c.screenHeightDp} smallest ${c.smallestScreenWidthDp}\n" +
        "application ${app.screenWidthDp}x${app.screenHeightDp}, window ${bounds.width()}x${bounds.height()}, view ${all.rootView.width}x${all.rootView.height}\n" +
        "rotation ${display?.rotation}, asked for $requestedOrientation, bars ${shown?.left},${shown?.top},${shown?.right},${shown?.bottom}\n" +
        "made $made, told $told, result $result"
    if (view.text.toString() != text) view.text = text
  }

  override fun onConfigurationChanged(config: Configuration) {
    super.onConfigurationChanged(config)
    told++
  }

  override fun onSaveInstanceState(state: Bundle) {
    super.onSaveInstanceState(state)
    state.putInt("made", made)
    state.putString("result", result)
  }

  @Deprecated("The framework's own way")
  override fun onActivityResult(request: Int, code: Int, data: Intent?) {
    result = "$code"
    (view.parent as LinearLayout).let(::say)
  }
}

/** Says it handles one, so it is only told. */
class TurningItself : Turning()

/** Sideways by its manifest. */
class Wide : Turning()
