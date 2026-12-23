package dev.simee.bazel.testing

import java.io.FileOutputStream
import java.io.OutputStream
import java.net.URL
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.Paths
import java.util.Collections
import java.util.Enumeration
import java.util.concurrent.ConcurrentHashMap
import kotlin.system.exitProcess
import org.junit.platform.engine.FilterResult
import org.junit.platform.engine.TestExecutionResult
import org.junit.platform.engine.discovery.DiscoverySelectors.selectClass
import org.junit.platform.engine.support.descriptor.ClassSource
import org.junit.platform.engine.support.descriptor.MethodSource
import org.junit.platform.launcher.PostDiscoveryFilter
import org.junit.platform.launcher.TestExecutionListener
import org.junit.platform.launcher.TestIdentifier
import org.junit.platform.launcher.TestPlan
import org.junit.platform.launcher.core.LauncherDiscoveryRequestBuilder
import org.junit.platform.launcher.core.LauncherFactory

/**
 * Runs one module's unit tests in one JVM, the way Gradle's test task does, on the JUnit Platform:
 * JUnit 3 and 4 through the vintage engine, Robolectric included, and Jupiter. in_module_dir.sh starts
 * it in the module's directory, for JVM and Android modules alike.
 *
 * The candidates are the top-level classes of the module's test jar, listed in the file the system
 * property `simee.test.classes` names (a runfiles path, written by //bazel/android:defs.bzl). A class
 * with no tests is skipped; one that doesn't load is an error. Shard i of n runs the classes at
 * positions i, i + n, ... of the sorted list, so each shard keeps one JVM, and one Robolectric sandbox
 * per SDK, for its classes. `--test_filter` is a regular expression found in `package.Class#method`.
 *
 * Results go to Bazel's JUnit XML file, and as they happen to `simee-results.jsonl` in the test's
 * undeclared outputs: the records `simee host-test` reads (crates/sim-core/src/host_test.rs), the ones
 * its host ART runner writes (crates/emu-hostart/runner/SimeeRunner.java). They say which test was
 * running when a timeout, a crash or a System.exit ended the JVM, and which classes never ran.
 */
object ModuleTestRunner {
  @JvmStatic
  fun main(args: Array<String>) {
    // Bazel fails a test that ends while this file is there, whatever its exit code: System.exit(0).
    val premature = env("TEST_PREMATURE_EXIT_FILE")?.let(Paths::get)
    premature?.let { Files.write(it, ByteArray(0)) }
    env("TEST_SHARD_STATUS_FILE")?.let { Files.write(Paths.get(it), ByteArray(0)) }
    resourcesFromDirectoryFirst()

    val filter = env("TESTBRIDGE_TEST_ONLY")?.let(::NameFilter)
    val total = env("TEST_TOTAL_SHARDS")?.toInt() ?: 1
    val index = env("TEST_SHARD_INDEX")?.toInt() ?: 0
    val listed = System.getProperty("simee.test.classes") ?: error("simee.test.classes is not set")
    val names =
      Files.readAllLines(runfile(listed))
        .map(String::trim)
        .filter { it.isNotEmpty() && filter?.mayMatch(it) != false }
        .sorted()
        .filterIndexed { i, _ -> i % total == index }
    println("shard ${index + 1} of $total: ${names.size} candidate classes")

    val report = Report()
    // A timeout's SIGTERM or a test's System.exit: Bazel's report says what ran until then.
    Runtime.getRuntime().addShutdownHook(Thread { report.writeXml() })
    names.forEach { report.event("selected", it) }
    val classes = names.mapNotNull { name ->
      runCatching { Class.forName(name, false, javaClass.classLoader) }
        .onFailure { report.classError(name, it) }
        .getOrNull()
    }
    discover(classes, filter, report)?.execute() ?: report.event("announced")
    report.done()
    premature?.let(Files::deleteIfExists)
    // A thread a test left running would keep the JVM alive.
    exitProcess(if (report.failed) 1 else 0)
  }

  /** All the classes at once; when one an engine can't read fails that, those it can, and an error for each other. */
  private fun discover(classes: List<Class<*>>, filter: NameFilter?, report: Report): Run? {
    if (classes.isEmpty()) return null
    return runCatching { Run(classes, filter, report) }.getOrElse {
      val readable = classes.filter { c ->
        runCatching { Run(listOf(c), filter, report) }.onFailure { report.classError(c.name, it) }.isSuccess
      }
      if (readable.isEmpty()) null else Run(readable, filter, report)
    }
  }

  private fun env(name: String): String? = System.getenv(name)?.takeIf { it.isNotEmpty() }

  private fun runfile(rlocation: String): Path =
    listOf("RUNFILES_DIR", "TEST_SRCDIR", "JAVA_RUNFILES")
      .mapNotNull { env(it)?.let { dir -> Paths.get(dir, rlocation) } }
      .firstOrNull(Files::exists) ?: Paths.get(rlocation)

  /**
   * Gradle puts `src/test/resources` on the test classpath as a directory, and some tests turn a
   * resource's URL into a File: the context class loader finds one there before the test jar's copy.
   */
  private fun resourcesFromDirectoryFirst() {
    val dir = Paths.get("src/test/resources").toAbsolutePath()
    if (!Files.isDirectory(dir)) return
    val thread = Thread.currentThread()
    thread.contextClassLoader =
      object : ClassLoader(thread.contextClassLoader) {
        private fun local(name: String): URL? =
          dir.resolve(name).normalize().takeIf { it.startsWith(dir) && Files.exists(it) }?.toUri()?.toURL()

        override fun getResource(name: String): URL? = local(name) ?: super.getResource(name)

        override fun getResources(name: String): Enumeration<URL> =
          Collections.enumeration(listOfNotNull(local(name)) + Collections.list(super.getResources(name)))
      }
  }
}

/** `--test_filter`: a regular expression found in `package.Class#method`. */
private class NameFilter(pattern: String) {
  private val whole = Regex(pattern)

  /** What `Class#method` says of the class alone, so the others aren't loaded; not known of an alternation. */
  private val classPart = if ('#' in pattern && '|' !in pattern) Regex(pattern.substringBefore('#')) else null

  fun mayMatch(topLevelClass: String) = classPart == null || classPart.containsMatchIn(topLevelClass)

  fun matches(className: String, method: String) = whole.containsMatchIn("$className#$method")
}

/** The classes' tests as the engines find them: discovered first, so what will run is known before it does. */
private class Run(classes: List<Class<*>>, filter: NameFilter?, private val report: Report) :
  TestExecutionListener {
  private val launcher = LauncherFactory.create()
  private val plan: TestPlan
  private val begun = ConcurrentHashMap<String, Long>()

  init {
    val request = LauncherDiscoveryRequestBuilder.request().selectors(classes.map { selectClass(it) })
    if (filter != null) {
      request.filters(
        PostDiscoveryFilter { d ->
          val source = d.source.orElse(null) as? MethodSource
          FilterResult.includedIf(source == null || filter.matches(source.className, source.methodName))
        }
      )
    }
    plan = launcher.discover(request.build())
  }

  fun execute() {
    plan.roots.flatMap(plan::getChildren).mapNotNull(::topClass).distinct().forEach { report.event("class", it) }
    report.event("announced")
    launcher.execute(plan, this)
  }

  /** The class a container right under an engine stands for. */
  private fun topClass(id: TestIdentifier): String? {
    val parent = plan.getParent(id).orElse(null)
    if (parent == null || parent.parentId.isPresent) return null
    return (id.source.orElse(null) as? ClassSource)?.className
  }

  /** A dynamic test may have no source of its own: its class is its nearest parent's. */
  private fun classOf(id: TestIdentifier): String =
    generateSequence(id) { plan.getParent(it).orElse(null) }
      .firstNotNullOfOrNull {
        when (val s = it.source.orElse(null)) {
          is MethodSource -> s.className
          is ClassSource -> s.className
          else -> null
        }
      } ?: "<unknown>"

  /** A test's display name, as Gradle's reports name it (`adds()`, `[1] 2`). */
  private fun nameOf(id: TestIdentifier) =
    if (id.isTest || id.source.orElse(null) !is ClassSource) id.displayName else WHOLE_CLASS

  override fun executionSkipped(id: TestIdentifier, reason: String) {
    // A skipped container (a @Disabled class or template) says nothing about the tests in it.
    val children = plan.getChildren(id)
    if (id.isTest || children.isEmpty()) {
      report.started(classOf(id), nameOf(id))
      report.finished(classOf(id), nameOf(id), "ignored", 0, reason)
    } else {
      children.forEach { executionSkipped(it, reason) }
    }
    over(id)
  }

  override fun executionStarted(id: TestIdentifier) {
    if (!id.isTest) return
    begun[id.uniqueId] = System.nanoTime()
    report.started(classOf(id), nameOf(id))
  }

  override fun executionFinished(id: TestIdentifier, result: TestExecutionResult) {
    // A container that didn't succeed (a @BeforeAll, a class that doesn't initialize) has no test
    // of its own to carry that: it is recorded as one.
    if (id.isTest || result.status != TestExecutionResult.Status.SUCCESSFUL) {
      if (!id.isTest) report.started(classOf(id), nameOf(id))
      val ms = begun.remove(id.uniqueId)?.let { (System.nanoTime() - it) / 1_000_000 } ?: 0
      val thrown = result.throwable.orElse(null)
      val status =
        when (result.status) {
          TestExecutionResult.Status.SUCCESSFUL -> "ok"
          TestExecutionResult.Status.ABORTED -> "assumption_failure"
          else -> if (thrown is AssertionError) "failure" else "error"
        }
      report.finished(classOf(id), nameOf(id), status, ms, thrown?.stackTraceToString())
    }
    over(id)
  }

  private fun over(id: TestIdentifier) {
    topClass(id)?.let { report.event("class_done", it) }
  }
}

private const val WHOLE_CLASS = "<class>"
private const val STACK_MAX = 8192

/** The records, each flushed as it is written, and Bazel's JUnit XML from the same results. */
private class Report {
  private class Result(val cls: String, val test: String, val status: String, val ms: Long, val detail: String?)

  private val out: OutputStream =
    System.getenv("TEST_UNDECLARED_OUTPUTS_DIR")?.takeIf { it.isNotEmpty() }?.let {
      FileOutputStream(Paths.get(it, "simee-results.jsonl").toFile())
    } ?: OutputStream.nullOutputStream()
  private val results = ArrayList<Result>()
  private val running = LinkedHashSet<Pair<String, String>>()
  private var xmlWritten = false

  val failed
    @Synchronized get() = results.any { it.status == "failure" || it.status == "error" }

  @Synchronized
  private fun write(vararg fields: Pair<String, Any?>) {
    val line = fields.filter { it.second != null }.joinToString(",", "{", "}\n") { (k, v) -> "\"$k\":${if (v is Number) v else quote("$v")}" }
    out.write(line.toByteArray())
    out.flush()
  }

  /** `announced`, or a record about a class. */
  fun event(event: String, name: String? = null) = write("event" to event, "name" to name)

  @Synchronized
  fun started(cls: String, test: String) {
    running += cls to test
    write("event" to "started", "class" to cls, "test" to test)
  }

  @Synchronized
  fun finished(cls: String, test: String, status: String, ms: Long, detail: String?) {
    running -= cls to test
    val stack = detail?.take(STACK_MAX)
    results += Result(cls, test, status, ms, stack)
    write("event" to "finished", "class" to cls, "test" to test, "status" to status, "ms" to ms, "stack" to stack)
    if (status == "failure" || status == "error") println("$status $cls#$test\n$stack")
  }

  /** A class none of whose tests ran, and why. */
  fun classError(cls: String, why: Throwable) {
    started(cls, WHOLE_CLASS)
    finished(cls, WHOLE_CLASS, "error", 0, why.stackTraceToString())
  }

  @Synchronized
  fun done() {
    write("event" to "done")
    val counts = results.groupingBy { it.status }.eachCount().entries.joinToString { "${it.value} ${it.key}" }
    println("${results.size} tests: $counts")
    writeXml()
  }

  @Synchronized
  fun writeXml() {
    if (xmlWritten) return
    xmlWritten = true
    val file = System.getenv("XML_OUTPUT_FILE") ?: return
    val all = results + running.map { (c, t) -> Result(c, t, "error", 0, "the JVM ended while this test ran") }
    val xml = StringBuilder("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites>\n")
    for ((cls, tests) in all.groupBy { it.cls }) {
      val count = tests.groupingBy { it.status }.eachCount()
      val skipped = (count["ignored"] ?: 0) + (count["assumption_failure"] ?: 0)
      xml.append(
        "<testsuite name=\"${esc(cls)}\" tests=\"${tests.size}\" failures=\"${count["failure"] ?: 0}\" " +
          "errors=\"${count["error"] ?: 0}\" skipped=\"$skipped\" time=\"${tests.sumOf { it.ms } / 1e3}\">\n"
      )
      for (t in tests) {
        xml.append("  <testcase classname=\"${esc(cls)}\" name=\"${esc(t.test)}\" time=\"${t.ms / 1e3}\"")
        val message = esc(t.detail?.lineSequence()?.firstOrNull().orEmpty())
        when (t.status) {
          "ok" -> xml.append("/>\n")
          "failure", "error" -> xml.append("><${t.status} message=\"$message\">${esc(t.detail.orEmpty())}</${t.status}></testcase>\n")
          else -> xml.append("><skipped message=\"$message\"/></testcase>\n")
        }
      }
      xml.append("</testsuite>\n")
    }
    xml.append("</testsuites>\n")
    Files.writeString(Paths.get(file), xml)
  }

  private fun quote(s: String): String = buildString {
    append('"')
    for (c in s) {
      when {
        c == '"' || c == '\\' -> append('\\').append(c)
        c == '\n' -> append("\\n")
        c < ' ' -> append("\\u%04x".format(c.code))
        else -> append(c)
      }
    }
    append('"')
  }

  /** XML 1.0 text: the characters it has no way to write become spaces. */
  private fun esc(s: String): String = buildString {
    for (c in s) {
      when {
        c == '<' -> append("&lt;")
        c == '>' -> append("&gt;")
        c == '&' -> append("&amp;")
        c == '"' -> append("&quot;")
        c < ' ' && c != '\n' && c != '\t' && c != '\r' || c == '\uFFFE' || c == '\uFFFF' -> append(' ')
        else -> append(c)
      }
    }
  }
}
