package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.Manifest.permission.ACCESS_COARSE_LOCATION
import android.Manifest.permission.ACCESS_FINE_LOCATION
import android.app.Application
import android.content.Context
import android.content.ContextWrapper
import android.location.LocationManager
import android.location.LocationRequest
import io.mockk.every
import io.mockk.mockk
import io.mockk.verify
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

/** What one reading asks the platform for: only high accuracy starts GPS (#4050). */
@OptIn(ExperimentalCoroutinesApi::class)
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class AndroidLocationQualityTest {
  private val app: Application = RuntimeEnvironment.getApplication()

  private fun asked(accuracy: PrototypeLocationAccuracy, vararg granted: String): List<Int> {
    shadowOf(app).grantPermissions(*granted)
    val requests = mutableListOf<LocationRequest>()
    val manager = mockk<LocationManager>(relaxed = true)
    every { manager.allProviders } returns ALL_PROVIDERS
    every { manager.isProviderEnabled(any()) } returns true
    every { manager.isLocationEnabled } returns true
    every { manager.getCurrentLocation(any(), capture(requests), any(), any(), any()) } returns Unit
    val context =
      object : ContextWrapper(app) {
        override fun getSystemService(name: String): Any? =
          if (name == Context.LOCATION_SERVICE) manager else super.getSystemService(name)
      }
    val source = AndroidLocationSource(context)
    runTest {
      backgroundScope.launch(UnconfinedTestDispatcher(testScheduler)) {
        source.current(accuracy, 0)
      }
    }
    verify { manager.getCurrentLocation(FUSED_PROVIDER, any(), any(), any(), any()) }
    source.close()
    return requests.map { it.quality }
  }

  @Test
  fun `a precise reading asks for high accuracy`() {
    val quality = asked(PrototypeLocationAccuracy.PRECISE, ACCESS_FINE_LOCATION)
    assertEquals(listOf(LocationRequest.QUALITY_HIGH_ACCURACY), quality)
  }

  @Test
  fun `an approximate reading, or an approximate grant, asks for a balanced one`() {
    val balanced = listOf(LocationRequest.QUALITY_BALANCED_POWER_ACCURACY)
    assertEquals(balanced, asked(PrototypeLocationAccuracy.PRECISE, ACCESS_COARSE_LOCATION))
    assertEquals(balanced, asked(PrototypeLocationAccuracy.APPROXIMATE, ACCESS_FINE_LOCATION))
  }
}
