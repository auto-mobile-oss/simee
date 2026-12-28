package dev.jasonpearson.automobile.prototype.appshell

import android.Manifest.permission.ACCESS_COARSE_LOCATION
import android.Manifest.permission.ACCESS_FINE_LOCATION
import android.app.Application
import android.location.LocationManager
import android.os.Looper
import androidx.activity.ComponentActivity
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeLocationModule
import dev.jasonpearson.automobile.prototype.PlatformCall
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonObject
import org.junit.Assert.assertEquals
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf

/** A stamped app has an Activity, so it asks for what its spec needs (#4050). */
@OptIn(ExperimentalCoroutinesApi::class)
@RunWith(RobolectricTestRunner::class)
class AppShellPromptTest {
  @Test
  fun `a location request opens Android's permission dialog`() = runTest {
    val app: Application = RuntimeEnvironment.getApplication()
    val wanted = arrayOf(ACCESS_FINE_LOCATION, ACCESS_COARSE_LOCATION)
    shadowOf(app.packageManager)
      .getInternalMutablePackageInfo(app.packageName)
      .requestedPermissions = wanted
    shadowOf(app.getSystemService(LocationManager::class.java))
      .setProviderEnabled(LocationManager.GPS_PROVIDER, true)
    val activity = Robolectric.buildActivity(ComponentActivity::class.java).setup().get()
    val modules = appShellPlatform(activity).registry.modules
    val location = modules.filterIsInstance<PrototypeLocationModule>().single()
    val call = PlatformCall("c", "location.request", JsonObject(emptyMap()))
    val asking =
      backgroundScope.launch(start = CoroutineStart.UNDISPATCHED) { location.authorize(call) }
    shadowOf(Looper.getMainLooper()).idle()
    runCurrent()
    val asked = shadowOf(activity).lastRequestedPermission?.requestedPermissions?.toSet()
    assertEquals(wanted.toSet(), asked)
    asking.cancel()
    modules.forEach { it.close() }
  }
}
