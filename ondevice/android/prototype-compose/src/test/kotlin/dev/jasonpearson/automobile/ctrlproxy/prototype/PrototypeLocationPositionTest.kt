package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.prototype.PlatformEvent
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** The position a map's `showUserLocation` draws (#4683). */
@OptIn(ExperimentalCoroutinesApi::class)
class PrototypeLocationPositionTest {
  private val source = FakePrototypeLocationSource()
  private val fix = LocationFix(37.77491, -122.41942, 5.0, 1L)

  private fun TestScope.module() =
    PrototypeLocationModule(source, scope = backgroundScope, warn = {})

  private fun TestScope.collected(module: PrototypeLocationModule): List<LocationFix?> {
    val seen = mutableListOf<LocationFix?>()
    backgroundScope.launch { module.position().collect { seen += it } }
    runCurrent()
    return seen
  }

  @Test
  fun `a fix is drawn and changes nothing the prototype reads`() = runTest {
    val module = module()
    val seen = collected(module)
    source.readings.emit(fix)
    runCurrent()
    assertEquals(fix, seen.last())
    assertFalse("current" in module.state.value)
  }

  @Test
  fun `without the permission the source is not read`() = runTest {
    source.grant = PrototypeLocationGrant.NONE
    assertEquals(listOf(null), collected(module()))
    assertEquals(0, source.activeSubscriptions)
  }

  @Test
  fun `a permission taken away hides the position`() = runTest {
    val seen = collected(module())
    source.readings.emit(fix)
    source.grant = PrototypeLocationGrant.NONE
    source.readings.emit(fix)
    runCurrent()
    assertNull(seen.last())
  }

  @Test
  fun `an approximate grant draws an approximate position`() = runTest {
    source.grant = PrototypeLocationGrant.APPROXIMATE
    val seen = collected(module())
    source.readings.emit(fix)
    runCurrent()
    assertEquals(37.77, checkNotNull(seen.last()).latitude, 0.0)
    assertTrue(checkNotNull(seen.last()).approximate)
  }

  @Test
  fun `turning location services off hides the position and stops the reads`() = runTest {
    val seen = collected(module())
    source.readings.emit(fix)
    runCurrent()
    source.servicesEnabled.value = false
    runCurrent()
    assertNull(seen.last())
    assertEquals(0, source.activeSubscriptions)
  }

  @Test
  fun `a simulated fix is drawn until the simulation ends`() = runTest {
    source.grant = PrototypeLocationGrant.NONE
    val module = module()
    val seen = collected(module)
    val data = buildJsonObject {
      put("latitude", 1.0)
      put("longitude", 2.0)
    }
    module.simulate(PlatformEvent("location.updated", data))
    runCurrent()
    assertEquals(1.0, checkNotNull(seen.last()).latitude, 0.01)
    module.simulate(PlatformEvent("location.updated", JsonObject(emptyMap())))
    runCurrent()
    assertNull(seen.last())
  }
}
