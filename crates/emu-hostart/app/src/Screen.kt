// The screen: running the app until it settles, its picture, and input to it.
package simee.host

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Point
import android.graphics.Rect
import android.os.Binder
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import android.view.WindowManager
import android.view.WindowManagerGlobal

private val loopOnce = method(Looper::class.java, "loopOnce", 3)

/** Runs the main Looper for [ms]. */
fun pump(ms: Long) {
  var over = false
  Handler(Looper.getMainLooper()).postDelayed({ over = true }, ms)
  loopUntil { over }
}

/** Runs the main Looper's messages, waiting for each, until [over] says so after one. */
private inline fun loopUntil(over: () -> Boolean) {
  val once = loopOnce
  // Twice, as Looper.loop has it: the first call marks the identity as set, and a message is checked to leave it so.
  Binder.clearCallingIdentity()
  val identity = Binder.clearCallingIdentity()
  do {
    check(once.on(null, Looper.myLooper(), identity, 0) as Boolean) { "the main Looper quit" }
    if (StoodIn.isStrict) StoodIn.natives()
  } while (!over())
}

/** A class with a name: R8 doesn't know the framework, and would give a lambda's method another. */
private class Taken(private val then: () -> Unit) : android.graphics.HardwareRenderer.FrameDrawingCallback {
  override fun onFrameDraw(frame: Long) = then()
}

/** Android's renderer over a buffer. Kept for the process: destroying it with a ripple on screen crashed layoutlib 16.0.1. */
class OffScreen(private val w: Int, private val h: Int, private val scale: Float = 1f) {
  private val reader = android.media.ImageReader.newInstance(w, h, android.graphics.PixelFormat.RGBA_8888, 1)
  private val node = android.graphics.RenderNode("host").apply { setPosition(0, 0, w, h) }
  private val renderer = android.graphics.HardwareRenderer().apply {
    setSurface(reader.surface)
    isOpaque = false
    // The light ThreadedRenderer sets from the theme's defaults: without it nothing casts a shadow.
    val dp = DPI / 160f
    setLightSourceGeometry(scale * screen().width() / 2f, 0f, scale * 500 * dp * (WIDTH / (450 * dp) + 2) / 3, scale * 800 * dp)
    setLightSourceAlpha(0.039f, 0.19f)
    setContentRoot(node)
  }

  /** Takes what [paint] draws, in the size before the scale. */
  fun record(paint: (android.graphics.RecordingCanvas) -> Unit) {
    val c = node.beginRecording(w, h)
    c.scale(scale, scale)
    paint(c)
    node.endRecording()
  }

  /**
   * Draws what was recorded and gives [use] the picture, whose bytes are gone after. [taken] is called once the renderer has
   * what it draws from, on a thread of its own: from then on the app may change its views.
   */
  fun render(taken: (() -> Unit)? = null, use: (android.media.Image.Plane) -> Unit) {
    if (taken != null) renderer.setFrameCallback(Taken(taken))
    val did = renderer.createRenderRequest().syncAndDraw()
    val image = checkNotNull(reader.acquireNextImage()) { "no image, syncAndDraw said $did" }
    use(image.planes[0])
    image.close()
  }

  fun draw(v: View, to: Bitmap) {
    record(v::draw)
    render { copy(it, to) }
  }

  private fun copy(plane: android.media.Image.Plane, to: Bitmap) {
    val row = IntArray(w)
    // The host's renderer writes BGRA whatever format was asked for, which is a little-endian ARGB int.
    val pixels = plane.buffer.order(java.nio.ByteOrder.LITTLE_ENDIAN)
    for (y in 0 until h) {
      pixels.position(y * plane.rowStride)
      pixels.asIntBuffer().get(row)
      // The buffer's colors are multiplied by their alpha, and setPixels wants them plain.
      for (x in 0 until w) {
        val p = row[x]
        val a = p ushr 24
        if (a == 255) continue
        fun plain(c: Int) = if (a == 0) 0 else minOf(255, ((p ushr c and 255) * 255 + a / 2) / a) shl c
        row[x] = a shl 24 or plain(16) or plain(8) or plain(0)
      }
      to.setPixels(row, 0, w, 0, y, w, 1)
    }
  }
}

/** The app's windows; [frames] is where they go as they change, when simee has a use for that. */
class Screen(private val frames: Frames? = null) {
  private class Window(val root: Any, val view: View, val attrs: WindowManager.LayoutParams)

  private val renderers = HashMap<Pair<Point, Boolean>, OffScreen>()
  private var focused: Any? = null

  init {
    frames?.again = { show(false) }
  }

  /** The app's windows on the screen, lowest first. */
  private fun windows(): List<Window> {
    val g = WindowManagerGlobal.getInstance()
    val roots = g.get("mRoots") as List<*>
    val views = g.get("mViews") as List<*>
    val attrs = g.get("mParams") as List<*>
    val all = roots.indices.mapTo(ArrayList()) { Window(roots[it]!!, views[it] as View, attrs[it] as WindowManager.LayoutParams) }
    // An activity's own window is under its others, also under a dialog it showed in onCreate, before there was one.
    for (own in all.filter { it.attrs.type == WindowManager.LayoutParams.TYPE_BASE_APPLICATION }) {
      val lowest = all.indexOfFirst { it.attrs.token === own.attrs.token }
      if (lowest < all.indexOf(own)) all.remove(own).also { all.add(lowest, own) }
    }
    return all.filter { it.view.visibility == View.VISIBLE && it.view.width > 0 }
  }

  /** Why there is nothing to look at: no window, or what is wrong with each. */
  fun none(): String {
    val views = (WindowManagerGlobal.getInstance().get("mViews") as List<*>).map { it as View }
    return "the app has no window" + views.joinToString("") { "; one of ${it.context.javaClass.name} is ${if (it.visibility == View.VISIBLE) "shown" else "hidden"}, ${it.width}x${it.height}" }
  }

  private fun List<Window>.active() = lastOrNull { it.attrs.flags and WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE == 0 }

  /** Gives the focus to the top window that takes it, as the window manager does. */
  private fun focus() {
    val now = windows().active()?.root
    if (now === focused) return
    focused?.let { old -> if (old in (WindowManagerGlobal.getInstance().get("mRoots") as List<*>)) method(old.javaClass, "windowFocusChanged", 1).on(old, false) }
    now?.let { method(it.javaClass, "windowFocusChanged", 1).on(it, true) }
    focused = now
  }

  /** What each window drew last, by its ViewRootImpl. */
  private val recordings = java.util.WeakHashMap<Any, android.graphics.RenderNode>()

  /** When the last frame was to come, on System.nanoTime()'s clock. */
  private var came = 0L

  /**
   * How many of [ms] are left to the next frame, while somebody watches: what the app and its drawing took is part of them,
   * and a screen's 17 ms are 60 a second in the long run.
   */
  private fun untilFrame(ms: Long): Long {
    val now = System.nanoTime()
    val each = if (ms == 17L) 1_000_000_000L / 60 else ms * 1_000_000
    came = maxOf(came + each, now)
    return maxOf(1, (came - now + 500_000) / 1_000_000)
  }

  /** When the frame that is drawn now began: the Choreographer's, if that is a new one. */
  private var began = 0L

  /**
   * Runs the app for [ms], and draws what it marked dirty, as a frame does. With no surface ViewRootImpl
   * skips that, and Compose only finishes a scroll's layout when it draws. Recorded, not rendered.
   */
  private fun frame(ms: Long) {
    Spans.of("pump") { pump(if (frames?.isWatched == true) untilFrame(ms) else ms) }
    if (draw()) Spans.drawn(this)
  }

  /** Draws the windows that are dirty; whether any was. */
  private fun draw(): Boolean {
    val now = System.nanoTime()
    began = (android.view.Choreographer.getInstance().get("mLastFrameTimeNanos") as Long).takeIf { it in began + 1..now } ?: now
    val drew = drawWindows()
    show(drew)
    return drew
  }

  private fun show(changed: Boolean) {
    if (frames != null && frames.wants(changed)) screen().let { frames.show(it.width(), it.height(), began, changed, Surfaces.any(), ::compose) }
  }

  /** What [picture] shows, of what the windows drew last. */
  private fun compose(c: android.graphics.RecordingCanvas) {
    c.drawColor(android.graphics.Color.BLACK)
    for (w in windows()) {
      if (w.attrs.flags and WindowManager.LayoutParams.FLAG_DIM_BEHIND != 0) c.drawColor(((w.attrs.dimAmount * 255).toInt() shl 24))
      val at = IntArray(2).also { w.view.getLocationOnScreen(it) }
      val (under, over) = Surfaces.views(w.view).partition { it.layer < 0 }
      for (s in under) s.draw(c)
      val own = Surfaces.ofWindow(w.root)
      if (own != null) c.drawBitmap(own, null, Rect(at[0], at[1], at[0] + w.view.width, at[1] + w.view.height), null)
      else recordings[w.root]?.let {
        c.save()
        c.translate(at[0].toFloat(), at[1].toFloat())
        // The window's hole over a surface is cut out of the window alone.
        if (under.isNotEmpty()) c.saveLayer(0f, 0f, w.view.width.toFloat(), w.view.height.toFloat(), null)
        c.drawRenderNode(it)
        if (under.isNotEmpty()) c.restore()
        c.restore()
      }
      for (s in over) s.draw(c)
    }
  }

  private fun drawWindows(): Boolean {
    focus()
    var drew = false
    for (w in windows()) {
      val dirty = w.root.get("mDirty") as Rect
      if (dirty.isEmpty) continue
      // A phone draws in the frame that lays out, after it: a view that asked for a layout isn't ready to be drawn.
      if (w.view.isLayoutRequested && w.root.get("mTraversalScheduled") as Boolean) method(w.root.javaClass, "doTraversal", 0).on(w.root)
      dirty.setEmpty()
      drew = true
      Spans.of("draw") {
        Surfaces.layers(w.view)
        val recording = recordings.getOrPut(w.root) { android.graphics.RenderNode("frame") }
        recording.setPosition(0, 0, w.view.width, w.view.height)
        val record = { w.view.draw(recording.beginRecording(w.view.width, w.view.height)) }
        if (frames != null) Surfaces.withTextures(w.view, record) else record()
        recording.endRecording()
      }
    }
    return drew
  }

  /** Waits for the app's next message, runs it, and draws what it changed; whether anything was drawn. */
  fun turn(): Boolean {
    loopUntil { true }
    return draw()
  }

  private fun wantsFrame() =
    android.view.Choreographer.getInstance().get("mFrameScheduled") as Boolean || windows().any { it.root.get("mTraversalScheduled") as Boolean }

  /** Whether the app has asked for no frame and has nothing to do soon. */
  fun still() = !due(120) && !wantsFrame()

  /** What the active window says. */
  fun texts(): List<String> {
    val seen = try { observe() } catch (_: Throwable) { null }
    return seen?.nodes.orEmpty().map { it.first }.filter { it.isNotEmpty() }
  }

  /** Whether the main thread has work queued for the next [ms]: Compose updates its nodes 100 ms after a change. */
  private fun due(ms: Long): Boolean {
    var m = Looper.myQueue().get("mMessages") as android.os.Message?
    while (m != null && m.target == null) m = m.get("next") as android.os.Message? // A barrier is no work.
    return m != null && m.`when` < SystemClock.uptimeMillis() + ms
  }

  /**
   * Runs the app until it has asked for no frame, queued nothing and had no other thread at work for [quiet] ms, or
   * [most] ms have passed (an animation that never ends). While nothing is drawn, a thread at work, such as one that
   * loads what the screen will show, has up to [loading] ms; while something is, the work may be the drawing.
   */
  fun settle(quiet: Long = 40, most: Long = 1500, loading: Long = 10_000) {
    val start = SystemClock.uptimeMillis()
    var began = start
    var last = start
    var worked = start
    var ran = Natives.othersRan()
    while (true) {
      val before = SystemClock.uptimeMillis()
      frame(8)
      val now = SystemClock.uptimeMillis()
      // The main thread did something long, such as starting an activity: what that asked for is still to come.
      if (now - before > 100 && now - start < 3 * loading) began = now
      val runs = Natives.othersRan()
      if (!still()) last = now
      // At least a fourth of the time: less is a timer that ticks.
      else if (runs - ran >= 2 || Natives.othersReady()) worked = now
      ran = runs
      val quieted = now - worked >= quiet || now - start >= loading
      if (quieted && (now - last >= quiet || now - began >= most)) return
    }
  }

  fun observe(): Dump? = windows().active()?.let { Dump(it.view) }

  /** Every window where it is, with the dimming a dialog asks for under it. */
  fun picture(): Bitmap {
    val screen = Bitmap.createBitmap(screen().width(), screen().height(), Bitmap.Config.ARGB_8888).apply { eraseColor(android.graphics.Color.BLACK) }
    val c = Canvas(screen)
    for (w in windows()) {
      if (w.attrs.flags and WindowManager.LayoutParams.FLAG_DIM_BEHIND != 0) c.drawColor(((w.attrs.dimAmount * 255).toInt() shl 24))
      val at = IntArray(2).also { w.view.getLocationOnScreen(it) }
      val (under, over) = Surfaces.views(w.view).partition { it.layer < 0 }
      for (s in under) s.draw(c)
      val own = Surfaces.ofWindow(w.root)
      if (own != null) c.drawBitmap(own, null, Rect(at[0], at[1], at[0] + w.view.width, at[1] + w.view.height), null)
      else c.drawBitmap(rendered(w.view), at[0].toFloat(), at[1].toFloat(), null)
      for (s in over) s.draw(c)
    }
    return screen
  }

  /** What the app's own render thread would draw, into an off-screen buffer: a software canvas has no RuntimeShader. */
  private fun rendered(v: View): Bitmap {
    val b = Bitmap.createBitmap(v.width, v.height, Bitmap.Config.ARGB_8888)
    try {
      renderers.getOrPut(Point(v.width, v.height) to isWide) { OffScreen(v.width, v.height) }.let { r -> Surfaces.withTextures(v) { r.draw(v, b) } }
      return b
    } catch (t: Throwable) {
      println(t.stackTraceToString())
      StoodIn.add(StoodIn.OUTSIDE, "the renderer: a window drawn in software", null)
    }
    b.eraseColor(0)
    Surfaces.withTextures(v) { v.draw(Canvas(b)) }
    return b
  }

  private fun send(root: Any, e: android.view.InputEvent) = root.javaClass.getMethod("dispatchInputEvent", android.view.InputEvent::class.java).on(root, e)

  /** A finger from one point to another through the window's own input stages; the same point is a tap. */
  fun finger(x1: Float, y1: Float, x2: Float, y2: Float, ms: Long) {
    // The top window there; one that is modal takes a touch outside it too.
    val w =
      (windows().lastOrNull {
        val at = IntArray(2).also { a -> it.view.getLocationOnScreen(a) }
        val modal = it.attrs.flags and (WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL or WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE) == 0
        it.attrs.flags and WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE == 0 && (modal || Rect(at[0], at[1], at[0] + it.view.width, at[1] + it.view.height).contains(x1.toInt(), y1.toInt()))
      }).orStep { "no window takes a touch at ${x1.toInt()},${y1.toInt()}" }
    val at = IntArray(2).also { w.view.getLocationOnScreen(it) }
    val down = SystemClock.uptimeMillis()
    val finger = arrayOf(MotionEvent.PointerProperties().apply { id = 0; toolType = MotionEvent.TOOL_TYPE_FINGER })
    fun event(action: Int, x: Float, y: Float): MotionEvent {
      val now = MotionEvent.PointerCoords().apply { this.x = x; this.y = y; pressure = if (action == MotionEvent.ACTION_UP) 0f else 1f; size = 1f }
      return MotionEvent.obtain(down, SystemClock.uptimeMillis(), action, 1, finger, arrayOf(now), 0, 0, 1f, 1f, 0, 0, InputDevice.SOURCE_TOUCHSCREEN, 0).apply { offsetLocation(-at[0].toFloat(), -at[1].toFloat()) }
    }
    send(w.root, event(MotionEvent.ACTION_DOWN, x1, y1))
    val moves = if (x1 == x2 && y1 == y2) 0 else (ms / 17).toInt().coerceAtLeast(1)
    for (i in 1..moves) {
      frame(17)
      val f = i.toFloat() / moves
      send(w.root, event(MotionEvent.ACTION_MOVE, x1 + (x2 - x1) * f, y1 + (y2 - y1) * f))
    }
    var held = 0L
    while (moves == 0 && held < ms) { frame(10); held += 10 }
    send(w.root, event(MotionEvent.ACTION_UP, x2, y2))
  }

  fun back() {
    val root = windows().active().orStep { none() }.root
    val down = SystemClock.uptimeMillis()
    for (action in listOf(KeyEvent.ACTION_DOWN, KeyEvent.ACTION_UP)) {
      send(root, KeyEvent(down, SystemClock.uptimeMillis(), action, KeyEvent.KEYCODE_BACK, 0, 0, -1, 0, KeyEvent.FLAG_FROM_SYSTEM, InputDevice.SOURCE_KEYBOARD))
      pump(10)
    }
  }

  /** Text into the focused field, the way a keyboard commits it. */
  fun type(text: String) {
    val field = windows().active()?.view?.findFocus().orStep { "nothing has the focus" }
    val info = android.view.inputmethod.EditorInfo().apply { packageName = field.context.packageName; fieldId = field.id }
    val connection = field.onCreateInputConnection(info).orStep { "${field.javaClass.name} takes no text" }
    if (!connection.commitText(text, 1)) throw StepError("the text was refused")
  }
}
