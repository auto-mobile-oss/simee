// A screen that draws by itself, into the surfaces a phone gives it: what it is told of each, a line each, and colors to
// look for in a picture of it. The same on a phone.
package simee.fixture.broadcasts

import android.app.Activity
import android.graphics.Color
import android.graphics.PixelFormat
import android.graphics.SurfaceTexture
import android.media.ImageReader
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.TextureView
import android.view.ViewGroup
import android.widget.LinearLayout
import android.widget.TextView

class Drawing : Activity() {
  private val lines = ArrayList<String>()
  private lateinit var view: TextView

  private fun say(line: String) {
    lines += line
    view.text = lines.joinToString("\n")
    android.util.Log.i("simee.fixture", line)
  }

  private fun trying(name: String, what: () -> Any?) = say("$name: ${try { what() } catch (t: Throwable) { t }}")

  private fun fill(s: Surface, color: Int): String {
    val c = s.lockCanvas(null)
    val size = "${c.width}x${c.height} ${c.isHardwareAccelerated}"
    c.drawColor(color)
    s.unlockCanvasAndPost(c)
    return size
  }

  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    view = TextView(this)
    val surface = SurfaceView(this)
    surface.holder.addCallback(
      object : SurfaceHolder.Callback2 {
        override fun surfaceCreated(h: SurfaceHolder) = trying("created") { "${h.surface.isValid} ${h.surfaceFrame}" }
        override fun surfaceChanged(h: SurfaceHolder, format: Int, w: Int, height: Int) {
          say("changed: $format ${w}x$height")
          trying("filled") { fill(h.surface, Color.RED) }
        }
        override fun surfaceRedrawNeeded(h: SurfaceHolder) = say("redraw")
        override fun surfaceDestroyed(h: SurfaceHolder) = say("destroyed: ${h.surface.isValid}")
      }
    )
    val texture = TextureView(this)
    texture.surfaceTextureListener =
      object : TextureView.SurfaceTextureListener {
        override fun onSurfaceTextureAvailable(t: SurfaceTexture, w: Int, h: Int) {
          say("texture: ${w}x$h ${texture.isAvailable}")
          trying("texture filled") { Surface(t).let { s -> fill(s, Color.BLUE).also { s.release() } } }
        }
        override fun onSurfaceTextureSizeChanged(t: SurfaceTexture, w: Int, h: Int) = say("texture changed: ${w}x$h")
        override fun onSurfaceTextureDestroyed(t: SurfaceTexture) = true.also { say("texture destroyed") }
        override fun onSurfaceTextureUpdated(t: SurfaceTexture) {}
      }
    trying("image") {
      val r = ImageReader.newInstance(30, 20, PixelFormat.RGBA_8888, 2)
      val size = fill(r.surface, Color.RED)
      val image = r.acquireNextImage()
      val b = image.planes[0].buffer
      "${r.surface.isValid} $size ${List(4) { b.get(it).toInt() and 255 }}".also { image.close(); r.close() }
    }
    trying("images") {
      val r = ImageReader.newInstance(4, 4, PixelFormat.RGBA_8888, 3)
      fill(r.surface, Color.RED)
      fill(r.surface, Color.GREEN)
      val image = r.acquireLatestImage()
      val b = image.planes[0].buffer
      "${List(4) { b.get(it).toInt() and 255 }} ${r.acquireNextImage()}".also { image.close(); r.close() }
    }
    setContentView(
      LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        fitsSystemWindows = true
        addView(surface, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 300))
        addView(texture, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 300))
        addView(view)
      }
    )
    val main = Handler(Looper.getMainLooper())
    main.postDelayed({ surface.layoutParams = surface.layoutParams.apply { height = 200 } }, 900)
    main.postDelayed({ surface.visibility = android.view.View.INVISIBLE }, 1500)
    main.postDelayed({ surface.visibility = android.view.View.VISIBLE }, 2100)
    main.postDelayed({ trying("bitmap") { texture.bitmap?.run { "${width}x$height ${Integer.toHexString(getPixel(5, 5))}" } } }, 2700)
  }
}
