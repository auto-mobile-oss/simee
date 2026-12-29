package dev.jasonpearson.automobile.ctrlproxy.prototype

import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.LifecycleRegistry
import dev.jasonpearson.automobile.prototype.FakeMapEngine
import dev.jasonpearson.automobile.prototype.PlatformCall
import dev.jasonpearson.automobile.prototype.PlatformCallResult
import dev.jasonpearson.automobile.prototype.PlatformErrorCode
import dev.jasonpearson.automobile.prototype.PlatformEvent
import dev.jasonpearson.automobile.prototype.PrototypePlatform
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** The pure parts behind the map renderer: the viewport plan, the lifecycle and the module. */
class PrototypeMapSurfaceTest {
  private val camera = PrototypeMapCamera(PrototypeMapCoordinate(1.0, 2.0), 10.0, 0.0, 0.0)
  private val bounds = PrototypeMapBounds(1.0, 2.0, 3.0, 4.0, 32.0)

  private fun model(
    camera: PrototypeMapCamera? = this.camera,
    bounds: PrototypeMapBounds? = this.bounds,
  ) = PrototypeMapModel(camera, emptyList(), emptyList(), bounds, false)

  @Test
  fun `nothing is planned until the view has a size`() {
    val viewport = PrototypeMapViewport()
    assertTrue(viewport.plan(model(), 0, 0).isEmpty())
    assertEquals(
      listOf(PrototypeMapCommand.MoveTo(camera), PrototypeMapCommand.Fit(bounds)),
      viewport.plan(model(), 300, 400),
    )
  }

  @Test
  fun `an unchanged model plans nothing and a changed camera plans only the camera`() {
    val viewport = PrototypeMapViewport()
    viewport.plan(model(), 300, 400)
    assertTrue(viewport.plan(model(), 300, 400).isEmpty())
    val moved = camera.copy(zoom = 12.0)
    assertEquals(
      listOf(PrototypeMapCommand.MoveTo(moved)),
      viewport.plan(model(moved), 300, 400),
    )
  }

  @Test
  fun `a changed fit plans a fit widened to a drawable span`() {
    val viewport = PrototypeMapViewport()
    viewport.plan(model(), 300, 400)
    val point = PrototypeMapBounds(5.0, 5.0, 6.0, 6.0, 32.0)
    val planned = viewport.plan(model(bounds = point), 300, 400).single() as PrototypeMapCommand.Fit
    assertEquals(0.002, planned.bounds.north - planned.bounds.south, 1e-9)
  }

  @Test
  fun `another size repeats the camera and the fit`() {
    val viewport = PrototypeMapViewport()
    val first = viewport.plan(model(), 300, 400)
    assertEquals(first, viewport.plan(model(), 400, 300))
    assertTrue(viewport.plan(model(), 400, 300).isEmpty())
  }

  @Test
  fun `a map at rest where the spec put it writes nothing and a moved one writes once`() {
    val viewport = PrototypeMapViewport()
    assertNull(viewport.idle(camera))
    viewport.plan(model(), 300, 400)
    assertNull(viewport.idle(camera.copy(zoom = 10.001, bearing = 359.99)))
    val moved = camera.copy(center = PrototypeMapCoordinate(1.23456789, 2.0))
    assertEquals(moved.rounded, viewport.idle(moved))
    assertNull(viewport.idle(moved))
    // Written into the camera's own `/data` object it comes back as the spec's, and rests.
    viewport.plan(model(moved.rounded), 300, 400)
    assertNull(viewport.idle(moved.rounded))
  }

  @Test
  fun `an authored zoom MapLibre cannot show is not written back as the one it shows`() {
    val viewport = PrototypeMapViewport()
    viewport.plan(model(camera.copy(zoom = 0.0)), 300, 400)
    assertNull(viewport.idle(camera.copy(zoom = 1.0)))
  }

  private class Recorder : PrototypeMapLifecycle.Target {
    val calls = mutableListOf<String>()

    override fun onStart() {
      calls += "start"
    }

    override fun onResume() {
      calls += "resume"
    }

    override fun onPause() {
      calls += "pause"
    }

    override fun onStop() {
      calls += "stop"
    }

    override fun onDestroy() {
      calls += "destroy"
    }
  }

  @Test
  fun `a released map is paused and stopped before it is destroyed, once`() {
    val recorder = Recorder()
    val lifecycle = PrototypeMapLifecycle(recorder)
    lifecycle.resume()
    lifecycle.release()
    lifecycle.release()
    lifecycle.resume()
    lifecycle.start()
    assertEquals(listOf("start", "resume", "pause", "stop", "destroy"), recorder.calls)
    assertTrue(lifecycle.released)
  }

  @Test
  fun `a map released before it started is destroyed without a stop`() {
    val recorder = Recorder()
    PrototypeMapLifecycle(recorder).release()
    assertEquals(listOf("destroy"), recorder.calls)
  }

  @Test
  fun `a map follows its host through pause and stop and no further after release`() {
    val owner =
      object : LifecycleOwner {
        override val lifecycle = LifecycleRegistry.createUnsafe(this)
      }
    val registry = owner.lifecycle
    val recorder = Recorder()
    val map = PrototypeMapLifecycle(recorder)
    registry.currentState = Lifecycle.State.RESUMED
    map.follow(registry)
    assertEquals(listOf("start", "resume"), recorder.calls)
    registry.currentState = Lifecycle.State.STARTED
    registry.currentState = Lifecycle.State.CREATED
    assertEquals(listOf("start", "resume", "pause", "stop"), recorder.calls)
    registry.currentState = Lifecycle.State.RESUMED
    map.release()
    registry.currentState = Lifecycle.State.DESTROYED
    assertEquals(
      listOf("start", "resume", "pause", "stop", "start", "resume", "pause", "stop", "destroy"),
      recorder.calls,
    )
    assertEquals(0, registry.observerCount)
  }

  @Test
  fun `the module advertises its capability and its engine's backend and only then`() {
    val module = PrototypeMapModule(FakeMapEngine())
    assertEquals(
      setOf("prototype_platform_map_v1", "prototype_platform_map_maplibre_v1"),
      PrototypePlatform(listOf(module)).registry.capabilities,
    )
    assertFalse("prototype_platform_map_v1" in PrototypePlatform.None.registry.capabilities)
    assertEquals(
      setOf("prototype_platform_map_v1", "prototype_platform_map_google_v1"),
      PrototypePlatform(listOf(PrototypeMapModule(FakeMapEngine("google")))).registry.capabilities,
    )
  }

  @Test
  fun `a simulated marker tap needs an id and nothing else is simulated`() = runBlocking {
    val module = PrototypeMapModule(FakeMapEngine())
    fun tap(id: JsonPrimitive?) =
      PlatformEvent(
        "map.markerTap",
        JsonObject(listOfNotNull(id?.let { "markerId" to it }).toMap()),
      )
    assertTrue(module.simulate(tap(JsonPrimitive("d1"))))
    assertFalse(module.simulate(tap(null)))
    assertFalse(module.simulate(tap(JsonPrimitive(""))))
    assertFalse(module.simulate(tap(JsonPrimitive("   "))))
    assertFalse(module.simulate(tap(JsonPrimitive(7))))
    assertFalse(module.simulate(tap(JsonPrimitive("x".repeat(257)))))
    assertFalse(module.simulate(PlatformEvent("map.cameraIdle", JsonObject(emptyMap()))))
    module.close()
    assertFalse(module.simulate(tap(JsonPrimitive("d1"))))
  }

  @Test
  fun `the contract has no map calls`() = runBlocking {
    val module = PrototypeMapModule(FakeMapEngine())
    val result = module.call(PlatformCall("1", "map.anything", JsonObject(emptyMap())))
    assertEquals(PlatformErrorCode.UNSUPPORTED, (result as PlatformCallResult.Failure).error.code)
  }
}
