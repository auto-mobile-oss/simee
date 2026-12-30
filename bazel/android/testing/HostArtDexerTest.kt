package dev.simee.bazel.testing

import java.io.File
import java.nio.file.Files
import java.util.zip.ZipEntry
import java.util.zip.ZipFile
import java.util.zip.ZipOutputStream

/** [HostArtDexer] over small jars: what it keeps, what it leaves out and what it says of it; and [DexNames]. */
object HostArtDexerTest {
  class Plain

  /** In a class file of a version no D8 reads yet. */
  class Refused

  enum class Kind { `one, two` }

  annotation class Of(val kind: Kind, val text: String)

  interface Box<T> {
    fun get(): T
  }

  class Odd {
    val `it's`: String = "a, b"

    @Of(Kind.`one, two`, "a, b")
    fun `a, b`(): Any = object : Box<Map<Kind, `Named(so)`>> {
      override fun get() = mapOf(Kind.`one, two` to `Named(so)`())
    }

    fun all(): List<Any> = listOf(`it's`, `a, b`(), Kind.valueOf("one, two"))
  }

  /** No space: the JVM's parser of generic signatures takes none in a class name. */
  class `Named(so)`

  @JvmStatic
  fun main(args: Array<String>) {
    val dir = Files.createTempDirectory("dexer test").toFile()
    val services = "META-INF/services/x.Y"
    val one = jar(File(dir, "one.jar"), classes(Plain::class.java, Odd::class.java) + newer(Refused::class.java) + mapOf(services to "a.A", "r.txt" to "first", "META-INF/MANIFEST.MF" to "x").bytes())
    // Its Plain is no class at all: a class loader never gets to it, and neither may D8.
    val two = jar(File(dir, "two.jar"), mapOf(entry(Plain::class.java) to "not a class", services to "b.B", "r.txt" to "second").bytes())
    val androidJar = System.getProperty("simee.android.jar") ?: error("simee.android.jar is not set")

    val made = make("tests", androidJar, File(dir, "out.jar"), one, two)
    val dex = made.getValue("classes.dex").toString(Charsets.ISO_8859_1)
    check("HostArtDexerTest\$Plain;" in dex && "HostArtDexerTest\$Odd;" in dex && "HostArtDexerTest\$Refused;" !in dex) { "the classes in the dex" }
    check("a\uF02C b".toByteArray().toString(Charsets.ISO_8859_1) in dex) { "the name in the dex" }
    equal(made.keys, setOf("classes.dex", "META-INF/simee/rejected.json", services, "r.txt"))
    equal(made.getValue("r.txt").decodeToString(), "first")
    equal(made.getValue(services).decodeToString().lines(), listOf("a.A", "b.B"))
    equal(dexStart(File(dir, "out.jar")) % 4, 0)
    val rejected = made.getValue("META-INF/simee/rejected.json").decodeToString()
    val name = Refused::class.java.name
    val said = Regex("""\[\{"class":"(.*?)","reason":"(.*)","test":true}]""").matchEntire(rejected)?.groupValues.orEmpty()
    check(said.getOrNull(1) == name && "version" in said[2]) { rejected }
    check(File(dir, "out.jar").readBytes().contentEquals(File(dir, "again.jar").also { make("tests", androidJar, it, one, two) }.readBytes())) { "equal inputs make equal jars" }

    // A module's tests that all went is an error, with why; code they need may be no classes at all.
    val odd = jar(File(dir, "odd.jar"), newer(Refused::class.java))
    val why = runCatching { make("tests", androidJar, File(dir, "none.jar"), odd) }.exceptionOrNull()?.message.orEmpty()
    check("no test class could be dexed" in why && "$name: ${said[2]}" in why) { why }
    equal(make("needs", androidJar, File(dir, "empty.jar")).keys, setOf("META-INF/simee/rejected.json"))
    dir.deleteRecursively()
    names()
  }

  /** The JVM takes the changed names too, so the classes run here as they do on host ART. */
  private fun names() {
    val names = DexNames(35)
    val inner = Odd().`a, b`().javaClass
    val before = classes(HostArtDexerTest::class.java, Odd::class.java, inner, Kind::class.java, Of::class.java, `Named(so)`::class.java, Box::class.java)
    val after = before.entries.associate { (entry, data) -> names.name(entry).removeSuffix(".class").replace('/', '.') to names.rewrite(data) }
    val loader =
      object : ClassLoader(null) {
        override fun findClass(name: String): Class<*> {
          val data = after[name] ?: return HostArtDexerTest::class.java.classLoader.loadClass(name)
          return defineClass(name, data, 0, data.size)
        }
      }
    val odd = loader.loadClass(Odd::class.java.name)
    val method = odd.getMethod("a\uF02C b")
    val (text, box, kind) = odd.getMethod("all").invoke(odd.getConstructor().newInstance()) as List<*>
    equal(text, "a, b")
    equal(kind.toString(), "one, two")
    // Not its enum constant: ART finds one by its field, the JVM by Enum.name(), which is a string and stays.
    val of = method.annotations.single { it.annotationClass.java.name == Of::class.java.name }
    equal(of.javaClass.getMethod("text").invoke(of), "a, b")
    equal(box!!.javaClass.name, names.name(inner.name))
    check(names.name(`Named(so)`::class.java.name) in box.javaClass.genericInterfaces.single().typeName) { "the generic signature" }
    equal(box.javaClass.enclosingMethod, method)
    equal(names.name(`Named(so)`::class.java.simpleName), "Named\uF028so\uF029")

    for (c in listOf("a, b", "it's (x) #1", "\uD83D\uDC69\u200D\uD83D\uDCBB", "\uFEFF<>")) {
      check(names.name(c).none { it in "\u200D\uFEFF" || it in ",'()#<>" }) { c }
      equal(names.original(names.name(c)), c)
    }
    equal(names.name("a b-c$1é"), "a b-c$1é")
    equal(DexNames(29).name("a b"), "a\uF020b")
    equal(names.name("<init>"), "<init>")
    for (data in listOf(classes(Plain::class.java).values.single(), newer(Plain::class.java).values.single(), "no class".toByteArray())) {
      check(names.rewrite(data) === data) { "a class with nothing to change is passed on as it is" }
    }
  }

  /** The class files of [of], said to be of version 99. */
  private fun newer(vararg of: Class<*>) = classes(*of).mapValues { (_, data) -> data.also { it[7] = 99 } }

  private fun make(kind: String, androidJar: String, out: File, vararg jars: File): Map<String, ByteArray> {
    HostArtDexer.make(listOf(kind, "35", androidJar, out.path) + jars.map { it.path })
    return ZipFile(out).use { zip -> zip.entries().asSequence().associate { it.name to zip.getInputStream(it).readBytes() } }
  }

  /** Where the data of a jar's first entry, its dex, starts. */
  private fun dexStart(jar: File) = jar.readBytes().let { b -> 30 + (b[26] + b[27] * 256) + (b[28] + b[29] * 256) }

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
