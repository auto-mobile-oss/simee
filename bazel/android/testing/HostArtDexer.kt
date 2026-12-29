package dev.simee.bazel.testing

import com.android.tools.r8.ByteDataView
import com.android.tools.r8.CompilationFailedException
import com.android.tools.r8.CompilationMode
import com.android.tools.r8.D8
import com.android.tools.r8.D8Command
import com.android.tools.r8.Diagnostic
import com.android.tools.r8.DiagnosticsHandler
import com.android.tools.r8.DexIndexedConsumer
import com.android.tools.r8.origin.Origin
import java.io.File
import java.time.LocalDateTime
import java.util.TreeMap
import java.util.zip.CRC32
import java.util.zip.ZipEntry
import java.util.zip.ZipFile
import java.util.zip.ZipOutputStream
import kotlin.system.exitProcess

/**
 * Makes one jar host ART loads (`simee host-test`, docs/host-test.md) of several jars of class files:
 * their classes as dex and their resources beside it, the first of two entries of one name as a class
 * loader takes it, `META-INF/services` files joined.
 *
 *     HostArtDexer @ARGS    # a line each: tests|needs, the API level, android.jar, the output, the jars
 *
 * The names a dex can't hold are changed first ([DexNames]). A class D8 refuses all the same is left out so
 * the rest run, and is named with D8's reason in [REJECTED], which `host_test` reads: a test class left out
 * is an error of the run. `assert` is on, as in Gradle's and Bazel's test JVMs.
 */
object HostArtDexer {
  /** `sim_core::host_test::REJECTED_ENTRY`. */
  private const val REJECTED = "META-INF/simee/rejected.json"

  private class ClassOrigin(val entry: String) : Origin(root()) {
    override fun part() = entry
  }

  @JvmStatic
  fun main(args: Array<String>) {
    try {
      make(File(args.single().removePrefix("@")).readLines())
    } catch (e: IllegalStateException) {
      System.err.println("HostArtDexer: ${e.message}")
      exitProcess(1)
    }
  }

  /** Makes the jar [lines] ask for, as [main] reads them. */
  fun make(lines: List<String>) {
    val (kind, api, androidJar, out) = lines
    val classes = LinkedHashMap<String, ByteArray>()
    val resources = LinkedHashMap<String, ByteArray>()
    for (jar in lines.drop(4)) {
      ZipFile(jar).use { zip ->
        for (entry in zip.entries().asSequence().filterNot { it.isDirectory }) {
          val name = entry.name
          val data = { zip.getInputStream(entry).use { it.readBytes() } }
          when {
            isClass(name) -> classes.computeIfAbsent(name) { data() }
            isLeftOut(name) -> {}
            name.startsWith("META-INF/services/") ->
              resources.merge(name, data()) { a, b -> a + '\n'.code.toByte() + b }
            else -> resources.computeIfAbsent(name) { data() }
          }
        }
      }
    }
    val rejected = TreeMap<String, String>(compareBy(::className))
    val dex = dex(classes, rejected, api.toInt(), File(androidJar))
    if (kind == "tests" && dex.isEmpty()) {
      val refused = rejected.entries.joinToString("\n") { (entry, why) -> "${className(entry)}: $why" }
      error("no test class could be dexed: " + if (rejected.isEmpty()) "the module has none" else "D8 refused\n$refused")
    }
    ZipOutputStream(File(out).outputStream().buffered()).use { zip ->
      // First, so where each one starts follows from the ones before it.
      var at = 0
      dex.values.forEachIndexed { i, data -> at = zip.storeAligned(if (i == 0) "classes.dex" else "classes${i + 1}.dex", data, at) }
      zip.store(REJECTED, rejectedJson(rejected, kind == "tests").toByteArray())
      resources.forEach { (name, data) -> zip.store(name, data) }
    }
  }

  /** The dex files of [classes] by index; those D8 refuses move to [rejected], a pass at a time. */
  private fun dex(classes: MutableMap<String, ByteArray>, rejected: MutableMap<String, String>, api: Int, androidJar: File): Map<Int, ByteArray> {
    val names = DexNames(api)
    classes.replaceAll { _, data -> names.rewrite(data) }
    while (classes.isNotEmpty()) {
      val dex = TreeMap<Int, ByteArray>()
      val errors = mutableListOf<Diagnostic>()
      val diagnostics =
        object : DiagnosticsHandler {
          override fun error(error: Diagnostic) {
            synchronized(errors) { errors += error }
          }

          // A library's optional dependency that isn't there, as Gradle's tests run without it.
          override fun warning(warning: Diagnostic) {}

          override fun info(info: Diagnostic) {}
        }
      val consumer =
        object : DexIndexedConsumer {
          override fun accept(fileIndex: Int, data: ByteDataView, descriptors: Set<String>, handler: DiagnosticsHandler) {
            synchronized(dex) { dex[fileIndex] = data.copyByteData() }
          }

          override fun finished(handler: DiagnosticsHandler) {}
        }
      val command =
        D8Command.builder(diagnostics)
          .setMode(CompilationMode.RELEASE)
          .setMinApiLevel(api)
          .addLibraryFiles(androidJar.toPath())
          .addAssertionsConfiguration { it.setCompileTimeEnable().setScopeAll().build() }
          .setProgramConsumer(consumer)
      classes.forEach { (name, data) -> command.addClassProgramData(data, ClassOrigin(name)) }
      try {
        D8.run(command.build())
        if (errors.isEmpty()) return dex
      } catch (e: CompilationFailedException) {
        if (errors.isEmpty()) throw e
      }
      val refused = errors.mapNotNull { e -> (e.origin as? ClassOrigin)?.let { it.entry to e.diagnosticMessage } }
      if (refused.isEmpty()) error("D8 failed: " + errors.joinToString("\n") { "${it.origin}: ${it.diagnosticMessage}" })
      for ((entry, why) in refused) {
        classes.remove(entry)
        rejected.putIfAbsent(entry, reason(names.original(why)))
      }
    }
    return emptyMap()
  }

  /** What D8 said, without its exception's name and stack. */
  private fun reason(message: String) =
    message.lineSequence().map(String::trim).takeWhile { !it.startsWith("at ") }.joinToString(" ")
      .replace(Regex("^com\\.android\\.tools\\.r8\\.\\S+: "), "")
      .take(500)

  private fun isClass(name: String) =
    name.endsWith(".class") && !name.startsWith("META-INF/") && name.substringAfterLast('/') !in setOf("module-info.class", "package-info.class")

  /** What a jar holds for its class files alone: signatures, manifests, other releases' classes. */
  private fun isLeftOut(name: String) =
    name.substringAfterLast('.') in setOf("class", "dex", "SF", "RSA", "DSA") ||
      listOf("META-INF/MANIFEST", "META-INF/versions/", "META-INF/simee/").any(name::startsWith)

  private fun className(entry: String) = entry.removeSuffix(".class").replace('/', '.')

  private fun rejectedJson(rejected: Map<String, String>, test: Boolean) =
    rejected.entries.joinToString(",", "[", "]") { (entry, why) ->
      """{"class":${quote(className(entry))},"reason":${quote(why)},"test":$test}"""
    }

  private fun quote(s: String) = buildString {
    append('"')
    for (c in s) if (c == '"' || c == '\\' || c < ' ') append("\\u%04x".format(c.code)) else append(c)
    append('"')
  }

  /**
   * [store]s [data] of an entry that starts [at] bytes into the zip on a multiple of 4, the only place ART maps a dex
   * from, and answers where the next entry starts.
   */
  private fun ZipOutputStream.storeAligned(name: String, data: ByteArray, at: Int): Int {
    val header = 30 + name.length
    // An extra field is 4 bytes and what it holds. This one is zipalign's.
    val padding = (4 - (at + header) % 4) % 4
    val extra = if (padding == 0) ByteArray(0) else byteArrayOf(0x35, 0xD9.toByte(), padding.toByte(), 0) + ByteArray(padding)
    store(name, data, extra)
    return at + header + extra.size + data.size
  }

  /** Stored, so ART maps the dex from the file, and with no time of day, so equal inputs make equal jars. */
  private fun ZipOutputStream.store(name: String, data: ByteArray, extra: ByteArray = ByteArray(0)) {
    val entry = ZipEntry(name)
    if (extra.isNotEmpty()) entry.extra = extra
    entry.method = ZipEntry.STORED
    entry.size = data.size.toLong()
    entry.crc = CRC32().apply { update(data) }.value
    // From a month after a zip's first, for which Java would add a field of its own.
    entry.timeLocal = LocalDateTime.of(1980, 2, 1, 0, 0)
    putNextEntry(entry)
    write(data)
    closeEntry()
  }
}
