package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.*
import dev.jasonpearson.automobile.prototype.PlatformEvent
import dev.jasonpearson.automobile.prototype.PrototypePlatform as Platform
import dev.jasonpearson.automobile.prototype.fixtureFile
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.test.*
import kotlinx.serialization.json.*
import org.junit.Assert.*
import org.junit.Test

/** The `ble` module in a runtime showing the corpus' heart rate spec (#4095). */
@OptIn(ExperimentalCoroutinesApi::class)
class PrototypeBleModuleTest {
  private val spec =
    (PrototypeSpecValidator.validate(
        fixtureFile("prototype-spec/valid/platform-ble.json").readText(),
      )
        as PrototypeSpecValidation.Success)
      .spec
  private val buttons =
    (spec.root as PrototypeColumnNode).children.filterIsInstance<PrototypeButtonNode>().associate {
      it.label to it.onTap
    }
  private val strap =
    json(
      """{"peripherals":[{"id":"hr-1","name":"Polar H10","services":[
      {"uuid":"180D","characteristics":[{"uuid":"2A37","properties":["notify"]}]},
      {"uuid":"180F","characteristics":[{"uuid":"2A19","properties":["read"],"value":"5A"}]}]}]}""",
    )
  private val beat = json("""{"device":"hr-1","characteristic":"2A37","value":"0048"}""")

  private fun json(text: String) = Json.parseToJsonElement(text).jsonObject

  private fun TestScope.runtime(
    module: PrototypeBleModule,
    events: MutableList<PrototypeEvent> = mutableListOf(),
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

  private suspend fun PrototypeRuntime.tap(label: String) =
    handle(PrototypeInteraction.Tap(checkNotNull(buttons.getValue(label))))

  private fun PrototypeRuntime.ble(key: String) =
    current.platformState.getValue("ble").jsonObject.getValue(key).jsonPrimitive.content

  private fun PrototypeRuntime.data(key: String) = checkNotNull(current.spec.data)[key]

  private fun PrototypeRuntime.report() =
    platformRuntimeReport(PrototypePlatformReport.Runtime.CTRL_PROXY).modules.getValue("ble")

  private fun List<PrototypeEvent>.calls() =
    filter { it.name == PrototypePlatform.CALL_EVENT_NAME }
      .map { checkNotNull(it.payload).jsonObject }

  @Test
  fun `without a simulated adapter every call is unavailable by name`() = runTest {
    val events = mutableListOf<PrototypeEvent>()
    val runtime = runtime(PrototypeBleModule(), events)
    runCurrent()
    assertEquals("unsupported", runtime.ble("state"))
    runtime.tap("Scan")
    runCurrent()
    val error = events.calls().single().getValue("error").jsonObject
    assertEquals(
      json("""{"code":"unavailable","message":"hardware_unavailable"}"""),
      error,
    )
    assertEquals(PrototypePlatformReport.Availability.UNAVAILABLE, runtime.report().availability)
    assertEquals(PrototypePlatformReport.Reason.HARDWARE_UNAVAILABLE, runtime.report().reason)
    runtime.close()
  }

  @Test
  fun `a strap is found, connected and heard in one prototype alone`() = runTest {
    val module = PrototypeBleModule()
    val events = mutableListOf<PrototypeEvent>()
    val runtime = runtime(module, events)
    val other = runtime(module)
    assertTrue(runtime.simulatePlatformEvent("ble.adapter", strap))
    runCurrent()
    assertEquals("on", runtime.ble("state"))
    assertEquals("unsupported", other.ble("state"))
    assertEquals(PrototypePlatformReport.Mode.SIMULATED, runtime.report().mode)

    runtime.tap("Scan")
    runCurrent()
    assertEquals("true", runtime.ble("scanning"))
    advanceTimeBy(999)
    runCurrent()
    assertEquals("true", runtime.ble("scanning"))
    advanceTimeBy(2)
    runCurrent()
    assertEquals("false", runtime.ble("scanning"))
    val found = runtime.data("devices")!!.jsonArray.single().jsonObject
    assertEquals(JsonPrimitive("Polar H10"), found["name"])

    // Before anything subscribes, a beat only changes the value.
    assertTrue(runtime.simulatePlatformEvent("ble.notification", beat))
    runtime.tap("Connect")
    runCurrent()
    assertEquals("connected", runtime.ble("connection"))
    assertEquals(PrototypeScalar.Numeric(0.0), runtime.current.spec.state?.get("beats"))
    assertTrue(runtime.simulatePlatformEvent("ble.notification", beat))
    runCurrent()
    assertEquals(JsonPrimitive(72), runtime.data("heart")!!.jsonObject["heartRate"])
    assertEquals(PrototypeScalar.Numeric(1.0), runtime.current.spec.state?.get("beats"))
    runtime.tap("Read battery")
    runCurrent()
    assertEquals(JsonPrimitive(90), runtime.data("last"))
    assertTrue(events.calls().all { it["simulated"] == JsonPrimitive(true) })

    assertTrue(
      runtime.simulatePlatformEvent(
        "ble.connection",
        json("""{"device":"hr-1","connection":"disconnected"}"""),
      ),
    )
    runCurrent()
    assertEquals("0", runtime.ble("connected"))
    assertTrue(runtime.simulatePlatformEvent("ble.adapter", JsonObject(emptyMap())))
    runCurrent()
    assertEquals("unsupported", runtime.ble("state"))
    runtime.close()
    other.close()
  }

  @Test
  fun `a refused description changes nothing and says why`() = runTest {
    val runtime = runtime(PrototypeBleModule())
    assertTrue(runtime.simulatePlatformEvent("ble.adapter", strap))
    val refused = runCatching {
      runBlocking {
        runtime.simulatePlatformEvent("ble.adapter", json("""{"peripherals":[{"id":"x"}]}"""))
      }
    }
    assertEquals(
      "invalid_args: peripherals[0].name must be 1 to 29 bytes",
      refused.exceptionOrNull()?.message,
    )
    runCurrent()
    assertEquals("on", runtime.ble("state"))
    runtime.close()
  }

  @Test
  fun `links and scans go with the prototype`() = runTest {
    val session = PrototypeBleModule().session(backgroundScope)
    session.simulate(PlatformEvent("ble.adapter", strap))
    assertTrue(session.simulating)
    session.detach()
    assertFalse(session.simulating)
    assertEquals(JsonPrimitive("unsupported"), session.state.value["state"])
    assertFalse(session.simulate(PlatformEvent("ble.adapter", strap)))
  }
}
