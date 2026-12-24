package dev.simee.bazel.testing

import java.io.File
import java.nio.file.Files
import java.util.zip.ZipEntry
import java.util.zip.ZipFile
import java.util.zip.ZipOutputStream

/** [HostArtDexer] over small jars: what it keeps, what it leaves out and what it says of it. */
object HostArtDexerTest {
  class Plain

  class Odd {
    fun `a, b`() {}
  }

  @JvmStatic
  fun main(args: Array<String>) {
    val dir = Files.createTempDirectory("dexer test").toFile()
    val services = "META-INF/services/x.Y"
    val one = jar(File(dir, "one.jar"), classes(Plain::class.java, Odd::class.java) + mapOf(services to "a.A", "r.txt" to "first", "META-INF/MANIFEST.MF" to "x").bytes())
    // Its Plain is no class at all: a class loader never gets to it, and neither may D8.
    val two = jar(File(dir, "two.jar"), mapOf(entry(Plain::class.java) to "not a class", services to "b.B", "r.txt" to "second").bytes())
    val androidJar = System.getProperty("simee.android.jar") ?: error("simee.android.jar is not set")

    val made = make("tests", androidJar, File(dir, "out.jar"), one, two)
    val dex = made.getValue("classes.dex").toString(Charsets.ISO_8859_1)
    check("HostArtDexerTest\$Plain;" in dex && "HostArtDexerTest\$Odd;" !in dex) { "the classes in the dex" }
    equal(made.keys, setOf("classes.dex", "META-INF/simee/rejected.json", services, "r.txt"))
    equal(made.getValue("r.txt").decodeToString(), "first")
    equal(made.getValue(services).decodeToString().lines(), listOf("a.A", "b.B"))
    val rejected = made.getValue("META-INF/simee/rejected.json").decodeToString()
    val name = Odd::class.java.name
    equal(rejected, """[{"class":"$name","reason":"Method name 'a, b' in class '$name' cannot be represented in dex format.","test":true}]""")
    check(File(dir, "out.jar").readBytes().contentEquals(File(dir, "again.jar").also { make("tests", androidJar, it, one, two) }.readBytes())) { "equal inputs make equal jars" }

    // A module's tests that all went is an error, with why; code they need may be no classes at all.
    val odd = jar(File(dir, "odd.jar"), classes(Odd::class.java))
    val why = runCatching { make("tests", androidJar, File(dir, "none.jar"), odd) }.exceptionOrNull()?.message.orEmpty()
    check("no test class could be dexed" in why && "$name: Method name 'a, b'" in why) { why }
    equal(make("needs", androidJar, File(dir, "empty.jar")).keys, setOf("META-INF/simee/rejected.json"))
    dir.deleteRecursively()
  }

  private fun make(kind: String, androidJar: String, out: File, vararg jars: File): Map<String, ByteArray> {
    HostArtDexer.make(listOf(kind, "35", androidJar, out.path) + jars.map { it.path })
    return ZipFile(out).use { zip -> zip.entries().asSequence().associate { it.name to zip.getInputStream(it).readBytes() } }
  }

  private fun entry(c: Class<*>) = c.name.replace('.', '/') + ".class"

  private fun classes(vararg of: Class<*>) = of.associate { entry(it) to it.classLoader.getResourceAsStream(entry(it))!!.readBytes() }

  private fun Map<String, String>.bytes() = mapValues { it.value.toByteArray() }

  private fun jar(file: File, entries: Map<String, ByteArray>): File {
    ZipOutputStream(file.outputStream()).use { zip ->
      entries.forEach { (name, data) ->
        zip.putNextEntry(ZipEntry(name))
        zip.write(data)
      }
    }
    return file
  }

  private fun <T> equal(got: T, want: T) = check(got == want) { "got $got, not $want" }
}
