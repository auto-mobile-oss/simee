package dev.jasonpearson.automobile.junit

import java.io.File
import java.net.URLClassLoader
import java.nio.file.Files
import java.util.jar.JarEntry
import java.util.jar.JarOutputStream
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class SimeePlanBackendTest {
  @get:Rule val tmp = TemporaryFolder()

  private var clock = 0L

  /** Answers each method with its next canned reply (the last one again), and keeps the calls. */
  private inner class FakeSimee(vararg replies: Pair<String, Any>) : SimeeApi {
    val calls = mutableListOf<Pair<String, JsonObject>>()
    private val queues =
      replies.groupBy({ it.first }, { it.second }).mapValues { ArrayDeque(it.value) }

    override fun call(method: String, params: JsonObject, timeoutMs: Long): JsonElement {
      calls += method to params
      val queue = queues[method] ?: throw SimeeApiException("no such method $method")
      return when (val reply = if (queue.size > 1) queue.removeFirst() else queue.first()) {
        is RuntimeException -> {
          if (reply is SimeeTimeoutException) clock += timeoutMs
          throw reply
        }
        else -> Json.parseToJsonElement(reply as String)
      }
    }

    fun params(method: String) = calls.filter { it.first == method }.map { it.second }

    fun methods() = calls.map { it.first }
  }

  private val opened = """{"session": "s1", "device": "pixel", "owner": "session:s1"}"""
  private val passed = """{"status": "passed", "steps": [{"index": 0, "tool": "observe", "status": "passed"}]}"""

  private fun backend(api: SimeeApi, serial: String? = null) =
    SimeePlanBackend(
      api,
      env = { if (it == "ANDROID_SERIAL") serial else null },
      nowMs = { clock },
      sleep = { clock += it },
    )

  private val plan = PlanSource("name: p\nsteps:\n  - tool: observe\n", null)

  private fun String.json() = Json.parseToJsonElement(this)

  @Test
  fun `a plan runs in a session of its own that is closed after it`() {
    val api = FakeSimee("session_open" to opened, "plan_run" to passed, "session_close" to "{}")
    val result =
      backend(api)
        .execute(
          plan,
          mapOf("n" to 3, "who" to "me"),
          AutoMobilePlanExecutionOptions(apps = listOf("/apps/a.apk")),
        )
    assertTrue(result.errorMessage, result.success)
    assertEquals(listOf("session_open", "plan_run", "session_close"), api.methods())
    val open = api.params("session_open").single()
    assertEquals("""{"platform":"android","apps":["/apps/a.apk"]}""".json(), open["requirements"])
    assertEquals(JsonPrimitive(600L), open["timeout_s"])
    assertEquals("heartbeats keep the session, not a time", setOf("requirements", "timeout_s"), open.keys)
    val run = api.params("plan_run").single()
    assertEquals(JsonPrimitive("pixel"), run["device"])
    assertEquals(JsonPrimitive("session:s1"), run["owner"])
    assertEquals("""{"n": 3, "who": "me"}""".json(), run["params"])
    assertEquals(JsonPrimitive(plan.text), run["plan"])
    assertEquals("""{"session": "s1"}""".json(), api.params("session_close").single())
  }

  @Test
  fun `a named device is used as it is`() {
    for ((serial, device) in listOf("emulator-5554" to "auto", null to "emulator-5554")) {
      val api = FakeSimee("plan_run" to passed)
      val options = AutoMobilePlanExecutionOptions(device = device)
      assertTrue(backend(api, serial).execute(plan, emptyMap(), options).success)
      assertEquals(listOf("plan_run"), api.methods())
      assertEquals(JsonPrimitive("emulator-5554"), api.params("plan_run").single()["device"])
      assertNull(api.params("plan_run").single()["owner"])
    }
    val api = FakeSimee()
    val options = AutoMobilePlanExecutionOptions(device = "d", apps = listOf("com.example"))
    val refused = backend(api).execute(plan, emptyMap(), options)
    assertEquals(-1, refused.exitCode)
    assertTrue(refused.errorMessage, "don't name a device" in refused.errorMessage)
    assertTrue(api.calls.isEmpty())
  }

  @Test
  fun `the plan says what device its session needs`() {
    val text =
      """
      platform: ios
      requires:
        formFactor: tablet
        os: { minimum: "17" }
        hardware: { exact: iPad mini }
      """
        .trimIndent()
    val want =
      """{"platform": "ios", "form_factor": "tablet", "os": {"minimum": "17"}, "hardware": {"exact": "iPad mini"}}"""
    assertEquals(want.json(), SimeePlanBackend.requirements(text, emptyList()))
  }

  @Test
  fun `a failed plan fails with the step's error and closes its session`() {
    val failed =
      """{"status": "failed", "error": "step 2 `tapOn`: no element matches hunter2",
        "steps": [{"index": 0, "tool": "observe", "status": "passed"},
                  {"index": 1, "tool": "tapOn", "status": "failed", "error": "no hunter2"}]}"""
    val api = FakeSimee("session_open" to opened, "plan_run" to failed, "session_close" to "{}")
    val options =
      AutoMobilePlanExecutionOptions(maxRetries = 2, secretParameterKeys = setOf("password"))
    val result = backend(api).execute(plan, mapOf("password" to "hunter2"), options)
    assertFalse(result.success)
    assertEquals(1, result.exitCode)
    assertTrue(result.errorMessage, "step 2 `tapOn`" in result.errorMessage)
    assertFalse("a secret in ${result.output}", "hunter2" in result.output + result.errorMessage)
    assertNull(result.getErrorToolResult(0))
    assertFalse("hunter2" in checkNotNull(result.getErrorToolResult(1)).errorMessage)
    assertEquals(listOf("session_open", "plan_run", "session_close"), api.methods())
  }

  @Test
  fun `a plan skipped for its device is not a pass`() {
    val skipped = """{"status": "skipped", "error": "requires a tablet", "steps": []}"""
    val api = FakeSimee("plan_run" to skipped)
    val result = backend(api, "d").execute(plan, emptyMap(), AutoMobilePlanExecutionOptions())
    assertFalse(result.success)
    assertTrue(result.errorMessage, "requires a tablet" in result.errorMessage)
  }

  @Test
  fun `an interrupted run is retried as often as the options say`() {
    val interrupted = """{"status": "interrupted", "steps": []}"""
    val api = FakeSimee("plan_run" to interrupted, "plan_run" to passed)
    val options = AutoMobilePlanExecutionOptions(maxRetries = 1)
    assertTrue(backend(api, "d").execute(plan, emptyMap(), options).success)
    assertEquals("each run has a name of its own", 2, api.params("plan_run").map { it["run"] }.toSet().size)
    val once = FakeSimee("plan_run" to interrupted)
    assertFalse(backend(once, "d").execute(plan, emptyMap(), AutoMobilePlanExecutionOptions()).success)
    assertEquals(1, once.calls.size)
  }

  /** #5126: a container's test JVM gets the same pid each time, and simee keeps every record. */
  @Test
  fun `a run's name has a part no other process has`() {
    val api = FakeSimee("plan_run" to passed)
    backend(api, "d").execute(plan, emptyMap(), AutoMobilePlanExecutionOptions())
    val run = (api.params("plan_run").single()["run"] as JsonPrimitive).content
    val pid = ProcessHandle.current().pid()
    assertTrue(run, Regex("junit_${pid}_[0-9a-f]{8}_[0-9]+").matches(run))
  }

  /** #5127: a server that goes away mid-run is waited for, and the plan starts again on it. */
  @Test
  fun `a run whose server went away is retried once it is back`() {
    val gone = SimeeUnavailableException("the server closed the connection", sent = true)
    val refused = SimeeUnavailableException("connection refused")
    val interrupted = """{"status": "interrupted", "steps": []}"""
    fun server() =
      FakeSimee(
        "session_open" to opened,
        "plan_run" to gone,
        "plan_run" to passed,
        "plan_status" to refused,
        "plan_status" to refused,
        "plan_status" to interrupted,
        "session_close" to "{}",
      )
    val api = server()
    val options = AutoMobilePlanExecutionOptions(maxRetries = 1)
    val result = backend(api).execute(plan, emptyMap(), options)
    assertTrue(result.errorMessage, result.success)
    assertEquals(
      listOf("session_open", "plan_run", "plan_status", "plan_status", "plan_status", "plan_run", "session_close"),
      api.methods(),
    )
    val runs = api.params("plan_run").map { it["run"] }
    assertEquals(2, runs.toSet().size)
    assertEquals(runs[0], api.params("plan_status").first()["run"])
    assertEquals("heartbeats keep the session, not a lease", null, api.params("session_open").single()["ttl_s"])
    // Without retries it asks once what became of the run, and says what broke.
    val once = server()
    val failed = backend(once).execute(plan, emptyMap(), AutoMobilePlanExecutionOptions())
    assertTrue(failed.errorMessage, "closed the connection" in failed.errorMessage)
    assertEquals(listOf("session_open", "plan_run", "plan_status", "session_close"), once.methods())
  }

  @Test
  fun `a run that outlived its connection keeps its own result`() {
    val gone = SimeeUnavailableException("reset", sent = true)
    val running = """{"status": "running"}"""
    val failed = """{"status": "failed", "error": "step 1: no element", "steps": []}"""
    val api =
      FakeSimee("plan_run" to gone, "plan_status" to running, "plan_status" to failed)
    val options = AutoMobilePlanExecutionOptions(maxRetries = 3)
    val result = backend(api, "d").execute(plan, emptyMap(), options)
    assertTrue(result.errorMessage, "step 1: no element" in result.errorMessage)
    assertEquals(listOf("plan_run", "plan_status", "plan_status"), api.methods())
    // A server that isn't there to begin with is not a lost run.
    val none = FakeSimee("plan_run" to SimeeUnavailableException("no simee server answered"))
    assertFalse(backend(none, "d").execute(plan, emptyMap(), options).success)
    assertEquals(listOf("plan_run"), none.methods())
  }

  @Test
  fun `a plan past its time limit is canceled before its session closes`() {
    val api =
      FakeSimee(
        "session_open" to opened,
        "plan_run" to SimeeTimeoutException("late"),
        "plan_cancel" to """{"canceled": true}""",
        "plan_status" to """{"status": "running"}""",
        "plan_status" to """{"status": "canceled"}""",
        "session_close" to "{}",
      )
    val result = backend(api).execute(plan, emptyMap(), AutoMobilePlanExecutionOptions())
    assertFalse(result.success)
    assertTrue(result.errorMessage, "was canceled" in result.errorMessage)
    val order = listOf("session_open", "plan_run", "plan_cancel", "plan_status", "plan_status", "session_close")
    assertEquals(order, api.methods())
    assertEquals(api.params("plan_run").single()["run"], api.params("plan_cancel").single()["run"])
  }

  @Test
  fun `a busy host is waited for and a requirement nothing meets is not`() {
    val held = SimeeApiException("device_cap: all are held (retryable, retry_after_ms 10000)")
    val api =
      FakeSimee(
        "session_open" to held,
        "session_open" to opened,
        "plan_run" to passed,
        "session_close" to "{}",
      )
    assertTrue(backend(api).execute(plan, emptyMap(), AutoMobilePlanExecutionOptions()).success)
    assertEquals(10_000L, clock)
    val never = FakeSimee("session_open" to held)
    assertFalse(backend(never).execute(plan, emptyMap(), AutoMobilePlanExecutionOptions()).success)
    assertTrue("it gives up at the time limit: $clock", clock <= 610_000L)
    val none = FakeSimee("session_open" to SimeeApiException("missing_runtime: no Android 14"))
    val result = backend(none).execute(plan, emptyMap(), AutoMobilePlanExecutionOptions())
    assertTrue(result.errorMessage, "missing_runtime" in result.errorMessage)
    assertEquals(1, none.calls.size)
  }

  /** simee#6214: the device a canceled call's undo has is free in seconds. */
  @Test
  fun `a device that is being undone is waited for`() {
    val text = "device_undoing: d is being shut down after a canceled call; try again in a few seconds"
    val said = SimeeApiException(text, retryable = true, retryAfterMs = 2_000)
    val textOnly = SimeeApiException("$text (retryable, retry_after_ms 2000)")
    for (undoing in listOf(said, textOnly)) {
      clock = 0
      val api =
        FakeSimee(
          "session_open" to undoing,
          "session_open" to opened,
          "plan_run" to passed,
          "session_close" to "{}",
        )
      val result = backend(api).execute(plan, emptyMap(), AutoMobilePlanExecutionOptions())
      assertTrue(result.errorMessage, result.success)
      assertEquals(2_000L, clock)
    }
    // The detail goes before the text, which may quote another error's.
    val final = SimeeApiException("app_unavailable: ${textOnly.message}", retryable = false)
    val none = FakeSimee("session_open" to final)
    assertFalse(backend(none).execute(plan, emptyMap(), AutoMobilePlanExecutionOptions()).success)
    assertEquals(1, none.calls.size)
  }

  /** auto-mobile#19141: a plan packaged in a jar has no file. */
  @Test
  fun `a plan inside a jar runs`() {
    val jar = tmp.newFile("plans.jar")
    JarOutputStream(jar.outputStream()).use {
      it.putNextEntry(JarEntry("test-plans/in-jar.yaml"))
      it.write(plan.text.toByteArray())
    }
    val thread = Thread.currentThread()
    val before = thread.contextClassLoader
    URLClassLoader(arrayOf(jar.toURI().toURL()), before).use { loader ->
      thread.contextClassLoader = loader
      try {
        val found = checkNotNull(PlanSource.find("test-plans/in-jar.yaml"))
        assertEquals(plan.text, found.text)
        assertNull(found.file)
        val api = FakeSimee("plan_run" to passed)
        val run = AutoMobilePlan("test-plans/in-jar.yaml", backend = { backend(api, "d") })
        assertTrue(run.execute().success)
        assertEquals(JsonPrimitive(plan.text), api.params("plan_run").single()["plan"])
      } finally {
        thread.contextClassLoader = before
      }
    }
  }

  @Test
  fun `a plan that is a file goes as its path so that it can include others`() {
    val file: File = tmp.newFile("p.yaml").apply { writeText(plan.text) }
    val api = FakeSimee("plan_run" to passed)
    val link = File(tmp.newFolder("staged"), "p.yaml").toPath()
    Files.createSymbolicLink(link, file.toPath())
    for (path in listOf(file.path, link.toString())) {
      assertTrue(AutoMobilePlan(path, backend = { backend(api, "d") }).execute().success)
      assertEquals(JsonPrimitive(file.canonicalPath), api.params("plan_run").last()["plan"])
    }
    assertNotNull(PlanSource.find("test-plans/launch-clock-app.yaml")?.file)
  }

  @Test
  fun `the runner counts booted devices and tells no server from no device`() {
    val two = """[{"state": "Booted"}, {"state": "Shutdown"}, {"state": "Booted"}]"""
    assertEquals(2, SimeeDeviceChecker { FakeSimee("devices" to two) }.getDeviceCount())
    val none = SimeeDeviceChecker { FakeSimee("devices" to "[]") }
    assertTrue("a session can create one", none.areDevicesAvailable())
    assertEquals(1, none.getDeviceCount())
    val down = SimeeDeviceChecker { SimeeClient(File(tmp.root, "no.sock").path) }
    assertFalse(down.areDevicesAvailable())
    assertTrue("a failure, not a skip", down.checkFailed())
    assertTrue("${down.getLastError()}", "simee serve" in down.getLastError().orEmpty())
  }

  @Test
  fun `simee is the default and the daemon is asked for by name`() {
    val before = System.clearProperty(RunnerBackend.PROPERTY)
    try {
      SystemPropertyCache.clear()
      assertFalse(RunnerBackend.usesDaemon())
      System.setProperty(RunnerBackend.PROPERTY, "daemon")
      SystemPropertyCache.clear()
      assertTrue(RunnerBackend.usesDaemon())
    } finally {
      if (before == null) System.clearProperty(RunnerBackend.PROPERTY)
      else System.setProperty(RunnerBackend.PROPERTY, before)
      SystemPropertyCache.clear()
    }
  }
}
