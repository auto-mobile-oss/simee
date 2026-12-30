package dev.jasonpearson.automobile.prototype

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.height
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertTextEquals
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleRegistry
import dev.jasonpearson.automobile.ctrlproxy.prototype.FakePrototypeLocationSource
import dev.jasonpearson.automobile.ctrlproxy.prototype.LocationFix
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeLocationGrant
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeLocationModule
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapCamera
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapCommand
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapCoordinate
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapModule
import dev.jasonpearson.automobile.protocol.PrototypeEvent
import dev.jasonpearson.automobile.protocol.PrototypeSpecValidation
import dev.jasonpearson.automobile.protocol.PrototypeSpecValidator
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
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

/** A `map` node drawn through a host's map engine: camera, markers, taps, lifecycle (#4098). */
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

  private fun spec(mapStyle: String = "plain", fit: String = "markers", extra: String = "") =
    embeddedSpec(
      """{"type":"map","id":"rideMap","testTag":"rideMap","mapStyle":"$mapStyle",
        "camera":{"data":"/camera"},"fit":"$fit",
        "markers":{"path":"/drivers","as":"driver","id":"{driver.id}","lat":"{driver.lat}",
          "lng":"{driver.lng}","title":"{driver.name}"},
        "onMarkerTap":[{"type":"emit","name":"picked","context":{"who":{"value":"driver"}}}]
        $extra}""",
      """"requires":{"platform":["map"]},"state":{},$DATA,""",
    )

  private fun show(spec: String, on: PrototypePlatform = platform) {
    compose.setContent { host.Content { AutoMobilePrototype(spec, platform = on) } }
    compose.waitForIdle()
  }

  private fun refusal(spec: String, capabilities: Set<String>): String? =
    (PrototypeSpecValidator.validate(spec, capabilities, library = true)
        as? PrototypeSpecValidation.Failure)
      ?.error
      ?.message

  @Test
  fun `a host without the module refuses the spec with the reason it gives today`() {
    val without = AutoMobilePrototype.capabilities(PrototypePlatform.None)
    assertEquals("Unsupported capabilities: prototype_platform_map_v1", refusal(spec(), without))
    assertEquals(
      "Unsupported capabilities: prototype_platform_map_maplibre_v1",
      refusal(
        spec(extra = ""","backend":"maplibre""""),
        without + "prototype_platform_map_v1",
      ),
    )
  }

  @Test
  fun `a host with the module accepts the spec and the maplibre backend only`() {
    val with = AutoMobilePrototype.capabilities(platform)
    assertEquals(null, refusal(spec(), with))
    assertEquals(null, refusal(spec(extra = ""","backend":"maplibre""""), with))
    assertEquals(
      "Unsupported capabilities: prototype_platform_map_google_v1",
      refusal(spec(extra = ""","backend":"google""""), with),
    )
  }

  @Test
  fun `without the module the node draws no map`() {
    show(spec(), PrototypePlatform.None)
    compose.onNodeWithTag("rideMap").assertIsDisplayed()
    assertTrue(engine.surfaces.isEmpty())
  }

  @Test
  fun `a device the engine cannot draw on says why and builds no map`() {
    val engine = FakeMapEngine(unavailable = "this device has no Vulkan 1.0")
    show(spec(), PrototypePlatform(listOf(PrototypeMapModule(engine))))
    compose.onNodeWithText("Map unavailable: this device has no Vulkan 1.0").assertIsDisplayed()
    assertTrue(engine.surfaces.isEmpty())
  }

  @Test
  fun `the map moves to the authored camera and then frames its markers`() {
    show(spec())
    val (move, fit) = engine.surfaces.single().commands
    assertEquals(13.0, (move as PrototypeMapCommand.MoveTo).camera.zoom, 0.0)
    val bounds = (fit as PrototypeMapCommand.Fit).bounds
    assertEquals(listOf(37.771, 37.776), listOf(bounds.south, bounds.north))
    assertEquals(32.0, bounds.padding, 0.0)
  }

  @Test
  fun `a map laid out at another size gets its camera and fit again`() {
    val height = mutableStateOf(400.dp)
    compose.setContent {
      host.Content {
        Box(Modifier.height(height.value)) { AutoMobilePrototype(spec(), platform = platform) }
      }
    }
    compose.waitForIdle()
    val commands = engine.surfaces.single().commands
    val first = commands.toList()
    compose.runOnIdle { height.value = 200.dp }
    compose.waitForIdle()
    assertEquals(first + first, commands)
  }

  @Test
  fun `each marker is a button labeled with its title`() {
    show(spec())
    compose.onNodeWithTag("rideMap/marker/d1").assertIsDisplayed()
    compose.onNodeWithTag("rideMap/marker/d2").assertIsDisplayed()
    compose.onNodeWithContentDescription("Ana").assertIsDisplayed()
    compose.onNodeWithContentDescription("Ben").assertIsDisplayed()
  }

  @Test
  fun `a marker outside the map is not there to tap`() {
    // This one projects 5,000 pixels to the right.
    show(spec().replace("\"lng\":-122.425", "\"lng\":-121.93"))
    compose.onNodeWithTag("rideMap/marker/d1").assertIsDisplayed()
    compose.onNodeWithTag("rideMap/marker/d2").assertDoesNotExist()
  }

  @Test
  fun `a marker tap emits with the tapped marker's id beside the authored context`() {
    val events = mutableListOf<PrototypeEvent>()
    compose.setContent {
      host.Content { AutoMobilePrototype(spec(), platform = platform, onEvent = { events += it }) }
    }
    for (id in listOf("d2", "d1")) {
      compose.onNodeWithTag("rideMap/marker/$id").performClick()
      compose.waitForIdle()
    }
    val contexts = events.filter { it.name == "picked" }.map { checkNotNull(it.context) }
    assertEquals(
      listOf("d2", "d1"),
      contexts.map { it.getValue("markerId").jsonPrimitive.content },
    )
    assertEquals(
      listOf("driver", "driver"),
      contexts.map { it.getValue("who").jsonPrimitive.content },
    )
  }

  @Test
  fun `streets draws the plain map with an offline chip`() {
    show(spec("streets"))
    compose.onNodeWithText("Offline map").assertIsDisplayed()
  }

  @Test
  fun `the plain style shows no chip`() {
    show(spec("plain"))
    compose.onNodeWithText("Offline map").assertDoesNotExist()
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
  fun `a recreated host builds a new map and releases the old one`() {
    val generation = mutableIntStateOf(0)
    compose.setContent {
      host.Content {
        key(generation.intValue) { AutoMobilePrototype(spec(), platform = platform) }
      }
    }
    compose.waitForIdle()
    repeat(3) {
      compose.runOnIdle { generation.intValue++ }
      compose.waitForIdle()
    }
    assertEquals(listOf(1, 1, 1, 0), engine.surfaces.map { it.releases })
    assertEquals(1, engine.surfaces.count { it.listening })
  }

  @Test
  fun `a polyline is handed to the map with its points, width and color`() {
    show(
      spec(extra = ""","polylines":[{"path":"/route","width":6,"color":"#FF102030"}]"""),
    )
    val route = engine.surfaces.single().drawnRoutes.single()
    assertEquals(
      listOf(PrototypeMapCoordinate(37.7749, -122.4194), PrototypeMapCoordinate(37.78, -122.41)),
      route.points,
    )
    assertEquals(6.0, route.widthDp, 0.0)
    assertEquals(Color(0xFF102030).toArgb(), route.argb)
  }

  private fun idleSpec() =
    embeddedSpec(
      """{"type":"column","children":[
        {"type":"text","testTag":"zoom","text":"{data:/last/zoom}"},
        {"type":"map","id":"rideMap","testTag":"rideMap","camera":{"data":"/camera"},
          "onCameraIdle":{"into":"/data/last"}}]}""",
      """"requires":{"platform":["map"]},"state":{},$DATA,""",
    )

  private fun rest() {
    compose.mainClock.advanceTimeBy(100)
    compose.waitForIdle()
  }

  @Test
  fun `a camera the user moved is written once and the authored one never`() {
    show(idleSpec())
    val surface = engine.surfaces.single()
    // What the map reports after it applied the authored camera.
    compose.runOnIdle {
      surface.idle(
        PrototypeMapCamera(PrototypeMapCoordinate(37.77490001, -122.4194), 13.0, 0.0, 0.0),
      )
    }
    rest()
    compose.onNodeWithTag("zoom").assertTextEquals("0")
    val moved = PrototypeMapCamera(PrototypeMapCoordinate(37.7, -122.4), 12.3456, 0.0, 0.0)
    compose.runOnIdle { surface.idle(moved) }
    rest()
    compose.onNodeWithTag("zoom").assertTextEquals("12.35")
    val commands = surface.commands.size
    compose.runOnIdle { surface.idle(moved) }
    rest()
    assertEquals("a write moved the map again", commands, surface.commands.size)
  }

  @Test
  fun `a finger lifting into a fling writes where the fling ends`() {
    show(idleSpec())
    val surface = engine.surfaces.single()
    fun at(zoom: Double) = PrototypeMapCamera(PrototypeMapCoordinate(1.0, 2.0), zoom, 0.0, 0.0)
    compose.runOnIdle {
      surface.idle(at(10.0))
      surface.moveStarted()
    }
    rest()
    compose.onNodeWithTag("zoom").assertTextEquals("0")
    compose.runOnIdle { surface.idle(at(9.0)) }
    rest()
    compose.onNodeWithTag("zoom").assertTextEquals("9")
  }

  private fun userSpec() =
    embeddedSpec(
      """{"type":"map","id":"rideMap","showUserLocation":true}""",
      """"requires":{"platform":["map","location"],
        "permissions":[{"name":"location","purpose":"Show where you are."}]},"state":{},""",
    )

  private fun located(source: FakePrototypeLocationSource) =
    PrototypePlatform(listOf(PrototypeMapModule(engine), PrototypeLocationModule(source)))

  @Test
  fun `the user is drawn from the location module when it holds the permission`() {
    val source = FakePrototypeLocationSource()
    show(userSpec(), located(source))
    compose.onNodeWithTag("rideMap/user").assertDoesNotExist()
    CoroutineScope(Dispatchers.Unconfined).launch {
      source.readings.emit(LocationFix(37.77, -122.42, 5.0, 1L))
    }
    compose.waitForIdle()
    compose.onNodeWithTag("rideMap/user").assertIsDisplayed()
  }

  @Test
  fun `without the permission nothing is drawn and the position is not read`() {
    val source = FakePrototypeLocationSource().apply { grant = PrototypeLocationGrant.NONE }
    show(userSpec(), located(source))
    assertEquals(0, source.activeSubscriptions)
    compose.onNodeWithTag("rideMap/user").assertDoesNotExist()
  }

  @Test
  fun `an imported prototype draws the user after a grant without opening again`() {
    val source = FakePrototypeLocationSource().apply { grant = PrototypeLocationGrant.NONE }
    val on = located(source)
    assertEquals(null, refusal(userSpec(), AutoMobilePrototype.capabilities(on)))
    show(userSpec(), on)
    val lifecycle = host.owner.lifecycle as LifecycleRegistry
    // The permission dialog pauses the Activity and doesn't stop it.
    compose.runOnUiThread { lifecycle.currentState = Lifecycle.State.STARTED }
    source.grant = PrototypeLocationGrant.PRECISE
    compose.runOnUiThread { lifecycle.currentState = Lifecycle.State.RESUMED }
    compose.waitForIdle()
    CoroutineScope(Dispatchers.Unconfined).launch {
      source.readings.emit(LocationFix(37.77, -122.42, 5.0, 1L))
    }
    compose.waitForIdle()
    compose.onNodeWithTag("rideMap/user").assertIsDisplayed()
  }
}

private const val DATA =
  """"data":{"camera":{"lat":37.7749,"lng":-122.4194,"zoom":13},"last":{"zoom":0},
    "drivers":[{"id":"d1","name":"Ana","lat":37.776,"lng":-122.417},
      {"id":"d2","name":"Ben","lat":37.771,"lng":-122.425}],
    "route":[{"lat":37.7749,"lng":-122.4194},{"lat":37.78,"lng":-122.41}]}"""
