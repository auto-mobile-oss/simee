package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.PrototypeEmitAction
import dev.jasonpearson.automobile.protocol.PrototypeEvent
import dev.jasonpearson.automobile.protocol.PrototypePlatform
import dev.jasonpearson.automobile.protocol.PrototypeSpecValidation
import dev.jasonpearson.automobile.protocol.PrototypeSpecValidator
import dev.jasonpearson.automobile.prototype.AutoMobilePrototype
import dev.jasonpearson.automobile.prototype.FakeMapEngine
import dev.jasonpearson.automobile.prototype.PrototypePlatform as Platform
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** A simulated `map.markerTap` reaches `platform.on` handlers through the path a real tap takes. */
class PrototypeMapRuntimeTest {
  private companion object {
    val MAP_CAPABILITIES = setOf("prototype_platform_map_v1", "prototype_platform_map_maplibre_v1")
  }

  private val spec =
    """{"id":"ride","window":{"placement":{"type":"fullscreen"}},"requires":{"platform":["map"]},
      "root":{"type":"map","id":"m"},
      "platform":{"on":{"map.markerTap":[
        {"type":"emit","name":"marker_tapped","context":{"who":{"value":"rider"}}}
      ]}}}"""

  private fun runtime(
    events: MutableList<PrototypeEvent>,
    scope: CoroutineScope,
  ): PrototypeRuntime {
    val validated =
      PrototypeSpecValidator.validate(
        spec,
        supportedCapabilities = AutoMobilePrototype.capabilities + MAP_CAPABILITIES,
      )
    val parsed =
      (validated as? PrototypeSpecValidation.Success) ?: error("spec must validate: $validated")
    var seq = 0L
    return PrototypeRuntime(
        parsed.spec,
        sink = { events += it },
        nextSequence = { ++seq },
        requestScope = scope,
        exclusively = { it() },
        platform = Platform(listOf(PrototypeMapModule(FakeMapEngine()))),
      )
      .also { it.startPlatformModules() }
  }

  @Test
  fun `a simulated marker tap emits with the marker id and the authored context`() = runTest {
    val events = mutableListOf<PrototypeEvent>()
    val runtime = runtime(events, backgroundScope)
    runtime.shown()
    runCurrent()
    val data = JsonObject(mapOf("markerId" to JsonPrimitive("d7")))
    assertTrue(runtime.simulatePlatformEvent("map.markerTap", data))
    runCurrent()
    val emit = events.single { it.name == "marker_tapped" }
    assertEquals("d7", emit.context!!.getValue("markerId").jsonPrimitive.content)
    assertEquals("rider", emit.context!!.getValue("who").jsonPrimitive.content)
    assertTrue(events.any { it.name == PrototypePlatform.DELIVERED_EVENT_NAME })
  }

  @Test
  fun `a simulated tap without a marker id is refused and runs nothing`() = runTest {
    val events = mutableListOf<PrototypeEvent>()
    val runtime = runtime(events, backgroundScope)
    runtime.shown()
    runCurrent()
    assertFalse(runtime.simulatePlatformEvent("map.markerTap", JsonObject(emptyMap())))
    runCurrent()
    assertTrue(events.none { it.name == "marker_tapped" })
  }

  @Test
  fun `a real tap and a simulated one fill markerId through the same stamp`() {
    val handlers =
      PrototypeMapTap.stamp(
        listOf(PrototypeEmitAction("e")),
        "d7",
      )
    val real =
      PrototypeMapTap.markerActions(
        listOf(PrototypeEmitAction("e")),
        PrototypeMapMarker(
          "d7",
          PrototypeMapCoordinate(0.0, 0.0),
          "t",
          null,
          null,
          0.0,
          0,
          emptyMap(),
          0,
          "m",
        ),
      )
    assertEquals(handlers, real)
  }
}
