package dev.jasonpearson.automobile.prototype.appshell

import android.content.Context
import android.content.pm.FeatureInfo
import android.content.pm.PackageManager
import androidx.activity.ComponentActivity
import dev.jasonpearson.automobile.ctrlproxy.prototype.InternalAutoMobilePrototypeApi
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapModule
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapStyle
import dev.jasonpearson.automobile.prototype.map.maplibre.MapLibrePrototypeEngine
import io.mockk.every
import io.mockk.mockk
import io.mockk.mockkStatic
import io.mockk.unmockkStatic
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.maplibre.android.MapLibre
import org.maplibre.android.http.HttpResponder
import org.maplibre.android.module.http.HttpRequestImpl
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner

@OptIn(InternalAutoMobilePrototypeApi::class)
@RunWith(RobolectricTestRunner::class)
class MapTemplateTest {
  private val activity = Robolectric.buildActivity(ComponentActivity::class.java).setup().get()

  @Test
  fun `the template draws maps with MapLibre and with nothing else`() {
    val platform = appShellPlatform(activity)
    try {
      assertEquals(1, platform.registry.modules.count { it is PrototypeMapModule })
      assertEquals(
        setOf("prototype_platform_map_v1", "prototype_platform_map_maplibre_v1"),
        platform.capabilities.filter { it.startsWith("prototype_platform_map") }.toSet(),
      )
    } finally {
      platform.registry.modules.forEach { it.close() }
    }
  }

  /** MapLibre's own HTTP code asks, as its native library does for a style, a tile or a glyph. */
  @Test
  fun `MapLibre's HTTP client refuses every request once a map was made`() {
    // This JVM has no libmaplibre.so. MapLibre keeps the instance it makes before it needs the library;
    // handing that to the engine lets the engine's own setup run, up to the map's view.
    assertThrows(LinkageError::class.java) { MapLibre.getInstance(activity) }
    mockkStatic(MapLibre::class)
    try {
      every { MapLibre.getInstance(any<Context>()) } returns mockk()
      assertThrows(LinkageError::class.java) {
        MapLibrePrototypeEngine().create(activity, activity.lifecycle, PrototypeMapStyle(false))
      }
    } finally {
      unmockkStatic(MapLibre::class)
    }
    assertFalse("MapLibre is told it is offline", MapLibre.isConnected())
    for (url in listOf("https://tiles.invalid/0/0/0.pbf", "http://127.0.0.1:9/style.json")) {
      val answers = LinkedBlockingQueue<String>()
      val responder =
        object : HttpResponder {
          override fun onResponse(
            code: Int,
            etag: String?,
            modified: String?,
            cacheControl: String?,
            expires: String?,
            retryAfter: String?,
            rateLimitReset: String?,
            body: ByteArray?,
          ) {
            answers.add("answered $code")
          }

          override fun handleFailure(type: Int, message: String?) {
            answers.add(message.orEmpty())
          }
        }
      HttpRequestImpl().executeRequest(responder, 0, url, "", "", "", false)
      val answer = answers.poll(30, TimeUnit.SECONDS).orEmpty()
      assertTrue("$url: $answer", "makes no network requests" in answer)
    }
  }

  @Test
  fun `a device without Vulkan can install the app`() {
    val features =
      activity.packageManager
        .getPackageInfo(activity.packageName, PackageManager.GET_CONFIGURATIONS)
        .reqFeatures
        .orEmpty()
    assertTrue(features.any { it.name == PackageManager.FEATURE_VULKAN_HARDWARE_VERSION })
    assertEquals(
      emptyList<String>(),
      features
        .filter { it.name != null && it.flags and FeatureInfo.FLAG_REQUIRED != 0 }
        .map { it.name },
    )
  }
}
