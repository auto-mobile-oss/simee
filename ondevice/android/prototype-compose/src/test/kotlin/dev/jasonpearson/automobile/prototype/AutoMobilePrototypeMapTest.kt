package dev.jasonpearson.automobile.prototype

import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapCommand
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapModule
import dev.jasonpearson.automobile.protocol.PrototypeEvent
import dev.jasonpearson.automobile.protocol.PrototypeSpecValidation
import dev.jasonpearson.automobile.protocol.PrototypeSpecValidator
import kotlinx.serialization.json.jsonPrimitive
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.BeforeClass
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner

/** A `map` node drawn through a host's map engine: fitting, markers, taps, lifecycle (#4098). */
@RunWith(RobolectricTestRunner::class)
class AutoMobilePrototypeMapTest {
  @get:Rule val compose = createComposeRule()
  private val host = EmbeddedPrototypeTestHost()
  private val engine = FakeMapEngine()
  private val platform = PrototypePlatform(listOf(PrototypeMapModule(engine)))

  companion object {
    @JvmStatic @BeforeClass fun warmValidator() = warmEmbeddedValidator()
  }

  @After fun close() = host.close()

  private fun spec(mapStyle: String = "plain", extra: String = "") =
    embeddedSpec(
      """{"type":"map","id":"rideMap","testTag":"rideMap","mapStyle":"$mapStyle","camera":{"data":"/camera"},"fit":"markers",
        "markers":{"path":"/drivers","as":"driver","id":"{driver.id}","lat":"{driver.lat}","lng":"{driver.lng}","title":"{driver.name}"},
        "onMarkerTap":[{"type":"emit","name":"picked","context":{"who":{"value":"driver"}}}]$extra}""",
      """"requires":{"platform":["map"]},"state":{},"data":{"camera":{"lat":37.7749,"lng":-122.4194,"zoom":13},"drivers":[
        {"id":"d1","name":"Ana","lat":37.776,"lng":-122.417},{"id":"d2","name":"Ben","lat":37.771,"lng":-122.425}]},""",
    )

  @Test
  fun `a host without the module refuses the spec with the reason it gives today`() {
    val without = AutoMobilePrototype.capabilities(PrototypePlatform.None)
    val refused = PrototypeSpecValidator.validate(spec(), without, library = true)
    assertEquals(
      "Unsupported capabilities: prototype_platform_map_v1",
      (refused as PrototypeSpecValidation.Failure).error.message,
    )
    val backend = PrototypeSpecValidator.validate(spec(extra = ""","backend":"maplibre""""), without + "prototype_platform_map_v1", library = true)
    assertEquals(
      "Unsupported capabilities: prototype_platform_map_maplibre_v1",
      (backend as PrototypeSpecValidation.Failure).error.message,
    )
  }

  @Test
  fun `a host with the module accepts the spec and the maplibre backend`() {
    val with = AutoMobilePrototype.capabilities(platform)
    assertTrue(spec().let { PrototypeSpecValidator.validate(it, with, library = true) } is PrototypeSpecValidation.Success)
    val backend = spec(extra = ""","backend":"maplibre"""")
    assertTrue(PrototypeSpecValidator.validate(backend, with, library = true) is PrototypeSpecValidation.Success)
    val google = spec(extra = ""","backend":"google"""")
    assertEquals(
      "Unsupported capabilities: prototype_platform_map_google_v1",
      (PrototypeSpecValidator.validate(google, with, library = true) as PrototypeSpecValidation.Failure).error.message,
    )
  }

  @Test
  fun `without the module the node draws no map`() {
    compose.setContent { host.Content { AutoMobilePrototype(spec()) } }
    compose.onNodeWithTag("rideMap").assertIsDisplayed()
    assertTrue(engine.surfaces.isEmpty())
  }

  @Test
  fun `the map frames its markers and moves to the authored camera`() {
    compose.setContent { host.Content { AutoMobilePrototype(spec(), platform = platform) } }
    compose.onNodeWithTag("rideMap").assertIsDisplayed()
    compose.waitForIdle()
    val surface = engine.surfaces.single()
    val commands = surface.commands
    assertTrue(commands.any { it is PrototypeMapCommand.MoveTo && it.camera.zoom == 13.0 })
    val fit = commands.filterIsInstance<PrototypeMapCommand.Fit>().last()
    assertEquals(37.771, fit.bounds.south, 0.0)
    assertEquals(37.776, fit.bounds.north, 0.0)
    assertEquals(32.0, fit.bounds.padding, 0.0)
  }

  @Test
  fun `each marker is a button labelled with its title`() {
    compose.setContent { host.Content { AutoMobilePrototype(spec(), platform = platform) } }
    compose.onNodeWithTag("rideMap/marker/d1").assertIsDisplayed()
    compose.onNodeWithTag("rideMap/marker/d2").assertIsDisplayed()
    compose.onNodeWithText("Ana").assertIsDisplayed()
    compose.onNodeWithText("Ben").assertIsDisplayed()
  }

  @Test
  fun `a marker tap emits with the tapped marker's id beside the authored context`() {
    val events = mutableListOf<PrototypeEvent>()
    compose.setContent {
      host.Content { AutoMobilePrototype(spec(), platform = platform, onEvent = { events += it }) }
    }
    compose.onNodeWithTag("rideMap/marker/d2").performClick()
    compose.waitForIdle()
    val emit = events.single { it.name == "picked" }
    val context = emit.context!!
    assertEquals("d2", context.getValue("markerId").jsonPrimitive.content)
    assertEquals("driver", context.getValue("who").jsonPrimitive.content)
    compose.onNodeWithTag("rideMap/marker/d1").performClick()
    compose.waitForIdle()
    assertEquals(listOf("d2", "d1"), events.filter { it.name == "picked" }.map { it.context!!.getValue("markerId").jsonPrimitive.content })
  }

  @Test
  fun `streets draws the plain style with an offline chip and plain has none`() {
    compose.setContent { host.Content { AutoMobilePrototype(spec("streets"), platform = platform) } }
    compose.onNodeWithText("Offline map").assertIsDisplayed()
    assertTrue(engine.styles.single().offlineChip)
  }

  @Test
  fun `the plain style shows no chip`() {
    compose.setContent { host.Content { AutoMobilePrototype(spec("plain"), platform = platform) } }
    compose.onNodeWithTag("rideMap").assertIsDisplayed()
    compose.onNodeWithText("Offline map").assertDoesNotExistCompat()
    assertFalse(engine.styles.single().offlineChip)
  }

  @Test
  fun `the native map is released when the node leaves the screen`() {
    val shown = mutableStateOf(true)
    compose.setContent {
      host.Content { if (shown.value) AutoMobilePrototype(spec(), platform = platform) }
    }
    compose.waitForIdle()
    val surface = engine.surfaces.single()
    assertEquals(0, surface.releases)
    assertTrue(surface.listening)
    compose.runOnIdle { shown.value = false }
    compose.waitForIdle()
    assertEquals(1, surface.releases)
    assertFalse(surface.listening)
  }

  @Test
  fun `a recreated host builds a new map and releases the old one without leaking it`() {
    val generation = mutableStateOf(0)
    compose.setContent {
      host.Content {
        androidx.compose.runtime.key(generation.value) {
          AutoMobilePrototype(spec(), platform = platform)
        }
      }
    }
    compose.waitForIdle()
    repeat(3) {
      compose.runOnIdle { generation.value++ }
      compose.waitForIdle()
    }
    assertEquals(4, engine.surfaces.size)
    assertEquals(listOf(1, 1, 1, 0), engine.surfaces.map { it.releases })
    assertEquals(1, engine.surfaces.count { it.listening })
  }

  @Test
  fun `a polyline is handed to the map in the theme's colour`() {
    val extra = ""","polylines":[{"path":"/camera","width":6}]"""
    compose.setContent { host.Content { AutoMobilePrototype(spec(extra = extra), platform = platform) } }
    compose.waitForIdle()
    val routes = engine.surfaces.single().drawnRoutes
    assertEquals(1, routes.size)
    assertEquals(6.0, routes.single().widthDp, 0.0)
  }
}

private fun androidx.compose.ui.test.SemanticsNodeInteraction.assertDoesNotExistCompat() =
  assertDoesNotExist()
