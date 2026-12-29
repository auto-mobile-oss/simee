// The surfaces an app draws into itself: a SurfaceView's, and a window's that the app took (NativeActivity). On a phone
// another process shows what is drawn there, under or over the app's window; here each is a picture in memory, which
// Screen puts where the phone would. The natives of native/hostapp.c ask this for those, and Android's own code for the
// others, such as the renderer's own.
package simee.host

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.PixelFormat
import android.graphics.Rect
import android.view.Surface
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup

object Surfaces {
  /** What is behind a Surface: the picture last given to the screen, and the one being drawn. */
  private class Window(var width: Int, var height: Int, var format: Int) {
    var shown: Bitmap? = null
    var next: Bitmap? = null
    var drawing = false
    var frames = 0L

    /** Which Surfaces and queues have it: with none it is gone. */
    var held = 1
  }

  /** By the number that Java has for a pointer: far below any address (`OURS` in hostapp.c). */
  private val all = HashMap<Long, Window>()
  private var last = 0L

  @Synchronized
  private fun make(width: Int, height: Int, format: Int): Long {
    last++
    all[last] = Window(width, height, ofPixels(format))
    return last
  }

  /** The format of the pixels, for what a window says of itself: that it lets others show through, or not. */
  private fun ofPixels(format: Int) =
    when (format) {
      PixelFormat.TRANSLUCENT, PixelFormat.TRANSPARENT -> PixelFormat.RGBA_8888
      PixelFormat.OPAQUE -> PixelFormat.RGBX_8888
      else -> format
    }

  @Synchronized private fun of(id: Long) = all[id]

  fun install() {
    val surface = Surface::class.java
    val own = listOf("nativeIsValid", "nativeLockCanvas", "nativeUnlockCanvasAndPost", "nativeRelease", "nativeGetWidth", "nativeGetHeight", "nativeGetNextFrameNumber",
      // These have nothing to do for one of these: no other process shows it.
      "nativeIsConsumerRunningBehind", "nativeAllocateBuffers", "nativeSetScalingMode", "nativeForceScopedDisconnect", "nativeSetSharedBufferModeEnabled",
      "nativeSetAutoRefreshEnabled", "nativeSetFrameRate", "nativeDestroy")
    check(Natives.surfaces(surface, android.graphics.BLASTBufferQueue::class.java, javaClass, LongArray(own.size) { Natives.entryOf(surface, own[it]) })) { "Surface's natives were not replaced" }
  }

  // What the natives ask, each under its own name.

  @JvmStatic fun valid(id: Long) = of(id) != null

  @JvmStatic fun width(id: Long) = of(id)?.width ?: 0

  @JvmStatic fun height(id: Long) = of(id)?.height ?: 0

  @JvmStatic fun frame(id: Long) = (of(id)?.frames ?: 0) + 1

  @JvmStatic
  @Synchronized
  fun hold(id: Long) {
    all[id]?.let { it.held++ }
  }

  @JvmStatic
  @Synchronized
  fun release(id: Long) {
    val w = all[id] ?: return
    if (--w.held == 0) all -= id
  }

  /** Has [canvas] draw the next picture, which starts as the last one; the number a Surface keeps until it is given. */
  @JvmStatic
  fun lock(id: Long, canvas: Canvas, dirty: Rect?): Long {
    val w = of(id) ?: throw IllegalArgumentException()
    val b = begin(w) ?: throw IllegalArgumentException()
    canvas.setBitmap(b)
    if (dirty != null) {
      // All of it, when there was nothing to keep.
      if (w.shown == null || !dirty.intersect(0, 0, b.width, b.height)) dirty.set(0, 0, b.width, b.height)
      canvas.clipRect(dirty)
    }
    hold(id)
    return id
  }

  private fun begin(w: Window): Bitmap? =
    synchronized(w) {
      if (w.drawing || w.width <= 0 || w.height <= 0) return null
      val config = if (w.format == PixelFormat.RGB_565) Bitmap.Config.RGB_565 else Bitmap.Config.ARGB_8888
      val had = w.shown?.takeIf { it.width == w.width && it.height == w.height && it.config == config }
      val b = w.next?.takeIf { it.width == w.width && it.height == w.height && it.config == config } ?: Bitmap.createBitmap(w.width, w.height, config)
      // No density: a canvas of a Surface scales nothing.
      b.density = Bitmap.DENSITY_NONE
      if (had != null) Canvas(b).drawBitmap(had, 0f, 0f, android.graphics.Paint().apply { blendMode = android.graphics.BlendMode.SRC })
      w.next = b
      w.drawing = true
      b
    }

  @JvmStatic
  fun post(id: Long, canvas: Canvas) {
    canvas.setBitmap(null)
    val w = of(id) ?: return
    synchronized(w) {
      if (!w.drawing) return
      w.drawing = false
      val was = w.shown
      w.shown = w.next
      w.next = was
      w.frames++
    }
  }

  /** The number of a Surface that is one of these, and is there. */
  fun numberOf(surface: Surface) = (surface.get("mNativeObject") as Long).takeIf { of(it) != null }

  /** Width, height and format; null once it is gone. */
  fun shape(id: Long): IntArray? = of(id)?.let { intArrayOf(it.width, it.height, it.format) }

  /** Another Surface of the same. */
  fun again(id: Long): Surface? {
    if (of(id) == null) return null
    hold(id)
    return Surface().also { method(Surface::class.java, "setNativeObjectLocked", 1).on(it, id) }
  }

  /** Shows what a library drew (crates/emu-elfload/src/window.rs): [pixels] are its own again after this. */
  fun give(id: Long, pixels: java.nio.ByteBuffer, width: Int, height: Int, format: Int) {
    val w = of(id) ?: return
    synchronized(w) {
      val config = if (format == PixelFormat.RGB_565) Bitmap.Config.RGB_565 else Bitmap.Config.ARGB_8888
      val b = w.next?.takeIf { !w.drawing && it.width == width && it.height == height && it.config == config } ?: Bitmap.createBitmap(width, height, config)
      b.density = Bitmap.DENSITY_NONE
      b.copyPixelsFromBuffer(pixels)
      // A window without alpha covers what is behind it, whatever its buffer says.
      if (config == Bitmap.Config.ARGB_8888) b.setHasAlpha(format == PixelFormat.RGBA_8888 && PixelFormat.formatHasAlpha(w.format))
      if (!w.drawing) w.next = w.shown
      w.shown = b
      w.frames++
    }
  }

  /**
   * Has the window at [root] be laid out as [width] x [height], and its Surface with it when the app took that; whether
   * that is a new one, which the app is then asked to draw.
   */
  fun lay(root: Any, there: Boolean, width: Int, height: Int, format: Int): Boolean {
    val s = root.get("mSurface") as? WindowSurface ?: return false
    s.there = there
    if (root.get("mSurfaceHolder") == null) return false
    s.taken = true
    val had = numberOf(s)
    if (there && had == null) s.set("mNativeObject", make(width, height, format)) else if (there) resize(had!!, width.toLong(), height.toLong(), format)
    if (!there && had != null) {
      s.set("mNativeObject", 0L)
      release(had)
    }
    return there && had == null
  }

  /** The picture of a window whose Surface the app took, black until it gives one; null for any other window. */
  fun ofWindow(root: Any): Bitmap? {
    val s = (root.get("mSurface") as? WindowSurface)?.takeIf { it.taken } ?: return null
    val w = numberOf(s)?.let { of(it) }
    return w?.let { synchronized(it) { it.shown } } ?: Bitmap.createBitmap(1, 1, Bitmap.Config.RGB_565)
  }

  @JvmStatic fun queue() = make(0, 0, PixelFormat.RGBA_8888)

  @JvmStatic
  fun resize(id: Long, width: Long, height: Long, format: Int) {
    val w = of(id) ?: return
    synchronized(w) {
      w.width = width.toInt()
      w.height = height.toInt()
      w.format = ofPixels(format)
    }
  }

  /** The number a Surface that has [had] keeps for the queue's: the same one stays. */
  @JvmStatic
  fun fromQueue(had: Long, queue: Long): Long {
    if (had != queue) hold(queue)
    return queue
  }

  /** The app's SurfaceViews in a window, each with the picture it shows; those under the window first, as they lie. */
  fun views(root: View): List<Shown> {
    val found = ArrayList<Shown>()
    fun look(v: View) {
      if (v.visibility != View.VISIBLE) return
      if (v is SurfaceView) {
        val picture = of(v.holder.surface.get("mNativeObject") as Long)?.let { synchronized(it) { it.shown } }
        if (picture != null) found += Shown(v, v.get("mSubLayer") as Int, picture)
      }
      if (v is ViewGroup) for (i in 0 until v.childCount) look(v.getChildAt(i))
    }
    look(root)
    return found.sortedBy { it.layer }
  }

  class Shown(val view: View, val layer: Int, val picture: Bitmap) {
    fun draw(on: Canvas) {
      val at = IntArray(2).also { view.getLocationOnScreen(it) }
      on.drawBitmap(picture, null, Rect(at[0], at[1], at[0] + view.width, at[1] + view.height), null)
    }
  }
}

/**
 * A window's own Surface. Android's code draws the window there, which Screen does here; so only a SurfaceView, which has
 * a surface while its window has one, is told that it is valid. An app that draws the window itself has a real one.
 */
class WindowSurface : Surface() {
  /** Whether the window is laid out and shown. */
  var there = false

  /** Whether the app draws the window: then it is a Surface as any other. */
  var taken = false

  override fun isValid() = there && (taken || Throwable().stackTrace.getOrNull(1)?.className == SurfaceView::class.java.name)

  override fun release() {}
}
