// The framework's natives that nothing on this host implements, and the few answered for real.
package simee.host

import android.os.SystemClock
import android.os.SystemProperties
import dalvik.system.DexFile
import java.io.File
import java.lang.reflect.Executable
import java.lang.reflect.Method
import java.lang.reflect.Modifier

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

  /** Never defined: what an unregistered native's entry looks like. */
  @JvmStatic external fun missing()

  @dalvik.annotation.optimization.CriticalNative @JvmStatic external fun missingCritical()

  private val artMethod = Executable::class.java.getDeclaredField("artMethod").apply { isAccessible = true }

  private fun entryOf(m: Method) = entry(artMethod.getLong(m))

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
