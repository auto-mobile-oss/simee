package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.*
import dev.jasonpearson.automobile.prototype.PrototypePlatform as Platform
import dev.jasonpearson.automobile.prototype.PrototypePlatformModule
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.test.*
import kotlinx.serialization.json.*
import org.junit.Assert.*
import org.junit.Test

/** `prototype simulate` on the modules that read the device (#4049). */
@OptIn(ExperimentalCoroutinesApi::class)
class PrototypeModuleSimulationTest {
  private class Battery : PrototypeDeviceStatusSource {
    val tracker = DeviceStatusTracker(reading(50))
    var closed = false
    override val state
      get() = tracker.state

    override fun close() {
      closed = true
    }
  }

  private fun spec(module: String, event: String) =
    PrototypeSpec(
      "panel",
      PrototypeWindow(PrototypeFullscreenPlacement()),
      root = PrototypeTextNode(text = "Panel"),
      requires = PrototypeRequires(platform = listOf(module)),
      platform = PrototypePlatformHandlers(mapOf(event to listOf(PrototypeEmitAction("handled")))),
      data = JsonObject(emptyMap()),
    )

  private fun TestScope.runtime(
    module: PrototypePlatformModule,
    events: MutableList<PrototypeEvent>,
    spec: PrototypeSpec,
  ): PrototypeRuntime {
    var sequence = 0L
    return PrototypeRuntime(
        spec,
        sink = { events += it },
        clock = { testScheduler.currentTime },
        nextSequence = { ++sequence },
        requestScope = backgroundScope,
        platform = Platform(listOf(module)),
        warn = { error(it) },
      )
      .also { it.startPlatformModules() }
  }

  private fun List<PrototypeEvent>.delivered() = filter {
    it.name == PrototypePlatform.DELIVERED_EVENT_NAME
  }
    .map { checkNotNull(it.payload).jsonObject }

  private fun PrototypeRuntime.mode(module: String) =
    platformRuntimeReport(PrototypePlatformReport.Runtime.CTRL_PROXY).modules.getValue(module).mode

  private fun PrototypeRuntime.refusal(event: String, data: JsonObject) = runCatching {
    runBlocking { simulatePlatformEvent(event, data) }
  }
    .exceptionOrNull()
    ?.message
    .orEmpty()

  @Test
  fun `a simulated battery holds in its own prototype until it goes back to the device`() =
    runTest {
      val source = Battery()
      val module = PrototypeDeviceStatusModule(DeviceStatusKind.BATTERY, source)
      val events = mutableListOf<PrototypeEvent>()
      val otherEvents = mutableListOf<PrototypeEvent>()
      val battery = spec("battery", "battery.changed")
      val shown = runtime(module, events, battery)
      val other = runtime(module, otherEvents, battery)
      runCurrent()
      assertEquals(PrototypePlatformReport.Mode.REAL, shown.mode("battery"))

      assertTrue(
        shown.simulatePlatformEvent("battery.changed", buildJsonObject { put("level", 5) }),
      )
      advanceTimeBy(2_000)
      runCurrent()
      assertEquals(reading(5), shown.current.platformState["battery"])
      assertEquals(reading(50), other.current.platformState["battery"])
      val event = events.delivered().single()
      assertEquals(reading(5), event["data"])
      assertEquals(JsonPrimitive(true), event["simulated"])
      assertEquals(1, events.count { it.name == "handled" })
      assertEquals(PrototypePlatformReport.Mode.SIMULATED, shown.mode("battery"))

      source.tracker.update(reading(40))
      advanceTimeBy(2_000)
      runCurrent()
      assertEquals(reading(5), shown.current.platformState["battery"])
      assertEquals(reading(40), other.current.platformState["battery"])
      assertEquals(1, events.delivered().size)
      assertNull(otherEvents.delivered().single()["simulated"])

      assertTrue(shown.simulatePlatformEvent("battery.changed", JsonObject(emptyMap())))
      runCurrent()
      assertEquals(reading(40), shown.current.platformState["battery"])
      assertEquals(PrototypePlatformReport.Mode.REAL, shown.mode("battery"))
      source.tracker.update(reading(30))
      advanceTimeBy(2_000)
      runCurrent()
      assertEquals(reading(30), shown.current.platformState["battery"])
      shown.close()
      other.close()
      assertFalse("the shared source outlives a prototype", source.closed)
    }

  @Test
  fun `a value the contract refuses changes nothing`() = runTest {
    val events = mutableListOf<PrototypeEvent>()
    val module = PrototypeDeviceStatusModule(DeviceStatusKind.BATTERY, Battery())
    val runtime = runtime(module, events, spec("battery", "battery.changed"))
    runCurrent()
    assertTrue(
      runtime.refusal("battery.changed", buildJsonObject { put("level", 500) }).contains("level"),
    )
    assertTrue(
      runtime.refusal("battery.changed", buildJsonObject { put("volts", 5) }).contains("volts"),
    )
    runCurrent()
    assertEquals(reading(50), runtime.current.platformState["battery"])
    assertEquals(PrototypePlatformReport.Mode.REAL, runtime.mode("battery"))
    assertTrue(events.isEmpty())
    runtime.close()
  }

  @Test
  fun `a simulated location shows, answers location request and keeps coordinates out of events`() =
    runTest {
      val source =
        FakePrototypeLocationSource().apply {
          grant = PrototypeLocationGrant.NONE
          servicesEnabled.value = false
        }
      val events = mutableListOf<PrototypeEvent>()
      val module = PrototypeLocationModule(source, { testScheduler.currentTime }, backgroundScope)
      val runtime = runtime(module, events, spec("location", "location.updated"))
      runCurrent()
      val fix = buildJsonObject {
        put("latitude", 48.8584)
        put("longitude", 2.2945)
        put("timestampMs", 1_000)
      }
      assertTrue(runtime.simulatePlatformEvent("location.updated", fix))
      runCurrent()
      val current = runtime.current.platformState.getValue("location").jsonObject["current"]
      assertEquals(48.8584, current!!.jsonObject.getValue("latitude").jsonPrimitive.double, 0.0)
      assertEquals(
        setOf("accuracyM", "approximate"),
        events.delivered().single().getValue("data").jsonObject.keys,
      )

      runtime.handle(
        PrototypeInteraction.Tap(
          listOf(PrototypePlatformAction("location.request", emptyMap(), into = "/data/here")),
        ),
      )
      runCurrent()
      assertEquals(current, runtime.current.spec.data?.get("here"))
      val meta = runtime.current.spec.data!!.getValue("here__meta").jsonObject
      assertEquals(JsonPrimitive(true), meta["simulated"])

      assertTrue(
        runtime
          .refusal("location.updated", buildJsonObject { put("latitude", 1) })
          .contains("longitude"),
      )
      assertTrue(runtime.simulatePlatformEvent("location.updated", JsonObject(emptyMap())))
      runCurrent()
      assertNull(runtime.current.platformState.getValue("location").jsonObject["current"])
      assertEquals(1, events.delivered().size)
      runtime.close()
    }

  @Test
  fun `a queued failure answers the next prompt and is marked simulated`() = runTest {
    val events = mutableListOf<PrototypeEvent>()
    val module = PrototypeBiometricModule(FakePrototypeBiometricSource())
    val runtime = runtime(module, events, spec("biometric", "biometric.attemptFailed"))
    runCurrent()
    assertTrue(runtime.simulatePlatformEvent("biometric.attemptFailed", JsonObject(emptyMap())))
    runtime.queueCallOutcome(
      "biometric.authenticate",
      buildJsonObject { putJsonObject("error") { put("code", "unavailable") } },
    )
    runtime.handle(
      PrototypeInteraction.Tap(
        listOf(
          PrototypePlatformAction(
            "biometric.authenticate",
            mapOf("title" to buildJsonObject { put("value", "Pay") }),
            onError = listOf(PrototypeEmitAction("refused")),
          ),
        ),
      ),
    )
    runCurrent()
    assertEquals(1, events.count { it.name == "handled" })
    assertEquals(1, events.count { it.name == "refused" })
    val call =
      checkNotNull(events.single { it.name == PrototypePlatform.CALL_EVENT_NAME }.payload)
        .jsonObject
    assertEquals(JsonPrimitive("error"), call["outcome"])
    assertEquals(JsonPrimitive(true), call["simulated"])
    runtime.close()
  }
}

private fun reading(level: Int) = buildJsonObject {
  put("level", level)
  put("state", "unplugged")
}
