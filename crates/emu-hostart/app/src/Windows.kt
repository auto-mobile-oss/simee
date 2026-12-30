// Where the app's windows and the system bars are.
package simee.host

import android.graphics.Rect
import android.os.IBinder
import android.os.IInterface
import android.view.Gravity
import android.view.InsetsSource
import android.view.InsetsState
import android.view.Surface
import android.view.WindowInsets
import android.view.WindowManager

/** The heights of a phone's system bars, with three buttons: what the stock image has at this size. */
const val TOP_BAR = 63
const val NAVIGATION_BAR = 126

/** Says where the system bars are. Nothing draws them: they are not the app's. */
fun bars(state: InsetsState) {
  val screen = screen()
  state.setDisplayFrame(screen)
  val top = Rect(0, 0, screen.width(), TOP_BAR)
  val bottom = buttons(screen)
  fun bar(n: Int, type: Int, at: Rect) = state.getOrCreateSource(InsetsSource.createId(null, n, type), type).setFrame(at).setVisible(true)
  bar(0, WindowInsets.Type.statusBars(), top)
  bar(0, WindowInsets.Type.navigationBars(), bottom)
  for (type in listOf(WindowInsets.Type.mandatorySystemGestures(), WindowInsets.Type.tappableElement())) {
    bar(0, type, top)
    bar(1, type, bottom)
  }
}

/** Where the bar with the three buttons is in [screen]: a phone keeps it at the end the buttons are at however it is turned. */
private fun buttons(screen: Rect) =
  when (rotation) {
    Surface.ROTATION_90 -> Rect(screen.right - NAVIGATION_BAR, 0, screen.right, screen.bottom)
    Surface.ROTATION_270 -> Rect(0, 0, NAVIGATION_BAR, screen.bottom)
    else -> Rect(0, screen.bottom - NAVIGATION_BAR, screen.right, screen.bottom)
  }

/** Where each window is: what the window manager's layout gives an app's own windows. */
class Windows {
  private class Window(val attrs: WindowManager.LayoutParams) { val frame = Rect() }

  private val all = HashMap<IBinder, Window>()

  /** Android 16 removes a window by its binder, 15 by its interface. */
  private fun key(client: Any?) = client as? IBinder ?: (client as IInterface).asBinder()

  fun add(client: Any?, attrs: WindowManager.LayoutParams) {
    all[key(client)] = Window(WindowManager.LayoutParams().apply { copyFrom(attrs) })
  }

  fun remove(client: Any?) {
    all -= key(client)
  }

  /** The token of the activity a window is of, or of the one its panel is attached to. */
  fun owner(client: Any?): IBinder? {
    var token = all[key(client)]?.attrs?.token
    while (true) token = (all[token ?: return null] ?: return token).attrs.token
  }

  /** [attrs] is null when they are as they were. */
  fun lay(client: Any?, attrs: WindowManager.LayoutParams?, w: Int, h: Int): Rect {
    val it = all.getOrPut(key(client)) { Window(WindowManager.LayoutParams()) }
    if (attrs != null) it.attrs.copyFrom(attrs)
    val a = it.attrs
    val screen = screen()
    // A panel is placed in the window it is attached to; any other in the screen.
    val sub = a.type in WindowManager.LayoutParams.FIRST_SUB_WINDOW..WindowManager.LayoutParams.LAST_SUB_WINDOW
    val within = if (sub) all[a.token]?.frame ?: screen else Rect(screen)
    if (!sub && a.fitInsetsTypes and WindowInsets.Type.statusBars() != 0) within.top += TOP_BAR
    if (!sub && a.fitInsetsTypes and WindowInsets.Type.navigationBars() != 0) {
      when (rotation) {
        Surface.ROTATION_90 -> within.right -= NAVIGATION_BAR
        Surface.ROTATION_270 -> within.left += NAVIGATION_BAR
        else -> within.bottom -= NAVIGATION_BAR
      }
    }
    val width = if (a.width == WindowManager.LayoutParams.MATCH_PARENT) within.width() else w
    val height = if (a.height == WindowManager.LayoutParams.MATCH_PARENT) within.height() else h
    Gravity.apply(a.gravity, width, height, within, a.x, a.y, it.frame)
    // Kept on the screen, unless it asks not to be.
    if (a.flags and WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS == 0) Gravity.applyDisplay(a.gravity, screen, it.frame)
    return it.frame
  }
}
