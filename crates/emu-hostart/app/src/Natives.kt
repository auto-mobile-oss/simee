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

  /** System.loadLibrary takes Android's own libraries too (crates/emu-elfload); original is what it was. */
  @JvmStatic external fun loader(runtime: Class<*>, system: Class<*>, original: Long): Boolean

  /** Whether the loader is there, which also answers what follows. */
  var hasLoader = false
    private set

  /** A file of /proc that this host has none of (crates/emu-elfload/src/bionic/proc.rs), open; -1 when it isn't one. */
  @JvmStatic external fun proc(path: String): Int

  /** This thread's number as on Android, where the main one's is the process's. */
  @JvmStatic external fun threadId(): Int

  /** Has System.loadLibrary load the app's arm64 libraries, unpacked into dir, with the loader in that file. */
  fun loadLibraries(file: File, apks: List<File>, dir: File, fonts: File) {
    dir.mkdirs()
    for (apk in apks) ZipFile(apk).use { zip ->
      for (e in zip.entries()) {
        val name = e.name.substringAfterLast('/')
        if (e.name != "lib/arm64-v8a/$name" || !name.endsWith(".so")) continue
        // The base's, as the package manager keeps the first of two with one name.
        if (File(dir, name).exists()) continue
        zip.getInputStream(e).use { from -> File(dir, name).outputStream().use { from.copyTo(it) } }
      }
    }
    System.load(file.path)
    val m = Runtime::class.java.declaredMethods.single { it.name == "nativeLoad" && it.parameterCount == 3 }
    check(loader(Runtime::class.java, System::class.java, entryOf(m))) { "Runtime.nativeLoad was not replaced" }
    hasLoader = true
    systemFonts(fonts.path)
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

  /** The signature of a method a library has an id of; the loader asks (crates/emu-elfload/src/arch/arm64/calls.rs). */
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
