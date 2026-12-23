package dev.simee.bazel.testing

import java.nio.file.Files
import java.nio.file.Path
import java.util.concurrent.TimeUnit
import javax.xml.parsers.DocumentBuilderFactory
import kotlin.system.exitProcess

/**
 * The runner's own test: it runs ModuleTestRunner over RunnerFixtures.kt in JVMs of its own, with the
 * environment Bazel gives a test, and reads the exit code, the records and the XML. A plain program,
 * since what runs the other tests is what is tested here.
 */
object ModuleTestRunnerTest {
  private const val PKG = "dev.simee.bazel.testing.fixture"
  private val failures = ArrayList<String>()

  /** The fixtures' classes as the module macro lists a module's. */
  private val listed =
    Files.readAllLines(Path.of(System.getenv("TEST_SRCDIR"), System.getProperty("simee.fixture.classes")))
      .filter { it.startsWith("$PKG.") }
      .map { it.removePrefix("$PKG.") }

  private class Ran(val exit: Int, val premature: Boolean, val records: List<String>, val xml: String, val out: String) {
    val done = records.lastOrNull() == """{"event":"done"}"""

    /** `status test` of each finished record. */
    val finished = records.mapNotNull { FINISHED.find(it) }.map { "${it.groupValues[2]} ${it.groupValues[1]}" }.toSet()

    override fun toString() = "exit $exit, premature $premature\n${records.joinToString("\n") { it.take(300) }}\n${xml.take(600)}\n${out.take(1500)}"
  }

  private val FINISHED = Regex(""""event":"finished","class":"[^"]*","test":"([^"]*)","status":"([^"]*)"""")

  private fun run(classes: List<String>, filter: String? = null, shards: Int = 1): Ran {
    val dir = Files.createTempDirectory("runner")
    val list = Files.write(dir.resolve("classes.txt"), classes.map { "$PKG.$it" })
    val java = Path.of(System.getProperty("java.home"), "bin", "java").toString()
    val command = listOf(java, "-XX:TieredStopAtLevel=1", "-Dsimee.test.classes=$list", "-cp", System.getProperty("java.class.path"), "dev.simee.bazel.testing.ModuleTestRunner")
    val builder = ProcessBuilder(command).redirectErrorStream(true).redirectOutput(dir.resolve("out").toFile())
    val env = builder.environment()
    env.keys.removeAll { it.startsWith("TEST_") || it == "TESTBRIDGE_TEST_ONLY" }
    env["TEST_PREMATURE_EXIT_FILE"] = "$dir/premature"
    env["TEST_UNDECLARED_OUTPUTS_DIR"] = "$dir"
    env["XML_OUTPUT_FILE"] = "$dir/test.xml"
    filter?.let { env["TESTBRIDGE_TEST_ONLY"] = it }
    if (shards > 1) {
      env["TEST_TOTAL_SHARDS"] = "$shards"
      env["TEST_SHARD_INDEX"] = "${shards - 1}"
    }
    val process = builder.start()
    if (!process.waitFor(60, TimeUnit.SECONDS)) process.destroyForcibly().waitFor()
    fun read(name: String) = dir.resolve(name).takeIf(Files::exists)?.let { Files.readString(it) }.orEmpty()
    return Ran(process.exitValue(), Files.exists(dir.resolve("premature")), read("simee-results.jsonl").lines().filter { it.isNotEmpty() }, read("test.xml"), read("out"))
  }

  private fun check(case: String, ran: Ran, vararg expected: Pair<String, Boolean>) {
    // Whatever happened, Bazel can read the report.
    val xml = runCatching { DocumentBuilderFactory.newInstance().newDocumentBuilder().parse(ran.xml.byteInputStream()) }.isSuccess
    val wrong = (expected.toList() + ("its XML parses" to xml)).filterNot { it.second }.map { it.first }
    println("${if (wrong.isEmpty()) "ok" else "FAILED"} $case")
    if (wrong.isNotEmpty()) failures += "$case: not so: $wrong\n$ran"
  }

  private fun passed(ran: Ran, vararg tests: String) =
    arrayOf("green" to (ran.exit == 0 && ran.done && !ran.premature), "ran ${tests.toList()}" to (ran.finished == tests.map { "ok $it" }.toSet()))

  @JvmStatic
  fun main(args: Array<String>) {
    run(listOf("MixedTest")).let {
      check("a failing and an ignored test", it, "red" to (it.exit == 1 && it.done), "each has its status" to (it.finished == setOf("ok passes", "failure fails", "ignored ignored")))
    }
    run(listOf("ExitTest")).let {
      check("System.exit(0)", it, "Bazel sees it" to it.premature, "no done" to !it.done, "the XML names the test" to ("the JVM ended while this test ran" in it.xml))
    }
    run(listOf("SurrogateTest")).let {
      check(
        "half a surrogate pair",
        it,
        "red, to the end" to (it.exit == 1 && it.done),
        "names kept" to it.finished.containsAll(listOf("ok half \uFFFD name", "ok whole \uD83D\uDE00 name", "failure halfInTheMessage", "error cutInAPair")),
        "no pair split" to ("x\uFFFD" !in it.xml && "x\uFFFD" !in it.records.joinToString()),
      )
    }

    val nested = listed.filter { c -> listOf("EnclosingTest", "NoTests", "OuterTest").any(c::startsWith) }
    // The regular expression `simee host-test --filter` makes of `...OuterTest$InnerTest`.
    run(nested, """^dev\.simee\.bazel\.testing\.fixture\.OuterTest\${'$'}InnerTest(\$.*)?#""").let {
      check("a filter that names a nested class", it, *passed(it, "deep()"), "loads no other class" to it.records.none { r -> "selected" in r && "Enclosing" in r })
    }
    run(nested, "PartTest#part").let { check("a nested JUnit 4 class", it, *passed(it, "part")) }
    run(nested, "(OuterTest#top)").let { check("a filter with # in a group", it, *passed(it, "top()")) }

    run(emptyList()).let { check("no class at all", it, "red" to (it.exit == 1), "says so" to ("names no test class" in it.xml)) }
    run(emptyList(), shards = 2).let { check("no class at all, in a shard", it, "red" to (it.exit == 1)) }
    run(listOf("NoTests")).let { check("no test in the classes", it, "red" to (it.exit == 1), "says so" to ("hold no test" in it.xml)) }
    run(listOf("NoTests"), shards = 2).let { check("a shard with no test", it, *passed(it)) }
    run(nested, "Nowhere#x").let { check("a filter that matches nothing", it, *passed(it), "says so" to ("NO TESTS RAN" in it.out)) }

    failures.forEach { println("\n$it") }
    exitProcess(if (failures.isEmpty()) 0 else 1)
  }
}
