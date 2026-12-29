package dev.jasonpearson.automobile.prototype.appshell

import androidx.activity.ComponentActivity
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner

/** Each template runs these (map/BUILD.bazel too), against its own `capabilities.json`. */
@RunWith(RobolectricTestRunner::class)
class AppShellCapabilitiesTest {
  private val activity = Robolectric.buildActivity(ComponentActivity::class.java).setup().get()
  private val platform = appShellPlatform(activity)

  @After
  fun closeModules() {
    platform.registry.modules.forEach { it.close() }
  }

  @Test
  fun `the packaged template advertises exactly what the shell's renderer and modules provide`() {
    assertEquals(appShellTemplateCapabilities(platform).toList(), packagedCapabilities())
  }

  @Test
  fun `the template advertises the core platform, storage and every registered module`() {
    val advertised = appShellTemplateCapabilities(platform)
    assertTrue("prototype_platform_v1" in advertised)
    assertTrue("prototype_storage_v1" in advertised)
    assertTrue(advertised.containsAll(platform.registry.capabilities))
    assertTrue("prototype_platform_location_v1" in advertised)
    assertTrue("prototype_platform_share_v1" in advertised)
    assertTrue("prototype_platform_audioRecorder_v1" in advertised)
  }

  @Test
  fun `the template never promises an SDK-gated, unregistered or unwired capability`() {
    val advertised = appShellTemplateCapabilities(platform)
    assertFalse("prototype_custom_shaders_v1" in advertised)
    assertFalse("prototype_platform_notifications_scheduled_v1" in advertised)
    assertFalse("prototype_platform_test_v1" in advertised)
    // A stamped app gets no files from a host, and has no picker or camera behind these yet.
    listOf("camera", "mediaLibrary", "media_items").forEach {
      assertFalse(it, "prototype_platform_${it}_v1" in advertised)
    }
    // The shell passes the renderer no network transport, so requests are never advertised.
    APP_SHELL_UNWIRED_CAPABILITIES.forEach { assertFalse(it in advertised) }
    assertTrue(platform.capabilities.containsAll(APP_SHELL_UNWIRED_CAPABILITIES))
  }

  @Test
  fun `the template carries its libraries' license texts`() {
    val licenses = asset("licenses.txt")
    assertTrue("androidx.media3:media3-exoplayer " in licenses)
    assertTrue("TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION" in licenses)
    val map = APP_SHELL_TEMPLATE == "map"
    assertEquals(map, "org.maplibre.gl:android-sdk " in licenses)
    assertEquals(map, "Copyright (c) 2021 MapLibre contributors" in licenses)
  }

  private fun asset(name: String) =
    activity.assets.open(name).bufferedReader().use { it.readText() }

  private fun packagedCapabilities(): List<String> {
    val packaged = asset("capabilities.json")
    val root = Json.parseToJsonElement(packaged).jsonObject
    assertEquals(APP_SHELL_TEMPLATE, root.getValue("template").jsonPrimitive.content)
    return root.getValue("capabilities").jsonArray.map { it.jsonPrimitive.content }
  }
}
