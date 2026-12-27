// PROOF for simee#5573: the app's own libraries, and a call into one.
package simee.host

import android.app.ActivityThread
import java.io.File
import java.util.zip.ZipFile

object Loaded {
  fun unpack(apk: File, dir: File) {
    dir.mkdirs()
    ZipFile(apk).use { zip ->
      for (e in zip.entries()) {
        if (!e.name.startsWith("lib/arm64-v8a/") || !e.name.endsWith(".so")) continue
        val name = e.name.substringAfterLast('/').removePrefix("lib").removeSuffix(".so")
        zip.getInputStream(e).use { from -> File(dir, System.mapLibraryName(name)).outputStream().use { from.copyTo(it) } }
      }
    }
  }

  /** A quarter of the unit circle, a conic of weight cos(45 degrees), as quadratics: made by the library. */
  fun check(thread: ActivityThread) {
    // Its own System.loadLibrary call.
    Class.forName("androidx.graphics.path.PathIteratorImpl", true, thread.application.classLoader)
    val c = Class.forName("androidx.graphics.path.ConicConverter", true, thread.application.classLoader)
    val m = c.declaredMethods.single { it.name == "internalConicToQuadratics" }.apply { isAccessible = true }
    val receiver = if (java.lang.reflect.Modifier.isStatic(m.modifiers)) null else c.declaredConstructors.minBy { it.parameterCount }.apply { isAccessible = true }.newInstance()
    val out = FloatArray(130)
    fun convert(points: FloatArray, weight: Float) = m.on(receiver, points, 0, out, weight, 0.0001f) as Int
    val n = convert(floatArrayOf(1f, 0f, 1f, 1f, 0f, 1f), 0.70710677f)
    var worst = 0.0
    for (q in 0 until n) for (i in 0..16) {
      val t = i / 16.0
      fun at(k: Int) = (1 - t) * (1 - t) * out[q * 4 + k] + 2 * t * (1 - t) * out[q * 4 + 2 + k] + t * t * out[q * 4 + 4 + k]
      worst = maxOf(worst, Math.abs(Math.hypot(at(0), at(1)) - 1))
    }
    System.err.println("loader: a quarter circle is $n quadratics, at most $worst off the circle, from ${out[0]},${out[1]} to ${out[n * 4]},${out[n * 4 + 1]}")
    val threads = (1..8).map { Thread { repeat(2000) { m.on(receiver, floatArrayOf(1f, 0f, 1f, 1f, 0f, 1f), 0, FloatArray(130), 0.70710677f, 0.0001f) } }.apply { start() } }
    threads.forEach { it.join() }
    System.err.println("loader: 16000 more calls on 8 threads")
  }
}
