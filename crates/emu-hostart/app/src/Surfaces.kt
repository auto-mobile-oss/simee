// The surfaces an app draws into itself: a SurfaceView's, and a window's that the app took (NativeActivity). On a phone
// another process shows what is drawn there, under or over the app's window; here each is a picture in memory, which
// Screen puts where the phone would. The natives of native/hostapp.c ask this for those, and Android's own code for the
// others, such as the renderer's own.
package simee.host

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.HardwareRenderer
import android.graphics.PixelFormat
import android.graphics.Rect
import android.graphics.SurfaceTexture
import android.graphics.TextureLayer
import android.media.ImageReader
import android.view.Surface
import android.view.SurfaceView
import android.view.TextureView
import android.view.View
import android.view.ViewGroup
import java.lang.ref.WeakReference

object Surfaces {
  /** What is behind a Surface: the picture last given to the screen, and the one being drawn. */
  private class Window(var width: Int, var height: Int, var format: Int) {
    var shown: Bitmap? = null
    var next: Bitmap? = null
    var drawing = false
    var frames = 0L

    /** Which Surfaces and queues have it: with none it is gone. */
    var held = 1

    /** The SurfaceTexture it is, which is told of each picture. */
    var texture: WeakReference<SurfaceTexture>? = null

    /** When the picture was given. */
    var time = 0L

    /** The app's own texture that has a SurfaceTexture's pictures, and its OpenGL context, which is 0 until one was asked for. */
    var name: Int? = null
    var context = 0L

    /** Which picture is in it, of when: another only when the app asks. */
    var taken = 0L
    var takenTime = 0L

    /** The ImageReader it is, and the pictures that wait there. */
    var reader: WeakReference<ImageReader>? = null
    val waiting = ArrayDeque<Bitmap>()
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

  /** Whether any has a picture of the app's: a renderer's own buffer never does. */
  @Synchronized fun any() = all.values.any { it.shown != null || it.next != null }

  fun install() {
    val surface = Surface::class.java
    val own = listOf("nativeIsValid", "nativeLockCanvas", "nativeUnlockCanvasAndPost", "nativeRelease", "nativeGetWidth", "nativeGetHeight", "nativeGetNextFrameNumber",
      // These have nothing to do for one of these: no other process shows it.
      "nativeIsConsumerRunningBehind", "nativeAllocateBuffers", "nativeSetScalingMode", "nativeForceScopedDisconnect", "nativeSetSharedBufferModeEnabled",
      "nativeSetAutoRefreshEnabled", "nativeSetFrameRate", "nativeDestroy")
    val reader = ImageReader::class.java
    check(Natives.textures(SurfaceTexture::class.java, TextureView::class.java, TextureLayer::class.java)) { "SurfaceTexture's natives were not replaced" }
    check(Natives.surfaces(surface, android.graphics.BLASTBufferQueue::class.java, javaClass, LongArray(own.size) { Natives.entryOf(surface, own[it]) })) { "Surface's natives were not replaced" }
    check(Natives.readers(reader, Natives.entryOf(reader, "nativeGetSurface"), Natives.entryOf(reader, "nativeImageSetup"))) { "ImageReader's natives were not replaced" }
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
      w.count()
      w.keep()
    }
    tell(w)
  }

  private fun Window.count() {
    frames++
    time = System.nanoTime()
  }

  /** Keeps the picture for an ImageReader, which gets each in its turn, and no more than it has room for. */
  private fun Window.keep() {
    val most = reader?.get()?.maxImages ?: return
    waiting += shown!!.copy(shown!!.config!!, false)
    if (waiting.size > most) waiting.removeFirst()
  }

  /** Tells who shows it that there is a new picture. */
  private fun tell(w: Window) {
    w.texture?.let { if (it.get() != null) method(SurfaceTexture::class.java, "postEventFromNative", 1).on(null, it) }
    w.reader?.let { if (it.get() != null) method(ImageReader::class.java, "postEventFromNative", 1).on(null, it) }
  }

  /** The number of a Surface that is one of these, and is there. */
  fun numberOf(surface: Surface): Long? {
    val h = surface.get("mNativeObject") as Long
    return if (of(h) != null) h else foreign(h).takeIf { it != 0L }
  }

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
      w.count()
      w.keep()
    }
    tell(w)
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

  // SurfaceTexture, by the number in its mSurfaceTexture.

  private fun of(t: SurfaceTexture) = of(t.get("mSurfaceTexture") as Long)

  @JvmStatic
  fun texture(t: SurfaceTexture, weak: WeakReference<SurfaceTexture>, detached: Boolean, name: Int) {
    val id = make(1, 1, PixelFormat.RGBA_8888)
    of(id)!!.texture = weak
    if (!detached) of(id)!!.name = name
    t.set("mSurfaceTexture", id)
  }

  @JvmStatic
  fun textureSize(t: SurfaceTexture, width: Int, height: Int) {
    val w = of(t) ?: return
    synchronized(w) {
      w.width = width
      w.height = height
    }
  }

  /** Released, or collected: whoever still has a Surface of it can draw into it no more. */
  @JvmStatic
  fun textureGone(t: SurfaceTexture) {
    val id = t.get("mSurfaceTexture") as Long
    val w = synchronized(this) { all.remove(id) } ?: return
    // An app may be putting a picture in its texture on another thread.
    synchronized(w) { if (w.taken != 0L) Natives.filmGone(id) }
  }

  /** Puts the last picture in the app's texture, in the OpenGL context of this thread, which stays the one it is for. */
  @JvmStatic
  fun textureUpdate(t: SurfaceTexture) {
    val id = t.get("mSurfaceTexture") as Long
    val w = of(id) ?: throw RuntimeException("Error during updateTexImage (see logcat for details)")
    synchronized(w) {
      // For no texture there is nothing to do, and Android says nothing of it either.
      val name = w.name ?: return
      val now = if (Natives.hasGl) Natives.glContext() else 0L
      check(now != 0L && (w.context == 0L || w.context == now)) { "Unable to update texture contents (see logcat for details)" }
      w.context = now
      val picture = w.shown?.takeIf { w.taken != w.frames }
      Natives.film(id, name, picture, picture != null && !picture.hasAlpha())
      w.taken = w.frames
      if (picture != null) w.takenTime = w.time
    }
  }

  /** What Android answers when it can't: any number but 0 will do. */
  private const val REFUSED = -22

  /** Takes the texture from the app's context, which has it no more; the picture stays for another. */
  @JvmStatic
  fun textureDetach(t: SurfaceTexture): Int {
    val w = of(t) ?: return REFUSED
    synchronized(w) {
      val name = w.name ?: return REFUSED
      val now = if (Natives.hasGl) Natives.glContext() else 0L
      if (now == 0L || (w.context != 0L && w.context != now)) return REFUSED
      Natives.filmless(name)
      w.name = null
      w.context = 0L
    }
    return 0
  }

  @JvmStatic
  fun textureAttach(t: SurfaceTexture, name: Int): Int {
    val id = t.get("mSurfaceTexture") as Long
    val w = of(id) ?: return REFUSED
    synchronized(w) {
      val now = if (Natives.hasGl) Natives.glContext() else 0L
      if (now == 0L || w.name != null) return REFUSED
      w.name = name
      w.context = now
      Natives.film(id, name, null, false)
    }
    return 0
  }

  /** The first row is the upper one, where OpenGL has the lower one first; before any picture, nothing is turned. */
  @JvmStatic
  fun textureMatrix(t: SurfaceTexture, to: FloatArray) {
    android.opengl.Matrix.setIdentityM(to, 0)
    if ((of(t)?.taken ?: 0L) == 0L) return
    to[5] = -1f
    to[13] = 1f
  }

  @JvmStatic fun textureTime(t: SurfaceTexture): Long = of(t)?.takenTime ?: 0L

  @JvmStatic fun textureReleased(t: SurfaceTexture) = of(t) == null

  @JvmStatic
  fun textureSurface(t: SurfaceTexture): Long {
    val id = t.get("mSurfaceTexture") as Long
    require(of(id) != null) { "the SurfaceTexture was released" }
    hold(id)
    return id
  }

  // TextureView. Its own code makes the SurfaceTexture and tells the app, once it has a renderer's layer.

  @JvmStatic fun window(v: TextureView, t: SurfaceTexture) = v.set("mNativeWindow", textureSurface(t))

  @JvmStatic
  fun windowGone(v: TextureView) {
    release(v.get("mNativeWindow") as Long)
    v.set("mNativeWindow", 0L)
  }

  private val views = java.util.WeakHashMap<TextureLayer, WeakReference<TextureView>>()

  /** What a TextureView's layer asks of its renderer: only for its picture. */
  private object Layers : HardwareRenderer() {
    override fun copyLayerInto(layer: TextureLayer, bitmap: Bitmap): Boolean {
      val picture = views[layer]?.get()?.surfaceTexture?.let { pictureOf(it) } ?: return false
      Canvas(bitmap).drawBitmap(picture, null, Rect(0, 0, bitmap.width, bitmap.height), null)
      return true
    }

    override fun detachSurfaceTexture(layer: Long) {}

    override fun pushLayerUpdate(layer: TextureLayer) {}

    override fun onLayerDestroyed(layer: TextureLayer) {}
  }

  private fun pictureOf(t: SurfaceTexture) = of(t)?.let { synchronized(it) { it.shown } }

  private fun textures(root: View): List<TextureView> {
    val found = ArrayList<TextureView>()
    fun look(v: View) {
      if (v.visibility != View.VISIBLE) return
      if (v is TextureView) found += v
      if (v is ViewGroup) for (i in 0 until v.childCount) look(v.getChildAt(i))
    }
    look(root)
    return found
  }

  /**
   * Gives a layer to each TextureView about to be drawn first, as TextureView.getTextureLayer does with a window's
   * renderer, which is none here: Screen draws the windows.
   */
  fun layers(root: View) {
    for (v in textures(root)) {
      if (v.get("mLayer") != null || v.width == 0 || v.height == 0) continue
      // The host's renderer makes none, so this one has nothing behind it: drawing it draws nothing.
      val layer = bare<TextureLayer>()
      layer.set("mRenderer", Layers)
      layer.set("mFinalizer", bare<com.android.internal.util.VirtualRefBasePtr>())
      synchronized(views) { views[layer] = WeakReference(v) }
      v.set("mLayer", layer)
      val made = v.get("mSurface") == null
      if (made) v.set("mSurface", SurfaceTexture(false))
      val texture = v.get("mSurface") as SurfaceTexture
      if (made) window(v, texture)
      texture.setDefaultBufferSize(v.width, v.height)
      texture.setOnFrameAvailableListener(v.get("mUpdateListener") as SurfaceTexture.OnFrameAvailableListener, v.handler)
      if (made) v.surfaceTextureListener?.onSurfaceTextureAvailable(texture, v.width, v.height)
    }
  }

  /**
   * Has [draw] draw the window at [root] with its TextureViews' pictures: each is its view's drawing cache for that
   * while, which a parent draws in the view's place with all that applies to a view.
   */
  fun withTextures(root: View, draw: () -> Unit) {
    val shown =
      textures(root).filter { v ->
        val picture = v.surfaceTexture?.let { pictureOf(it) } ?: return@filter false
        if (v.width == 0 || v.height == 0) return@filter false
        val b = Bitmap.createBitmap(v.width, v.height, Bitmap.Config.ARGB_8888)
        b.density = Bitmap.DENSITY_NONE
        val all = Rect(0, 0, v.width, v.height)
        Canvas(b).apply {
          concat(v.getTransform(null))
          if (v.isOpaque) drawRect(all, android.graphics.Paint())
          drawBitmap(picture, null, all, android.graphics.Paint(android.graphics.Paint.FILTER_BITMAP_FLAG))
        }
        v.set("mDrawingCache", b)
        true
      }
    try {
      draw()
    } finally {
      for (v in shown) v.set("mDrawingCache", null)
    }
  }

  // ImageReader. Its Surface stays Android's, for a renderer of Android's; what an app draws there itself comes here.

  /** An ImageReader's own number, by its Surface's pointer. */
  private val readers = HashMap<Long, Long>()

  @JvmStatic
  @Synchronized
  fun reader(r: ImageReader, surface: Surface) {
    if (r.imageFormat != PixelFormat.RGBA_8888 && r.imageFormat != PixelFormat.RGBX_8888 && r.imageFormat != PixelFormat.RGB_565) return
    for ((h, id) in readers.toList()) if (all[id]?.reader?.get() == null) readers.remove(h).also { all -= id }
    val id = make(r.width, r.height, r.imageFormat)
    all[id]!!.reader = WeakReference(r)
    readers[surface.get("mNativeObject") as Long] = id
  }

  @JvmStatic @Synchronized fun foreign(surface: Long): Long = readers[surface]?.takeIf { all[it]?.reader?.get() != null } ?: 0

  /**
   * With no [image]: whether [r] has none (ACQUIRE_NO_BUFFERS), as far as known, which is once something was drawn into it
   * here. With one: puts the picture that waited longest there.
   */
  @JvmStatic
  fun image(r: ImageReader, image: android.media.Image?): Int {
    val w = synchronized(this) { all.values.firstOrNull { it.reader?.get() === r } } ?: return 0
    val b =
      synchronized(w) {
        if (w.frames == 0L) return 0
        if (image == null) return if (w.waiting.isEmpty()) 1 else 0
        w.waiting.removeFirst()
      }
    image!!.set("mIsImageValid", true)
    val plane = image.planes[0]
    val row = b.rowBytes
    val pixels = java.nio.ByteBuffer.allocate(row * b.height).also { b.copyPixelsToBuffer(it) }
    for (y in 0 until minOf(b.height, r.height)) {
      plane.buffer.position(y * plane.rowStride)
      plane.buffer.put(pixels.array(), y * row, minOf(row, plane.rowStride))
    }
    plane.buffer.rewind()
    return 0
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
