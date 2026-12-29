package dev.jasonpearson.automobile.prototype.appshell

import android.Manifest.permission.ACCESS_COARSE_LOCATION
import android.Manifest.permission.ACCESS_FINE_LOCATION
import android.Manifest.permission.RECORD_AUDIO
import android.app.Application
import android.content.pm.PackageManager
import android.location.LocationManager
import android.media.AudioDeviceInfo
import android.media.AudioManager
import android.os.Looper
import androidx.activity.ComponentActivity
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeAudioRecorderModule
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeLocationModule
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypePromptingModule
import dev.jasonpearson.automobile.prototype.PlatformCall
import dev.jasonpearson.automobile.prototype.PlatformCallResult
import dev.jasonpearson.automobile.prototype.PlatformErrorCode
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.shadows.AudioDeviceInfoBuilder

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

  @Suppress("DEPRECATION") // What the platform calls when the dialog closes.
  @Test
  fun `a voice note asks for the microphone, and a refusal names no other app`() = runTest {
    val app: Application = RuntimeEnvironment.getApplication()
    shadowOf(app.packageManager)
      .getInternalMutablePackageInfo(app.packageName)
      .requestedPermissions = arrayOf(RECORD_AUDIO)
    val microphone = AudioDeviceInfoBuilder.newBuilder().setType(AudioDeviceInfo.TYPE_BUILTIN_MIC)
    shadowOf(app.getSystemService(AudioManager::class.java))
      .setInputDevices(listOf(microphone.build()))
    val activity = Robolectric.buildActivity(ComponentActivity::class.java).setup().get()
    val modules = appShellPlatform(activity).registry.modules
    val recorder =
      modules.filterIsInstance<PrototypeAudioRecorderModule>().single().session(backgroundScope)
    assertNull("showing an app asks for nothing", shadowOf(activity).lastRequestedPermission)
    val call = PlatformCall("c", "audioRecorder.start", JsonObject(emptyMap()))
    val asking =
      backgroundScope.async(start = CoroutineStart.UNDISPATCHED) {
        (recorder as PrototypePromptingModule).authorize(call)
      }
    shadowOf(Looper.getMainLooper()).idle()
    runCurrent()
    val asked = shadowOf(activity).lastRequestedPermission
    assertEquals(listOf(RECORD_AUDIO), asked.requestedPermissions.toList())
    activity.onRequestPermissionsResult(
      asked.requestCode,
      asked.requestedPermissions,
      intArrayOf(PackageManager.PERMISSION_DENIED),
    )
    shadowOf(Looper.getMainLooper()).idle()
    runCurrent()
    val error = (asking.await() as PlatformCallResult.Failure).error
    assertEquals(PlatformErrorCode.PERMISSION_DENIED, error.code)
    assertFalse(error.message, "CtrlProxy" in error.message)
    modules.forEach { it.close() }
  }
}
