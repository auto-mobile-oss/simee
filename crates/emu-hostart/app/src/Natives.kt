// The framework's natives that nothing on this host implements, and the few answered for real.
package simee.host

import android.os.SystemClock
import android.os.SystemProperties
import dalvik.system.DexFile
import java.io.File
import java.lang.reflect.Executable
import java.lang.reflect.Method
import java.lang.reflect.Modifier
import java.util.zip.ZipFile

/** The natives nothing registered: found by the entry point ART gives one, and answered by a library made of them. */
object Natives {
  @JvmStatic external fun entry(artMethod: Long): Long

  /** Whether calls() has the counts of the library at [path], of [n] functions. */
  @JvmStatic private external fun count(path: String, n: Int): Boolean

  @JvmStatic private external fun calls(): IntArray

  private var stubbed = emptyList<String>()

  /** SystemClock's natives are answered for real, though a stub was there first (only this program called one). */
  var clockAnswered = false

  /** The stubs that were called. */
  fun called(): List<String> =
    calls().let { n -> stubbed.filterIndexed { i, it -> n[i] > 0 && !(clockAnswered && it.startsWith("android.os.SystemClock.")) } }

  /** SystemClock's uptime on System.nanoTime()'s clock: a frame compares the two, and on a Mac they differ. */
  @JvmStatic external fun oneClock(systemClock: Class<*>): Boolean

  /** NetworkUtils binds to the one network there is ([WiFi]). */
  @JvmStatic external fun oneNetwork(networkUtils: Class<*>): Boolean

  /** Has [ours] answer NetworkUtils's questions for names. */
  @JvmStatic external fun resolver(networkUtils: Class<*>, ours: Class<*>): Boolean

  /** Who a name is, and what this process and thread used: 0, a stub's answer, is none of Android's. */
  @JvmStatic external fun processFacts(process: Class<*>, clock: Class<*>, debug: Class<*>): Boolean

  /** How many ms this process's threads but the calling one have run, together. */
  @JvmStatic external fun othersRan(): Long

  /** Whether one of them runs now or waits for a core: on a busy host a thread with work to do may get no time. */
  @JvmStatic external fun othersReady(): Boolean

  /** SystemProperties.find() finds nothing: layoutlib 15 ends the process there ("supported only on device"). */
  @JvmStatic external fun noHandles(systemProperties: Class<*>): Boolean

  /** An APK is always as it was when opened: layoutlib 15's own answer locks a mutex that isn't there. */
  @JvmStatic external fun unchangedApks(apkAssets: Class<*>): Boolean

  /** No asset has a file descriptor, so its reader streams it: layoutlib 15 throws something no reader expects. */
  @JvmStatic external fun streamedAssets(apkAssets: Class<*>): Boolean

  /** VirtualRefBasePtr's two natives, for real. */
  @JvmStatic external fun strongRefs(pointer: Class<*>): Boolean

  /** Runs [what], which hands layoutlib its first buffer: it then finds the fields it asks for. */
  @JvmStatic private external fun buffers(what: Runnable)

  /** An app copies a Bitmap's pixels out and in with red first; out and in are what did it, [known] a Bitmap of 3 x 2. */
  @JvmStatic private external fun redFirst(bitmap: Class<*>, out: Long, into: Long, known: Long): Boolean

  /** Has Bitmap.copyPixelsToBuffer and copyPixelsFromBuffer work, with a phone's order of colors. */
  fun pixels() {
    val c = android.graphics.Bitmap::class.java
    val red = android.graphics.Bitmap.createBitmap(3, 2, android.graphics.Bitmap.Config.ARGB_8888).apply { setPixel(0, 0, 0xffff0000.toInt()) }
    val to = java.nio.ByteBuffer.allocateDirect(24)
    buffers { red.copyPixelsToBuffer(to) }
    if (to.get(0).toInt() != 0) return
    fun of(name: String) = entryOf(c.declaredMethods.single { it.name == name })
    check(redFirst(c, of("nativeCopyPixelsToBuffer"), of("nativeCopyPixelsFromBuffer"), field(c, "mNativePtr").getLong(red))) { "Bitmap's copies were not replaced" }
  }

  /** Has the Surfaces an app draws into kept by [answers] (Surfaces.kt); [was] is what answered Surface's natives. */
  @JvmStatic external fun surfaces(surface: Class<*>, queue: Class<*>, answers: Class<*>, was: LongArray): Boolean

  /** And a SurfaceTexture's, a TextureView's and its layer's. */
  @JvmStatic external fun textures(texture: Class<*>, view: Class<*>, layer: Class<*>): Boolean

  /** And has them told of an ImageReader's Surface and images, which [surface] and [image] made. */
  @JvmStatic external fun readers(reader: Class<*>, surface: Long, image: Long): Boolean

  /** Has MediaCodec's natives and MediaCodecList's answered by [answers] (Codecs.kt). */
  @JvmStatic external fun codecs(codec: Class<*>, list: Class<*>, answers: Class<*>): Boolean

  /** AudioTrack's and what AudioSystem says of the way out, which [answers] (Sounds) has. */
  @JvmStatic external fun sounds(track: Class<*>, system: Class<*>, answers: Class<*>): Boolean

  /** Has android.os.Trace's sections, and this program's spans, kept from here on. */
  @JvmStatic external fun spans(trace: Class<*>): Boolean

  @JvmStatic external fun spanBegin(name: String)

  @JvmStatic external fun spanEnd()

  /** A span of this thread's from [began] to [now], both System.nanoTime()'s. */
  @JvmStatic external fun spanSince(name: String, began: Long, now: Long)

  /** The spans so far, a JSON object a line (`sim_core::spans::Span`). */
  @JvmStatic external fun writeSpans(path: String): Boolean

  /** Never defined: what an unregistered native's entry looks like. */
  @JvmStatic external fun missing()

  @dalvik.annotation.optimization.CriticalNative @JvmStatic external fun missingCritical()

  private val artMethod = Executable::class.java.getDeclaredField("artMethod").apply { isAccessible = true }

  private fun entryOf(m: Method) = entry(artMethod.getLong(m))

  fun entryOf(c: Class<*>, name: String) = entryOf(c.declaredMethods.single { it.name == name && Modifier.isNative(it.modifiers) })

  /** System.loadLibrary takes Android's own libraries too (crates/emu-elfload); original is what it was. */
  @JvmStatic external fun loader(runtime: Class<*>, system: Class<*>, original: Long): Boolean

  /** Whether the loader is there, which also answers what follows. */
  var hasLoader = false
    private set

  /** A file of /proc that this host has none of (crates/emu-elfload/src/bionic/proc.rs), open; -1 when it isn't one. */
  @JvmStatic external fun proc(path: String): Int

  /** This thread's number as on Android, where the main one's is the process's. */
  @JvmStatic external fun threadId(): Int

  /** The folder of an APK's libraries that this host runs: Android's name for the instruction set of the runtime. */
  val abi = if (dalvik.system.VMRuntime.getRuntime().vmInstructionSet() == "arm64") "arm64-v8a" else "x86_64"

  /** The loader's file beside the program's native library: a Mac's is a dylib. */
  val loaderFile = if (abi == "arm64-v8a") "libsimee_loader.dylib" else "libsimee_loader.so"

  /** Has System.loadLibrary load the app's libraries for this host's ABI, unpacked into dir, with the loader in that file. */
  fun loadLibraries(file: File, apks: List<File>, dir: File, fonts: File, gl: File?) {
    dir.mkdirs()
    for (apk in apks) ZipFile(apk).use { zip ->
      for (e in zip.entries()) {
        val name = e.name.substringAfterLast('/')
        if (e.name != "lib/$abi/$name" || !name.endsWith(".so")) continue
        // The base's, as the package manager keeps the first of two with one name.
        if (File(dir, name).exists()) continue
        zip.getInputStream(e).use { from -> File(dir, name).outputStream().use { from.copyTo(it) } }
      }
    }
    System.load(file.path)
    val m = Runtime::class.java.declaredMethods.single { it.name == "nativeLoad" && it.parameterCount == 3 }
    check(loader(Runtime::class.java, System::class.java, entryOf(m))) { "Runtime.nativeLoad was not replaced" }
    check(activities(android.app.NativeActivity::class.java, android.view.InputQueue::class.java)) { "NativeActivity's natives were not replaced" }
    hasLoader = true
    systemFonts(fonts.path)
    if (gl != null) {
      openGl(gl.path)
      val classes = OPEN_GL.map { Class.forName(it, false, null) }.toTypedArray()
      check(openGlClasses(classes, Class.forName("android.opengl.GLUtils", false, null))) { "OpenGL's natives were not replaced" }
      hasGl = true
    }
  }

  /** Whether an app's libraries have OpenGL ES, from the renderer simee keeps for its emulator (crates/emu-elfload/src/gl.rs). */
  var hasGl = false
    private set

  @JvmStatic private external fun openGl(dir: String)

  /** This thread's OpenGL context, or 0. */
  @JvmStatic external fun glContext(): Long

  /**
   * Binds the app's texture [name] to the pictures of SurfaceTexture [id], and has [picture] be the one there, unless it is
   * null; an [opaque] one hides what is behind it, whatever its pixels say. In this thread's context.
   */
  @JvmStatic external fun film(id: Long, name: Int, picture: android.graphics.Bitmap?, opaque: Boolean)

  /** Deletes the app's texture [name] in this thread's context. */
  @JvmStatic external fun filmless(name: Int)

  /** SurfaceTexture [id] is gone, and its picture with it. */
  @JvmStatic external fun filmGone(id: Long)

  /** Has Java's OpenGL classes ask for their natives, in openGlNatives, when an app first uses one (crates/emu-elfload/src/java_gl.rs). */
  @JvmStatic private external fun openGlClasses(classes: Array<Class<*>>, utilities: Class<*>): Boolean

  private val OPEN_GL =
    listOf("EGL14", "EGL15", "EGLExt", "GLES10", "GLES11", "GLES11Ext", "GLES20", "GLES30", "GLES31", "GLES31Ext", "GLES32").map { "android.opengl.$it" } +
      listOf("EGLImpl", "GLImpl").map { "com.google.android.gles_jni.$it" }

  /** The natives [c] declares, a line each: its name, theirs, and their signature. */
  @JvmStatic
  fun openGlNatives(c: Class<*>): String {
    // Android's own code gives the first two these when they are first used.
    when (c.simpleName) {
      "EGL14" -> for (kind in listOf("Context", "Display", "Surface")) field(c, "EGL_NO_${kind.uppercase()}").set(null, eglObject("EGL$kind", 0))
      "EGL15" -> {
        for (kind in listOf("Context", "Display", "Surface")) field(c, "EGL_NO_${kind.uppercase()}").set(null, openGlMade("EGL$kind", 0))
        for (kind in listOf("Image", "Sync")) field(c, "EGL_NO_${kind.uppercase()}").set(null, eglObject("EGL$kind", 0))
      }
    }
    return c.declaredMethods.filter { Modifier.isNative(it.modifiers) && it.name != "_nativeClassInit" }.joinToString("\n") { "${c.simpleName} ${it.name} ${signature(it)}" }
  }

  private fun eglObject(kind: String, handle: Long): Any =
    Class.forName(if (kind.endsWith("Impl")) "com.google.android.gles_jni.$kind" else "android.opengl.$kind", false, null).getDeclaredConstructor(java.lang.Long.TYPE).apply { isAccessible = true }.newInstance(handle)

  /** The object that keeps what EGL gave; for nothing, the one that apps compare with. */
  @JvmStatic
  fun openGlMade(kind: String, handle: Long): Any? {
    if (handle != 0L || kind == "EGLConfig") return eglObject(kind, handle)
    val of = if (kind == "EGLSync" || kind == "EGLImage") android.opengl.EGL15::class.java else android.opengl.EGL14::class.java
    return field(of, "EGL_NO_${kind.removePrefix("EGL").uppercase()}").get(null)
  }

  /** Has the loader answer NativeActivity's and InputQueue's natives (crates/emu-elfload/src/activity.rs, input.rs). */
  @JvmStatic private external fun activities(activity: Class<*>, queue: Class<*>): Boolean

  // What the loader's ANativeWindow, AInputQueue, AConfiguration and ANativeActivity ask. Numbers go over packed.

  private fun packed(size: Int, put: java.nio.ByteBuffer.() -> Unit): ByteArray = java.nio.ByteBuffer.allocate(size).order(java.nio.ByteOrder.LITTLE_ENDIAN).apply(put).array()

  /** The number of an app's Surface or SurfaceTexture, held for the library; null when Android's own code has it or it is gone. */
  @JvmStatic
  fun windowOf(surface: Any): ByteArray? {
    val id =
      when (surface) {
        is android.graphics.SurfaceTexture -> Surfaces.textureSurface(surface)
        else -> (Surfaces.numberOf(surface as android.view.Surface) ?: return null).also { Surfaces.hold(it) }
      }
    return packed(8) { putLong(id) }
  }

  @JvmStatic
  fun windowDone(id: Long): Any? {
    Surfaces.release(id)
    return null
  }

  @JvmStatic fun windowSurface(id: Long): android.view.Surface? = Surfaces.again(id)

  @JvmStatic fun windowShape(id: Long): ByteArray? = Surfaces.shape(id)?.let { s -> packed(12) { s.forEach { putInt(it) } } }

  @JvmStatic
  fun windowGive(id: Long, pixels: java.nio.ByteBuffer, width: Int, height: Int, format: Int): Any? {
    Surfaces.give(id, pixels, width, height, format)
    return null
  }

  /** What input.rs reads: the axes are those up to AXIS_HSCROLL, by their numbers, and then the place on the screen. */
  @JvmStatic
  fun event(e: android.view.InputEvent): ByteArray =
    when (e) {
      is android.view.KeyEvent ->
        packed(52) {
          for (n in intArrayOf(1, e.source, e.deviceId, e.action, e.flags, e.metaState)) putInt(n)
          putLong(e.downTime * 1_000_000).putLong(e.eventTime * 1_000_000)
          putInt(e.keyCode).putInt(e.scanCode).putInt(e.repeatCount)
        }
      is android.view.MotionEvent -> {
        val axes = 11
        packed(76 + e.pointerCount * 8 + (e.historySize + 1) * (8 + e.pointerCount * (axes + 2) * 4)) {
          for (n in intArrayOf(2, e.source, e.deviceId, e.action, e.flags, e.metaState)) putInt(n)
          putLong(e.downTime * 1_000_000).putLong(e.eventTime * 1_000_000)
          putInt(e.buttonState).putInt(e.edgeFlags).putInt(0)
          val (x, y) = e.rawX - e.x to e.rawY - e.y
          putFloat(x).putFloat(y).putFloat(e.xPrecision).putFloat(e.yPrecision)
          putInt(e.pointerCount).putInt(e.historySize + 1)
          for (p in 0 until e.pointerCount) putInt(e.getPointerId(p)).putInt(e.getToolType(p))
          for (h in 0..e.historySize) {
            val now = h == e.historySize
            putLong((if (now) e.eventTime else e.getHistoricalEventTime(h)) * 1_000_000)
            for (p in 0 until e.pointerCount) {
              fun axis(a: Int) = if (now) e.getAxisValue(a, p) else e.getHistoricalAxisValue(a, p, h)
              for (a in 0 until axes) putFloat(axis(a))
              putFloat(axis(0) + x).putFloat(axis(1) + y)
            }
          }
        }
      }
      else -> error("not an event: $e")
    }

  /** A library is through with an event of an InputQueue, on whatever thread: the queue's own is told. */
  @JvmStatic
  fun finished(queue: java.lang.ref.WeakReference<*>, event: Long, handled: Boolean): Any? {
    android.os.Handler.createAsync(android.os.Looper.getMainLooper()).post {
      queue.get()?.let { method(it.javaClass, "finishInputEvent", 2).on(it, event, handled) }
    }
    return null
  }

  /** Language and country, two letters each, and then what AConfiguration has, in the order configuration.rs reads. */
  @JvmStatic
  fun configuration(): ByteArray {
    val c = android.app.ActivityThread.currentApplication().resources.configuration
    val layout = c.screenLayout
    // "Hidden" only when the soft keyboard is what's hidden, as Resources tells its assets.
    val keys = if (c.keyboardHidden == 1 && c.hardKeyboardHidden == 2) 3 else c.keyboardHidden
    val numbers =
      intArrayOf(c.mcc, c.mnc, c.orientation, c.touchscreen, c.densityDpi, c.keyboard, c.navigation, keys, 0, android.os.Build.VERSION.SDK_INT,
        layout and 15, layout shr 4 and 3, layout shr 8 and 3, c.uiMode and 15, c.uiMode shr 4 and 3, c.screenWidthDp, c.screenHeightDp, c.smallestScreenWidthDp, layout shr 6 and 3)
    return packed(4 + 4 * numbers.size) {
      for (s in listOf(c.locales[0].language, c.locales[0].country)) put(s.padEnd(2, '\u0000').take(2).toByteArray())
      numbers.forEach { putInt(it) }
    }
  }

  /** What a library asks of its activity, on whatever thread. */
  @JvmStatic
  fun please(a: android.app.NativeActivity, what: Int, first: Int, second: Int): Any? {
    android.os.Handler.createAsync(android.os.Looper.getMainLooper()).post {
      when (what) {
        0 -> a.finish()
        1 -> a.window.setFormat(first)
        2 -> a.window.setFlags(first, first or second)
        3 -> method(a.javaClass, "showIme", 1).on(a, first)
        4 -> method(a.javaClass, "hideIme", 1).on(a, first)
      }
    }
    return null
  }

  /** This thread's Looper, for a library that has it watch files (crates/emu-elfload/src/looper.rs). */
  @JvmStatic fun looper(): android.os.Looper? = android.os.Looper.myLooper()

  /** Has the Looper call ready() with these, past any barrier: a watched file waits for no frame. */
  @JvmStatic
  fun post(looper: android.os.Looper, key: Long, events: Long): Any? {
    android.os.Handler.createAsync(looper).post { ready(key, events) }
    return null
  }

  @JvmStatic private external fun ready(key: Long, events: Long)

  /** The signature of a method a library has an id of; the loader asks (crates/emu-elfload/src/calls.rs). */
  @JvmStatic
  fun signatureOf(m: Any): String =
    when (m) {
      is Method -> signature(m)
      is java.lang.reflect.Constructor<*> -> m.parameterTypes.joinToString("", "(", ")V") { descriptor(it) }
      else -> error("not a method: $m")
    }

  /** The native method that a library's Java_package_Class_method[__arguments] is: its class, name, signature and ArtMethod. */
  @JvmStatic
  fun exported(loader: ClassLoader?, symbol: String): Array<Any>? {
    // A name that starts with an underscore has two in a row as well, the second of them part of "_1".
    val split = symbol.removePrefix("Java_").split(Regex("__(?![0-3])"), limit = 2)
    fun plain(s: String) = Regex("_(0[0-9a-f]{4}|[123])|_").replace(s) {
      when (val code = it.groupValues[1]) { "" -> "/"; "1" -> "_"; "2" -> ";"; "3" -> "["; else -> code.drop(1).toInt(16).toChar().toString() }
    }
    val name = plain(split[0])
    val c = try { Class.forName(name.substringBeforeLast('/').replace('/', '.'), false, loader) } catch (e: ClassNotFoundException) { return null }
    // Not getDeclaredMethods, which wants every class that any of them names: a library made for more than Android names some of a desktop's.
    val all = unchecked.invoke(c, false) as Array<*>
    for (m in all) {
      if (m !is Method || !Modifier.isNative(m.modifiers) || m.name != name.substringAfterLast('/')) continue
      val signature = try { signature(m) } catch (e: NoClassDefFoundError) { continue }
      if (split.size == 1 || signature.substringBefore(')') == "(" + plain(split[1])) return arrayOf(c, m.name, signature, artMethod.getLong(m).toString())
    }
    return null
  }

  /** The ArtMethods of the native methods of [c], or of what it extends, that a library registers by "name(arguments)answer", a line each; null when it lacks one. */
  @JvmStatic
  fun declared(c: Class<*>, wanted: String): String? {
    val names = wanted.split('\n')
    val left = names.toHashSet()
    val found = HashMap<String, Long>()
    var at: Class<*>? = c
    while (at != null && left.isNotEmpty()) {
      for (m in unchecked.invoke(at, false) as Array<*>) {
        if (m !is Method || !Modifier.isNative(m.modifiers)) continue
        val name = m.name + try { signature(m) } catch (e: NoClassDefFoundError) { continue }
        if (left.remove(name)) found[name] = artMethod.getLong(m)
      }
      at = at.superclass
    }
    return if (left.isEmpty()) names.joinToString(" ") { found[it].toString() } else null
  }

  /** Where the phone's /system/fonts and /system/etc/fonts.xml are on this host, for a library that reads them itself. */
  @JvmStatic external fun systemFonts(dir: String)

  /** The run has a network: the libraries' connections and names are the host's, when [internet] says the app may, and the phone's certificates are in [certificates]. */
  @JvmStatic external fun network(certificates: String, internet: Boolean)

  /** The libraries' network is gone, or back (network.rs). */
  @JvmStatic external fun flightMode(on: Boolean)

  /** java.nio's connections and datagrams fail, or go out again. */
  @JvmStatic external fun flightSockets(on: Boolean)

  /** Puts that check before `connect0` of [net] and `send0` of [datagrams], whose own functions are [connect] and [send]. */
  @JvmStatic external fun flightNio(net: Class<*>, connect: Long, datagrams: Class<*>, send: Long): Boolean

  /** Ends the process's open internet connections; their descriptors. */
  @JvmStatic external fun cutSockets(): IntArray

  /** The run's own `dns`, as the loader reads it (names.rs). */
  @JvmStatic external fun dns(config: String)

  /** A name's addresses by the run's `dns`, with a space between; empty for none, and null when the host is to be asked. */
  @JvmStatic external fun dnsAddresses(name: String): String?

  /** A file that will have the DNS message that answers for [name]'s records of [kind], and then its end. */
  @JvmStatic external fun dnsAsk(name: String, kind: Int): Int

  private val unchecked = Class::class.java.getDeclaredMethod("getDeclaredMethodsUnchecked", java.lang.Boolean.TYPE).apply { isAccessible = true }

  private fun signature(m: Method) =
    m.parameterTypes.joinToString("", "(", ")") { descriptor(it) } + descriptor(m.returnType)

  private fun descriptor(c: Class<*>): String =
    when (c) {
      Void.TYPE -> "V"
      java.lang.Boolean.TYPE -> "Z"
      java.lang.Byte.TYPE -> "B"
      Character.TYPE -> "C"
      java.lang.Short.TYPE -> "S"
      Integer.TYPE -> "I"
      java.lang.Long.TYPE -> "J"
      java.lang.Float.TYPE -> "F"
      java.lang.Double.TYPE -> "D"
      else -> if (c.isArray) c.name.replace('.', '/') else "L${c.name.replace('.', '/')};"
    }

  /**
   * What is missing in the boot jars, a line each (crates/emu-hostart/src/stubs.rs reads them). A long answered is a
   * pointer to a function that does nothing, but in android.net, where it is a network's handle: 0, no network.
   */
  fun missingInBootJars(): List<String> {
    val none = setOf("missing", "missingCritical").map { entryOf(Natives::class.java.getDeclaredMethod(it)) }.toSet()
    val jars = System.getProperty("java.boot.class.path").orEmpty().split(':').filter { "com.android.art" !in it && "i18n" !in it && "conscrypt" !in it }
    val found = ArrayList<String>()
    for (jar in jars) {
      val dex = try { @Suppress("DEPRECATION") DexFile(jar) } catch (e: Exception) { continue }
      for (name in dex.entries()) {
        val c = try { Class.forName(name, false, null) } catch (t: Throwable) { continue }
        val methods = try { c.declaredMethods } catch (t: Throwable) { continue }
        for (m in methods) {
          if (Modifier.isNative(m.modifiers) && entryOf(m) in none) found += "$name\t${m.name}\t${signature(m)}\t${if (name.startsWith("android.net.")) 0 else 1}"
        }
      }
    }
    return found
  }

  /** Loads [library], made of the [list] beside it, for the framework's classes: ART looks in it when one is first called. */
  fun answerMissing(library: File, list: File) {
    val load = Runtime::class.java.declaredMethods.single { it.name == "nativeLoad" && it.parameterCount == 3 }.apply { isAccessible = true }
    load.invoke(null, library.path, null, null)?.let { error("$library: $it") }
    stubbed = list.readLines().map { it.split('\t').let { (owner, name) -> "$owner.$name" } }
    check(count(library.path, stubbed.size)) { "$library has no counts" }
  }
}
