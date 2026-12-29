// What an app draws into a SurfaceTexture, used as a picture in its own OpenGL (`updateTexImage`), as players and cameras
// have it. What it says is the same on a phone.
package simee.fixture.broadcasts

import android.app.Activity
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.SurfaceTexture
import android.opengl.EGL14
import android.opengl.EGLConfig
import android.opengl.EGLContext
import android.opengl.EGLSurface
import android.opengl.GLES11Ext
import android.opengl.GLES20
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.Surface
import android.widget.TextView
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

class Filming : Activity() {
  private val lines = ArrayList<String>()

  private fun say(line: String) {
    android.util.Log.i("simee.fixture", line)
    lines += line
  }

  private fun refused(what: () -> Unit) =
    try {
      what()
      "nothing"
    } catch (e: RuntimeException) {
      "${e.javaClass.simpleName} ${e.message}"
    }

  private val display = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY)
  private lateinit var config: EGLConfig

  private fun context(version: Int): EGLContext =
    EGL14.eglCreateContext(display, config, EGL14.EGL_NO_CONTEXT, intArrayOf(EGL14.EGL_CONTEXT_CLIENT_VERSION, version, EGL14.EGL_NONE), 0)

  private fun offScreen(): EGLSurface =
    EGL14.eglCreatePbufferSurface(display, config, intArrayOf(EGL14.EGL_WIDTH, 40, EGL14.EGL_HEIGHT, 40, EGL14.EGL_NONE), 0)

  private fun use(surface: EGLSurface, context: EGLContext) = check(EGL14.eglMakeCurrent(display, surface, surface, context))

  private fun name() = IntArray(1).also { GLES20.glGenTextures(1, it, 0) }[0]

  private fun number(what: Int) = IntArray(1).also { GLES20.glGetIntegerv(what, it, 0) }[0]

  /** A program that draws the external texture over all of the surface, turned as the SurfaceTexture says. */
  private inner class Drawing {
    private val program = GLES20.glCreateProgram()
    private val corners = ByteBuffer.allocateDirect(32).order(ByteOrder.nativeOrder()).asFloatBuffer().put(floatArrayOf(-1f, -1f, 1f, -1f, -1f, 1f, 1f, 1f)).apply { flip() }

    init {
      for ((kind, text) in listOf(
        GLES20.GL_VERTEX_SHADER to "attribute vec2 corner; uniform mat4 turn; varying vec2 at; void main() { at = (turn * vec4(corner * 0.5 + 0.5, 0.0, 1.0)).xy; gl_Position = vec4(corner, 0.0, 1.0); }",
        GLES20.GL_FRAGMENT_SHADER to "#extension GL_OES_EGL_image_external : require\nprecision mediump float; varying vec2 at; uniform samplerExternalOES film; void main() { gl_FragColor = texture2D(film, at); }",
      )) {
        val s = GLES20.glCreateShader(kind)
        GLES20.glShaderSource(s, text)
        GLES20.glCompileShader(s)
        check(IntArray(1).also { GLES20.glGetShaderiv(s, GLES20.GL_COMPILE_STATUS, it, 0) }[0] == 1) { GLES20.glGetShaderInfoLog(s) }
        GLES20.glAttachShader(program, s)
      }
      GLES20.glBindAttribLocation(program, 0, "corner")
      GLES20.glLinkProgram(program)
    }

    /** The colors above, below, and to the right above. */
    fun colors(film: SurfaceTexture): String {
      GLES20.glUseProgram(program)
      GLES20.glViewport(0, 0, 40, 40)
      GLES20.glUniformMatrix4fv(GLES20.glGetUniformLocation(program, "turn"), 1, false, FloatArray(16).also { film.getTransformMatrix(it) }, 0)
      GLES20.glEnableVertexAttribArray(0)
      GLES20.glVertexAttribPointer(0, 2, GLES20.GL_FLOAT, false, 0, corners)
      GLES20.glDrawArrays(GLES20.GL_TRIANGLE_STRIP, 0, 4)
      val pixel = ByteBuffer.allocateDirect(4)
      return listOf(5 to 35, 5 to 5, 35 to 35).joinToString(" ") { (x, y) ->
        GLES20.glReadPixels(x, y, 1, 1, GLES20.GL_RGBA, GLES20.GL_UNSIGNED_BYTE, pixel)
        (0 until 4).joinToString(",") { (pixel.get(it).toInt() and 255).toString() }
      } + ", error: ${GLES20.glGetError()}"
    }
  }

  /** [above] over [below], and yellow to the right above. */
  private fun paint(to: Surface, above: Int, below: Int) {
    val c: Canvas = to.lockCanvas(null)
    c.drawColor(below)
    val p = Paint().apply { color = above }
    c.drawRect(0f, 0f, c.width.toFloat(), c.height / 2f, p)
    c.drawRect(c.width * 0.75f, 0f, c.width.toFloat(), c.height / 2f, p.apply { color = Color.YELLOW })
    to.unlockCanvasAndPost(c)
  }

  private fun matrix(film: SurfaceTexture) = FloatArray(16).also { film.getTransformMatrix(it) }.joinToString(" ") { "%.3f".format(java.util.Locale.ROOT, it) }

  private fun film() {
    EGL14.eglInitialize(display, null, 0, null, 0)
    val configs = arrayOfNulls<EGLConfig>(1)
    val asked =
      intArrayOf(EGL14.EGL_RED_SIZE, 8, EGL14.EGL_GREEN_SIZE, 8, EGL14.EGL_BLUE_SIZE, 8, EGL14.EGL_ALPHA_SIZE, 8, EGL14.EGL_RENDERABLE_TYPE, 0x40, EGL14.EGL_SURFACE_TYPE, EGL14.EGL_WINDOW_BIT or EGL14.EGL_PBUFFER_BIT, EGL14.EGL_NONE)
    check(EGL14.eglChooseConfig(display, asked, 0, configs, 0, 1, IntArray(1), 0))
    config = configs[0]!!
    val (context, other) = listOf(context(2), context(3))
    val (surface, second) = listOf(offScreen(), offScreen())
    use(surface, context)
    val drawing = Drawing()
    val (name, flat) = listOf(name(), name())
    GLES20.glBindTexture(GLES20.GL_TEXTURE_2D, flat)
    GLES20.glPixelStorei(GLES20.GL_UNPACK_ALIGNMENT, 2)

    val film = SurfaceTexture(name)
    film.setDefaultBufferSize(64, 32)
    val told = CountDownLatch(1)
    film.setOnFrameAvailableListener(
      object : SurfaceTexture.OnFrameAvailableListener {
        override fun onFrameAvailable(t: SurfaceTexture) = told.countDown()
      },
      Handler(Looper.getMainLooper()),
    )
    say("before: ${matrix(film)}, ${film.timestamp}")
    say("nothing yet: ${refused { film.updateTexImage() }}, bound: ${number(GLES11Ext.GL_TEXTURE_BINDING_EXTERNAL_OES) == name}, error: ${GLES20.glGetError()}")
    val to = Surface(film)
    val began = System.nanoTime()
    paint(to, Color.RED, Color.BLUE)
    say("told: ${told.await(10, TimeUnit.SECONDS)}")
    GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, 0)
    film.updateTexImage()
    say("bound: ${number(GLES11Ext.GL_TEXTURE_BINDING_EXTERNAL_OES) == name}, kept: ${number(GLES20.GL_TEXTURE_BINDING_2D) == flat} ${number(GLES20.GL_UNPACK_ALIGNMENT)}")
    say("matrix: ${matrix(film)}, now: ${film.timestamp in began..System.nanoTime()}, space: ${film.dataSpace}")
    say("first: ${drawing.colors(film)}")
    paint(to, Color.GREEN, Color.BLACK)
    say("not yet: ${drawing.colors(film)}")
    film.updateTexImage()
    say("second: ${drawing.colors(film)}")
    val at = film.timestamp
    film.updateTexImage()
    say("the same: ${drawing.colors(film)}, ${film.timestamp == at}")

    // Another size, and see-through.
    film.setDefaultBufferSize(20, 50)
    paint(to, Color.GREEN, 0x80ff0000.toInt())
    film.updateTexImage()
    say("smaller: ${drawing.colors(film)}")

    use(second, other)
    say("another context: ${refused { film.updateTexImage() }}, ${refused { film.detachFromGLContext() }}")
    EGL14.eglMakeCurrent(display, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT)
    say("no context: ${refused { film.updateTexImage() }}")
    use(surface, context)
    say("attached twice: ${refused { film.attachToGLContext(name) }}")
    film.detachFromGLContext()
    say("detached: ${GLES20.glIsTexture(name)}, ${refused { film.updateTexImage() }}, ${refused { film.detachFromGLContext() }}")

    // In the other context, which draws what was there, and then a picture drawn with OpenGL.
    use(second, other)
    val next = name()
    film.attachToGLContext(next)
    val there = Drawing()
    say("attached: ${number(GLES11Ext.GL_TEXTURE_BINDING_EXTERNAL_OES) == next}, ${there.colors(film)}")
    to.release()
    film.setDefaultBufferSize(30, 30)
    val window = EGL14.eglCreateWindowSurface(display, config, film, intArrayOf(EGL14.EGL_NONE), 0)
    use(window, context)
    GLES20.glClearColor(0f, 1f, 1f, 1f)
    GLES20.glClear(GLES20.GL_COLOR_BUFFER_BIT)
    GLES20.glEnable(GLES20.GL_SCISSOR_TEST)
    GLES20.glScissor(0, 0, 30, 15)
    GLES20.glClearColor(1f, 0f, 1f, 1f)
    GLES20.glClear(GLES20.GL_COLOR_BUFFER_BIT)
    say("shown: ${EGL14.eglSwapBuffers(display, window)}")
    use(second, other)
    film.updateTexImage()
    say("by OpenGL: ${there.colors(film)}, space: ${film.dataSpace}")
    film.releaseTexImage()
    film.release()
    say("released: ${refused { film.updateTexImage() }}, ${film.isReleased}")

    val apart = SurfaceTexture(false)
    say("apart: ${refused { apart.updateTexImage() }}, ${refused { apart.detachFromGLContext() }}")
    apart.setDefaultBufferSize(8, 8)
    val early = Surface(apart)
    paint(early, Color.RED, Color.BLUE)
    apart.attachToGLContext(name())
    apart.updateTexImage()
    say("drawn before: ${there.colors(apart)}")
  }

  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    val view = TextView(this).apply { fitsSystemWindows = true }
    setContentView(view)
    Thread {
        try {
          film()
        } catch (e: Throwable) {
          say("failed: $e")
        }
        runOnUiThread { view.text = lines.joinToString("\n") }
      }
      .start()
  }
}
