// Java's own OpenGL: a GLSurfaceView, with EGL10 and GLES20, and then EGL14 and GLES30 in a TextureView's surface. What it
// says is the same on a phone.
package simee.fixture.broadcasts

import android.app.Activity
import android.graphics.Bitmap
import android.graphics.SurfaceTexture
import android.opengl.EGL14
import android.opengl.EGLConfig
import android.opengl.GLES20
import android.opengl.GLES30
import android.opengl.GLSurfaceView
import android.opengl.GLUtils
import android.opengl.Matrix
import android.os.Bundle
import android.view.TextureView
import android.widget.LinearLayout
import android.widget.TextView
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.IntBuffer
import javax.microedition.khronos.opengles.GL10

class JavaGl : Activity() {
  private lateinit var view: TextView
  private val lines = ArrayList<String>()

  private fun say(line: String) {
    android.util.Log.i("simee.fixture", line)
    runOnUiThread {
      lines += line
      view.text = lines.joinToString("\n")
    }
  }

  private fun shader(kind: Int, text: String): Int {
    val s = GLES20.glCreateShader(kind)
    GLES20.glShaderSource(s, text)
    GLES20.glCompileShader(s)
    val done = IntArray(3) { 7 }
    GLES20.glGetShaderiv(s, GLES20.GL_COMPILE_STATUS, done, 1)
    say("shader: ${done.toList()}, a log: ${GLES20.glGetShaderInfoLog(s).isNotEmpty()}, source kept: ${GLES20.glGetShaderSource(s) == text}")
    return s
  }

  private fun refused(what: () -> Unit) =
    try {
      what()
      "nothing"
    } catch (e: RuntimeException) {
      e.javaClass.simpleName
    }

  private val renderer =
    object : GLSurfaceView.Renderer {
      private var program = 0
      private var drawn = false
      private val corners = ByteBuffer.allocateDirect(32).order(ByteOrder.nativeOrder()).asFloatBuffer().put(floatArrayOf(-1f, -1f, 1f, -1f, -1f, 1f, 1f, 1f)).apply { flip() }

      override fun onSurfaceCreated(gl: GL10, config: javax.microedition.khronos.egl.EGLConfig) {
        say("version: ${GLES20.glGetString(GLES20.GL_VERSION).startsWith("OpenGL ES ")}, by GL10: ${gl.glGetString(GL10.GL_VERSION) == GLES20.glGetString(GLES20.GL_VERSION)}")
        shader(GLES20.GL_VERTEX_SHADER, "no shader")
        val vertex = shader(GLES20.GL_VERTEX_SHADER, "attribute vec2 corner; uniform mat4 turn; varying vec2 at; void main() { at = corner * 0.5 + 0.5; gl_Position = turn * vec4(corner, 0.0, 1.0); }")
        val fragment = shader(GLES20.GL_FRAGMENT_SHADER, "precision mediump float; varying vec2 at; uniform sampler2D picture; uniform vec4 tint[2]; void main() { gl_FragColor = texture2D(picture, at) * tint[1]; }")
        program = GLES20.glCreateProgram()
        GLES20.glAttachShader(program, vertex)
        GLES20.glAttachShader(program, fragment)
        GLES20.glBindAttribLocation(program, 3, "corner")
        GLES20.glLinkProgram(program)
        val size = IntArray(2)
        val type = IntBuffer.allocate(1)
        val name = GLES20.glGetActiveAttrib(program, 0, size, 1, IntArray(1), 0)
        val other = (0 until 3).map { GLES20.glGetActiveUniform(program, it, IntBuffer.wrap(size), type) }.sorted()
        say("attribute: $name ${size[1]} at ${GLES20.glGetAttribLocation(program, "corner")}, uniforms: $other, a type: ${type.get(0) != 0}")
        say("no such: ${GLES20.glGetUniformLocation(program, "nobody")}, log: '${GLES20.glGetProgramInfoLog(program).trim()}'")
      }

      override fun onSurfaceChanged(gl: GL10, width: Int, height: Int) {
        gl.glViewport(0, 0, width, height)
        say("size: $width x $height")
      }

      override fun onDrawFrame(gl: GL10) {
        GLES20.glClearColor(0f, 0f, 0f, 1f)
        gl.glClear(GL10.GL_COLOR_BUFFER_BIT)
        val names = IntArray(2)
        GLES20.glGenTextures(1, names, 1)
        GLES20.glBindTexture(GLES20.GL_TEXTURE_2D, names[1])
        for (p in listOf(GLES20.GL_TEXTURE_MIN_FILTER, GLES20.GL_TEXTURE_MAG_FILTER)) GLES20.glTexParameteri(GLES20.GL_TEXTURE_2D, p, GLES20.GL_NEAREST)
        // Red and then blue, from the first row of the Bitmap on.
        val picture = Bitmap.createBitmap(2, 2, Bitmap.Config.ARGB_8888).apply { setPixels(intArrayOf(-0x10000, -0x10000, -0xffff01, -0xffff01), 0, 2, 0, 0, 2, 2) }
        GLUtils.texImage2D(GLES20.GL_TEXTURE_2D, 0, picture, 0)
        GLES20.glUseProgram(program)
        val turn = FloatArray(20)
        Matrix.setIdentityM(turn, 4)
        GLES20.glUniformMatrix4fv(GLES20.glGetUniformLocation(program, "turn"), 1, false, turn, 4)
        GLES20.glUniform4fv(GLES20.glGetUniformLocation(program, "tint"), 2, floatArrayOf(0f, 0f, 0f, 0f, 1f, 1f, 1f, 1f), 0)
        GLES20.glEnableVertexAttribArray(3)
        GLES20.glVertexAttribPointer(3, 2, GLES20.GL_FLOAT, false, 0, corners)
        GLES20.glDrawArrays(GLES20.GL_TRIANGLE_STRIP, 0, 4)
        if (drawn) return
        drawn = true
        val pixel = ByteBuffer.allocateDirect(4)
        val heap = ByteBuffer.allocate(6).apply { position(2) }.slice()
        GLES20.glReadPixels(10, 10, 1, 1, GLES20.GL_RGBA, GLES20.GL_UNSIGNED_BYTE, pixel)
        GLES20.glReadPixels(10, 290, 1, 1, GLES20.GL_RGBA, GLES20.GL_UNSIGNED_BYTE, heap)
        say("drawn: ${(0 until 4).map { pixel.get(it) }} ${(0 until 4).map { heap.get(it) }}, error: ${GLES20.glGetError()}")
        say(
          "too short: ${refused { GLES20.glUniform4fv(0, 2, FloatArray(8), 1) }}, no array: ${refused { GLES20.glGenBuffers(1, null as IntArray?, 0) }}, " +
            "before it: ${refused { GLES20.glGenBuffers(1, IntArray(1), -1) }}, not direct: ${refused { GLES20.glVertexAttribPointer(3, 2, GLES20.GL_FLOAT, false, 0, ByteBuffer.allocate(8)) }}"
        )
        say("wrong: ${GLES20.glEnable(-1).let { GLES20.glGetError() == GLES20.GL_INVALID_ENUM }}")
        runOnUiThread(::whenBoth)
      }
    }

  private var texture: SurfaceTexture? = null
  private var waited = 0

  /** Once the first has drawn and the other has its surface. */
  private fun whenBoth() {
    if (++waited == 2) Thread { modern(texture!!) }.start()
  }

  /** EGL14 and GLES30, on a thread of its own. */
  private fun modern(to: SurfaceTexture) {
    val display = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY)
    val version = IntArray(3)
    say("display: ${display !== EGL14.EGL_NO_DISPLAY}, started: ${EGL14.eglInitialize(display, version, 0, version, 2)} ${version[0]}, none now: ${EGL14.eglGetCurrentContext() === EGL14.EGL_NO_CONTEXT}")
    val configs = arrayOfNulls<EGLConfig>(3)
    val count = IntArray(1)
    val asked = intArrayOf(EGL14.EGL_RED_SIZE, 8, EGL14.EGL_GREEN_SIZE, 8, EGL14.EGL_BLUE_SIZE, 8, EGL14.EGL_ALPHA_SIZE, 8, EGL14.EGL_RENDERABLE_TYPE, 0x40, EGL14.EGL_NONE)
    say("chose: ${EGL14.eglChooseConfig(display, asked, 0, configs, 1, 1, count, 0)} ${count[0]} ${configs.map { it != null }}")
    val context = EGL14.eglCreateContext(display, configs[1], EGL14.EGL_NO_CONTEXT, intArrayOf(EGL14.EGL_CONTEXT_CLIENT_VERSION, 3, EGL14.EGL_NONE), 0)
    val surface = EGL14.eglCreateWindowSurface(display, configs[1], to, intArrayOf(EGL14.EGL_NONE), 0)
    say("current: ${EGL14.eglMakeCurrent(display, surface, surface, context)}, the same: ${EGL14.eglGetCurrentSurface(EGL14.EGL_DRAW) == surface} ${EGL14.eglGetCurrentContext() == context}")
    val width = IntArray(1)
    EGL14.eglQuerySurface(display, surface, EGL14.EGL_WIDTH, width, 0)
    val large = LongArray(2)
    GLES30.glGetInteger64v(GLES30.GL_MAX_ELEMENT_INDEX, large, 1)
    val made = GLES30.glFenceSync(GLES30.GL_SYNC_GPU_COMMANDS_COMPLETE, 0)
    val waited = GLES30.glClientWaitSync(made, GLES30.GL_SYNC_FLUSH_COMMANDS_BIT, 1_000_000_000L)
    say("width: ${width[0]}, a long: ${large[0]} ${large[1] > 60_000}, a fence: ${GLES30.glIsSync(made)} ${waited != GLES30.GL_WAIT_FAILED}, an extension: ${GLES30.glGetStringi(GLES30.GL_EXTENSIONS, 0).startsWith("GL_")}")
    // More arguments than there are registers, and a boolean and floats among them.
    val textures = IntArray(1)
    GLES30.glGenTextures(1, textures, 0)
    GLES30.glBindTexture(GLES30.GL_TEXTURE_3D, textures[0])
    GLES30.glTexImage3D(GLES30.GL_TEXTURE_3D, 0, GLES30.GL_RGBA8, 2, 2, 2, 0, GLES30.GL_RGBA, GLES30.GL_UNSIGNED_BYTE, null)
    GLES30.glTexSubImage3D(GLES30.GL_TEXTURE_3D, 0, 0, 0, 0, 2, 2, 2, GLES30.GL_RGBA, GLES30.GL_UNSIGNED_BYTE, ByteBuffer.allocateDirect(32))
    GLES30.glClearBufferfv(GLES30.GL_COLOR, 0, floatArrayOf(9f, 0f, 1f, 0f, 1f), 1)
    say("error: ${GLES30.glGetError()}, shown: ${EGL14.eglSwapBuffers(display, surface)}")
    EGL14.eglMakeCurrent(display, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT)
    say("ended: ${EGL14.eglDestroySurface(display, surface)} ${EGL14.eglDestroyContext(display, context)} ${EGL14.eglReleaseThread()} ${EGL14.eglGetError() == EGL14.EGL_SUCCESS}")
    say("no surface: ${refused { EGL14.eglCreateWindowSurface(display, configs[1], null, intArrayOf(EGL14.EGL_NONE), 0) }}")
  }

  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    view = TextView(this)
    val drawing = GLSurfaceView(this)
    drawing.setEGLContextClientVersion(2)
    drawing.setRenderer(renderer)
    drawing.renderMode = GLSurfaceView.RENDERMODE_WHEN_DIRTY
    val moving = TextureView(this)
    moving.surfaceTextureListener =
      object : TextureView.SurfaceTextureListener {
        override fun onSurfaceTextureAvailable(t: SurfaceTexture, width: Int, height: Int) {
          texture = t
          whenBoth()
        }

        override fun onSurfaceTextureSizeChanged(t: SurfaceTexture, width: Int, height: Int) {}

        override fun onSurfaceTextureDestroyed(t: SurfaceTexture) = true

        override fun onSurfaceTextureUpdated(t: SurfaceTexture) {}
      }
    setContentView(
      LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        fitsSystemWindows = true
        addView(moving, 720, 300)
        addView(drawing, 720, 300)
        addView(view)
      }
    )
  }
}
