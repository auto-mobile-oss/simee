package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.*
import dev.jasonpearson.automobile.prototype.*
import dev.jasonpearson.automobile.prototype.PrototypePlatform as RuntimePlatform
import kotlinx.coroutines.*
import kotlinx.coroutines.test.*
import kotlinx.serialization.json.*
import org.junit.Assert.*
import org.junit.Test

/** `location.request` asks for the permission in a host that can show a prompt (#5556). */
@OptIn(ExperimentalCoroutinesApi::class)
class PrototypeLocationPromptTest {
  private class Prompt : PrototypeLocationPrompt {
    val asked = mutableListOf<PrototypeLocationAccuracy>()
    var sessions = 0
    var closed = 0
    var cancelled = 0
    var answer = CompletableDeferred<PrototypePermissionOutcome>()

    override suspend fun request(accuracy: PrototypeLocationAccuracy): PrototypePermissionOutcome {
      asked += accuracy
      try {
        return answer.await()
      } catch (error: CancellationException) {
        cancelled++
        throw error
      }
    }

    override fun session(): PrototypeLocationPrompt {
      sessions++
      return this
    }

    override fun close() {
      closed++
    }
  }

  private val fix = LocationFix(44.12345, -93.12345, 5.0, 1234)
  private val prompt = Prompt()
  private val source =
    FakePrototypeLocationSource().apply {
      grant = PrototypeLocationGrant.NONE
      prompt = this@PrototypeLocationPromptTest.prompt
      fix = this@PrototypeLocationPromptTest.fix
    }

  private fun answer(grant: PrototypeLocationGrant, state: PrototypePermissionState) {
    source.grant = grant
    prompt.answer.complete(PrototypePermissionOutcome.Status(state))
  }

  private fun TestScope.runtime(
    location: JsonObject? = null,
    permissions: PrototypePermissionsSource? = null,
  ): PrototypeRuntime =
    PrototypeRuntime(
        PrototypeSpec(
          "ask-location",
          PrototypeWindow(PrototypeFullscreenPlacement()),
          root = PrototypeTextNode(text = "Location"),
          data = buildJsonObject { put("here", JsonObject(emptyMap())) },
          state = mapOf("status" to PrototypeScalar.Text("")),
          requires =
            PrototypeRequires(
              platform = listOf("location", "permissions"),
              permissions =
                listOf(PrototypePermissionRequirement("location", "Show places near you")),
            ),
          location = location,
        ),
        sink = {},
        nextSequence = { 1L },
        monotonicMs = { testScheduler.currentTime },
        warn = { error(it) },
        requestScope = backgroundScope,
        clock = { testScheduler.currentTime },
        platform =
          RuntimePlatform(
            listOfNotNull(
              PrototypeLocationModule(source, { testScheduler.currentTime }, backgroundScope),
              permissions?.let {
                PrototypePermissionsModule(
                  mapOf(PrototypeRuntimePermission.LOCATION to it),
                  backgroundScope,
                )
              },
            ),
          ),
      )
      .also { it.startPlatformModules() }

  private suspend fun PrototypeRuntime.request(timeoutMs: Int? = null, accuracy: String? = null) =
    handle(
      PrototypeInteraction.Tap(
        listOf(
          PrototypePlatformAction(
            "location.request",
            accuracy?.let { mapOf("accuracy" to buildJsonObject { put("value", it) }) }.orEmpty(),
            timeoutMs = timeoutMs,
            into = "/data/here",
            statusKey = "status",
          ),
        ),
      ),
    )

  private fun PrototypeRuntime.assertStatus(value: String) =
    assertEquals(PrototypeScalar.Text(value), current.state["status"])

  private fun PrototypeRuntime.errorCode() =
    current.spec.data!!
      .getValue("here__meta")
      .jsonObject
      .getValue("error")
      .jsonObject
      .getValue("code")
      .jsonPrimitive
      .content

  @Test
  fun `a request asks once and a grant goes on with the read`() = runTest {
    val runtime = runtime()
    runCurrent()
    assertTrue("nothing asks before a request", prompt.asked.isEmpty())
    runtime.request()
    runCurrent()
    assertEquals(listOf(PrototypeLocationAccuracy.PRECISE), prompt.asked)
    runtime.assertStatus("loading")
    answer(PrototypeLocationGrant.PRECISE, PrototypePermissionState.GRANTED)
    runCurrent()
    runtime.assertStatus("success")
    assertEquals(fix.json(), runtime.current.spec.data?.get("here"))
    runtime.request()
    runCurrent()
    assertEquals("a grant is not asked for again", 1, prompt.asked.size)
    runtime.close()
  }

  @Test
  fun `an approximate request asks for an approximate location only`() = runTest {
    val runtime = runtime()
    runtime.request(accuracy = "approximate")
    runCurrent()
    assertEquals(listOf(PrototypeLocationAccuracy.APPROXIMATE), prompt.asked)
    runtime.close()
  }

  @Test
  fun `an approximate grant for a precise request is an approximate fix`() = runTest {
    val runtime = runtime()
    runtime.request(accuracy = "precise")
    runCurrent()
    answer(PrototypeLocationGrant.APPROXIMATE, PrototypePermissionState.GRANTED)
    runCurrent()
    assertEquals(fix.coarse().json(), runtime.current.spec.data?.get("here"))
    runtime.request(accuracy = "precise")
    runCurrent()
    assertEquals("not asked to become precise", 1, prompt.asked.size)
    runtime.close()
  }

  @Test
  fun `every refusal is permission_denied and reads nothing`() = runTest {
    source.read = { _, _ -> error("must not read") }
    val runtime = runtime()
    for (state in
      listOf(
        PrototypePermissionState.DENIED,
        PrototypePermissionState.BLOCKED,
        PrototypePermissionState.NOT_DETERMINED,
        PrototypePermissionState.UNAVAILABLE,
      )) {
      prompt.answer = CompletableDeferred()
      runtime.request()
      runCurrent()
      answer(PrototypeLocationGrant.NONE, state)
      runCurrent()
      runtime.assertStatus("error")
      assertEquals("permission_denied", runtime.errorCode())
    }
    runtime.close()
  }

  @Test
  fun `time in the prompt is outside the deadline and the read after it still has one`() = runTest {
    source.read = { _, _ -> awaitCancellation() }
    val runtime = runtime()
    for (timeout in listOf(null, 100)) {
      val deadline = timeout ?: PrototypePlatformDispatcher.DEFAULT_TIMEOUT_MS
      source.grant = PrototypeLocationGrant.NONE
      prompt.answer = CompletableDeferred()
      runtime.request(timeout)
      runCurrent()
      advanceTimeBy(300_000)
      runCurrent()
      runtime.assertStatus("loading")
      answer(PrototypeLocationGrant.PRECISE, PrototypePermissionState.GRANTED)
      runCurrent()
      advanceTimeBy(deadline - 1L)
      runCurrent()
      runtime.assertStatus("loading")
      advanceTimeBy(2)
      runCurrent()
      runtime.assertStatus("error")
      assertEquals("timeout", runtime.errorCode())
    }
    runtime.close()
  }

  @Test
  fun `requests made while the prompt is open share its answer`() = runTest {
    for (grant in listOf(PrototypeLocationGrant.NONE, PrototypeLocationGrant.PRECISE)) {
      source.grant = PrototypeLocationGrant.NONE
      prompt.answer = CompletableDeferred()
      prompt.asked.clear()
      val module = PrototypeLocationModule(source, scope = backgroundScope)
      val call = PlatformCall("c", "location.request", JsonObject(emptyMap()))
      val first = async { module.authorize(call) }
      val second = async { module.authorize(call) }
      runCurrent()
      answer(grant, PrototypePermissionState.DENIED)
      val answers = listOf(first.await(), second.await())
      assertEquals(1, prompt.asked.size)
      if (grant == PrototypeLocationGrant.PRECISE) assertEquals(listOf(null, null), answers)
      else
        for (result in answers) assertEquals(
          PlatformErrorCode.PERMISSION_DENIED,
          (result as PlatformCallResult.Failure).error.code,
        )
      module.detach()
    }
  }

  @Test
  fun `another open prompt and a cancelled one have their own errors`() = runTest {
    val module = PrototypeLocationModule(source, scope = backgroundScope)
    val runtime = runtime()
    val call = PlatformCall("c", "location.request", JsonObject(emptyMap()))
    for ((outcome, code) in
      listOf(
        PrototypePermissionOutcome.Busy to PlatformErrorCode.TOO_MANY_IN_FLIGHT,
        PrototypePermissionOutcome.Cancelled to PlatformErrorCode.CANCELLED,
      )) {
      prompt.answer = CompletableDeferred(outcome)
      assertEquals(code, (module.authorize(call) as PlatformCallResult.Failure).error.code)
      runtime.request()
      runCurrent()
      runtime.assertStatus("error")
      // A location's metadata has four codes; any other reads platform_error there.
      assertEquals("platform_error", runtime.errorCode())
    }
    module.detach()
    runtime.close()
  }

  @Test
  fun `closing the prototype cancels its prompt`() = runTest {
    val runtime = runtime()
    runtime.request()
    runCurrent()
    assertEquals(0, prompt.cancelled)
    runtime.close()
    runCurrent()
    assertEquals(1, prompt.cancelled)
    assertEquals(1, prompt.closed)
    assertFalse(source.closed)
  }

  @Test
  fun `a simulated location and services that are off never ask`() = runTest {
    val runtime = runtime()
    source.servicesEnabled.value = false
    runtime.request()
    runCurrent()
    assertEquals("unavailable", runtime.errorCode())
    val simulated = buildJsonObject {
      put("latitude", 1.0)
      put("longitude", 2.0)
    }
    assertTrue(runtime.simulatePlatformEvent("location.updated", simulated))
    source.servicesEnabled.value = true
    runtime.request()
    runCurrent()
    runtime.assertStatus("success")
    assertEquals(
      JsonPrimitive(true),
      runtime.current.spec.data!!.getValue("here__meta").jsonObject["simulated"],
    )
    assertTrue(prompt.asked.isEmpty())
    runtime.close()
  }

  @Test
  fun `a queued outcome never asks`() = runTest {
    val runtime = runtime()
    runtime.queueCallOutcome(
      "location.request",
      buildJsonObject { putJsonObject("error") { put("code", "timeout") } },
    )
    runtime.request()
    runCurrent()
    assertEquals("timeout", runtime.errorCode())
    assertTrue(prompt.asked.isEmpty())
    runtime.close()
  }

  @Test
  fun `a location block and a map's user position never ask`() = runTest {
    val runtime = runtime(location = JsonObject(emptyMap()))
    val module = PrototypeLocationModule(source, scope = backgroundScope)
    val seen = mutableListOf<LocationFix?>()
    backgroundScope.launch { module.position().collect { seen += it } }
    runCurrent()
    assertEquals(listOf(null), seen)
    assertTrue(prompt.asked.isEmpty())
    assertEquals(0, source.activeSubscriptions)
    // The block's updates start with the grant a request brought.
    runtime.request()
    runCurrent()
    answer(PrototypeLocationGrant.PRECISE, PrototypePermissionState.GRANTED)
    runCurrent()
    assertEquals(1, source.activeSubscriptions)
    module.detach()
    runtime.close()
  }

  @Test
  fun `a grant through permissions request starts the block's updates`() = runTest {
    source.prompt = null
    val answers = CompletableDeferred<Unit>()
    val permissions =
      FakePrototypePermissionsSource().apply {
        current = PrototypePermissionState.NOT_DETERMINED
      }
    val runtime = runtime(location = JsonObject(emptyMap()), permissions = permissions)
    backgroundScope.launch {
      answers.await()
      source.grant = PrototypeLocationGrant.APPROXIMATE
      permissions.changes.emit(PrototypePermissionState.GRANTED)
    }
    runCurrent()
    assertEquals(0, source.activeSubscriptions)
    assertEquals(0, permissions.requests)
    permissions.changes.emit(PrototypePermissionState.DENIED)
    runCurrent()
    assertEquals("a refusal starts nothing", 0, source.activeSubscriptions)
    answers.complete(Unit)
    runCurrent()
    assertEquals(1, source.activeSubscriptions)
    source.readings.emit(fix)
    runCurrent()
    val shown =
      runtime.platformRegistry.modules
        .filterIsInstance<PrototypeLocationModule>()
        .single()
        .state
        .value
        .getValue("current")
        .jsonObject
    assertEquals(JsonPrimitive(true), shown["approximate"])
    // The same grant again keeps the subscription.
    permissions.changes.emit(PrototypePermissionState.GRANTED)
    runCurrent()
    assertEquals(1, source.activeSubscriptions)
    runtime.close()
    runCurrent()
    assertEquals(0, source.activeSubscriptions)
  }

  @Test
  fun `without a prompt a missing grant is still refused at once`() = runTest {
    source.prompt = null
    val runtime = runtime()
    runtime.request()
    runCurrent()
    assertEquals("permission_denied", runtime.errorCode())
    runtime.close()
  }

  @Test
  fun `each surface asks through its own session`() = runTest {
    val owner = PrototypeLocationModule(source, scope = backgroundScope)
    val before = prompt.sessions
    owner.session(backgroundScope).detach()
    assertEquals(before + 1, prompt.sessions)
    assertEquals(1, prompt.closed)
    owner.detach()
  }
}
