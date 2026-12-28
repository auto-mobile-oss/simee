// The framework's natives that nothing on this host implements, and the few answered for real.
package simee.host

import android.os.SystemClock
import android.os.SystemProperties
import dalvik.system.DexFile
import java.io.File
import java.lang.reflect.Executable
import java.lang.reflect.Method
import java.lang.reflect.Modifier
import java.nio.file.Files
import java.nio.file.Paths
import java.util.zip.ZipFile

/** The natives nothing registered, found by the entry point ART gives one, and stubbed. */
object Natives {
  @JvmStatic external fun entry(artMethod: Long): Long

  @JvmStatic external fun stub(owner: Class<*>, name: String, signature: String, number: Int, pointer: Boolean): Boolean

  @JvmStatic private external fun calls(): IntArray

  private val stubbed = ArrayList<String>()

  /** SystemClock's natives are answered for real, though a stub was there first (only this program called one). */
  var clockAnswered = false

  /** The stubs that were called. */
  fun called(): List<String> =
    calls().let { n -> stubbed.filterIndexed { i, it -> n[i] > 0 && !(clockAnswered && it.startsWith("android.os.SystemClock.")) } }

  /** SystemClock's uptime on System.nanoTime()'s clock: a frame compares the two, and on a Mac they differ. */
  @JvmStatic external fun oneClock(systemClock: Class<*>): Boolean

  /** How many ms this process's threads but the calling one have run, together. */
  @JvmStatic external fun othersRan(): Long

  /** SystemProperties.find() finds nothing: layoutlib 15 ends the process there ("supported only on device"). */
  @JvmStatic external fun noHandles(systemProperties: Class<*>): Boolean

  /** An APK is always as it was when opened: layoutlib 15's own answer locks a mutex that isn't there. */
  @JvmStatic external fun unchangedApks(apkAssets: Class<*>): Boolean

  /** No asset has a file descriptor, so its reader streams it: layoutlib 15 throws something no reader expects. */
  @JvmStatic external fun streamedAssets(apkAssets: Class<*>): Boolean

  /** VirtualRefBasePtr's two natives, for real. */
  @JvmStatic external fun strongRefs(pointer: Class<*>): Boolean

  /** Never defined: what an unregistered native's entry looks like. */
  @JvmStatic external fun missing()

  @dalvik.annotation.optimization.CriticalNative @JvmStatic external fun missingCritical()

  private val artMethod = Executable::class.java.getDeclaredField("artMethod").apply { isAccessible = true }

  private fun entryOf(m: Method) = entry(artMethod.getLong(m))

  /** System.loadLibrary takes Android's own libraries too (crates/emu-elfload); original is what it was. */
  @JvmStatic external fun loader(runtime: Class<*>, original: Long): Boolean

  /** Has System.loadLibrary load the app's arm64 libraries, unpacked into dir, with the loader in that file. */
  fun loadLibraries(file: File, apk: File, dir: File) {
    dir.mkdirs()
    ZipFile(apk).use { zip ->
      for (e in zip.entries()) {
        val name = e.name.substringAfterLast('/')
        if (e.name != "lib/arm64-v8a/$name" || !name.endsWith(".so")) continue
        zip.getInputStream(e).use { from -> File(dir, name).outputStream().use { from.copyTo(it) } }
        // What a Mac's System.mapLibraryName has a library looked for as.
        Files.createSymbolicLink(File(dir, name.removeSuffix(".so") + ".dylib").toPath(), Paths.get(name))
      }
    }
    System.load(file.path)
    val m = Runtime::class.java.declaredMethods.single { it.name == "nativeLoad" && it.parameterCount == 3 }
    check(loader(Runtime::class.java, entryOf(m))) { "Runtime.nativeLoad was not replaced" }
  }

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
    val split = symbol.removePrefix("Java_").split("__", limit = 2)
    fun plain(s: String) = Regex("_(0[0-9a-f]{4}|[123])|_").replace(s) {
      when (val code = it.groupValues[1]) { "" -> "/"; "1" -> "_"; "2" -> ";"; "3" -> "["; else -> code.drop(1).toInt(16).toChar().toString() }
    }
    val name = plain(split[0])
    val c = try { Class.forName(name.substringBeforeLast('/').replace('/', '.'), false, loader) } catch (e: ClassNotFoundException) { return null }
    val m = c.declaredMethods.firstOrNull {
      Modifier.isNative(it.modifiers) && it.name == name.substringAfterLast('/') && (split.size == 1 || signature(it).substringBefore(')') == "(" + plain(split[1]))
    } ?: return null
    return arrayOf(c, m.name, signature(m), artMethod.getLong(m).toString())
  }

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
   * Stubs what is missing in the boot jars, and says how many. A long answered is a pointer to a
   * function that does nothing, but in android.net, where it is a network's handle: 0, no network.
   */
  fun stubMissing(): Int {
    val none = setOf("missing", "missingCritical").map { entryOf(Natives::class.java.getDeclaredMethod(it)) }.toSet()
    val jars = System.getProperty("java.boot.class.path").orEmpty().split(':').filter { "com.android.art" !in it && "i18n" !in it && "conscrypt" !in it }
    for (jar in jars) {
      val dex = try { @Suppress("DEPRECATION") DexFile(jar) } catch (e: Exception) { continue }
      for (name in dex.entries()) {
        val c = try { Class.forName(name, false, null) } catch (t: Throwable) { continue }
        val methods = try { c.declaredMethods } catch (t: Throwable) { continue }
        for (m in methods) {
          if (Modifier.isNative(m.modifiers) && entryOf(m) in none && stub(c, m.name, signature(m), stubbed.size, !name.startsWith("android.net."))) stubbed += "$name.${m.name}"
        }
      }
    }
    return stubbed.size
  }
}
