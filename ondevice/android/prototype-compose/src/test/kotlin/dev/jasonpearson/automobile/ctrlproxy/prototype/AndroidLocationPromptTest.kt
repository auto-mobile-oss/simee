package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.Manifest.permission.ACCESS_COARSE_LOCATION
import android.Manifest.permission.ACCESS_FINE_LOCATION
import android.Manifest.permission.CAMERA
import android.app.Application
import android.content.pm.PackageManager
import android.os.Looper
import androidx.activity.ComponentActivity
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.After
import org.junit.Assert.*
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.android.controller.ActivityController

/** The system's own dialog, through a real Activity: what it asks for and what an answer means. */
@OptIn(ExperimentalCoroutinesApi::class)
@RunWith(RobolectricTestRunner::class)
class AndroidLocationPromptTest {
  private val app: Application = RuntimeEnvironment.getApplication()
  private val slot = PrototypePromptSlot()
  private lateinit var controller: ActivityController<ComponentActivity>
  private lateinit var activity: ComponentActivity
  private lateinit var prompt: AndroidLocationPrompt

  @Before
  fun setUp() {
    shadowOf(app.packageManager)
      .getInternalMutablePackageInfo(app.packageName)
      .requestedPermissions = arrayOf(ACCESS_FINE_LOCATION, ACCESS_COARSE_LOCATION, CAMERA)
    controller = Robolectric.buildActivity(ComponentActivity::class.java).setup()
    activity = controller.get()
    prompt = AndroidLocationPrompt(activity, slot)
  }

  @After
  fun tearDown() {
    prompt.close()
    controller.pause().stop().destroy()
  }

  private fun TestScope.settle() {
    shadowOf(Looper.getMainLooper()).idle()
    runCurrent()
  }

  private fun TestScope.ask(accuracy: PrototypeLocationAccuracy) =
    async(start = CoroutineStart.UNDISPATCHED) { prompt.request(accuracy) }.also { settle() }

  private fun asked() = shadowOf(activity).lastRequestedPermission

  @Suppress("DEPRECATION") // What the platform calls when the dialog closes.
  private fun TestScope.answer(vararg granted: String) {
    shadowOf(app).grantPermissions(*granted)
    val request = asked()
    activity.onRequestPermissionsResult(
      request.requestCode,
      request.requestedPermissions,
      request.requestedPermissions
        .map {
          if (it in granted) PackageManager.PERMISSION_GRANTED else PackageManager.PERMISSION_DENIED
        }
        .toIntArray(),
    )
    settle()
  }

  @Test
  fun `precise asks for fine and coarse in one dialog`() = runTest {
    assertNull("construction asks for nothing", asked())
    val precise = ask(PrototypeLocationAccuracy.PRECISE)
    assertEquals(
      listOf(ACCESS_FINE_LOCATION, ACCESS_COARSE_LOCATION),
      asked().requestedPermissions.toList(),
    )
    answer()
    assertEquals(
      PrototypePermissionOutcome.Status(PrototypePermissionState.NOT_DETERMINED),
      precise.await(),
    )
  }

  @Test
  fun `approximate asks for coarse alone`() = runTest {
    val approximate = ask(PrototypeLocationAccuracy.APPROXIMATE)
    assertEquals(listOf(ACCESS_COARSE_LOCATION), asked().requestedPermissions.toList())
    answer(ACCESS_COARSE_LOCATION)
    assertEquals(
      PrototypePermissionOutcome.Status(PrototypePermissionState.GRANTED),
      approximate.await(),
    )
  }

  @Test
  fun `allowing only approximate for a precise request is a grant`() = runTest {
    val precise = ask(PrototypeLocationAccuracy.PRECISE)
    answer(ACCESS_COARSE_LOCATION)
    assertEquals(
      PrototypePermissionOutcome.Status(PrototypePermissionState.GRANTED),
      precise.await(),
    )
    assertEquals(PrototypeLocationGrant.APPROXIMATE, AndroidLocationSource(activity).grant)
  }

  @Test
  fun `a refusal for good answers without another dialog`() = runTest {
    val permissions = shadowOf(activity.packageManager)
    permissions.setShouldShowRequestPermissionRationale(ACCESS_FINE_LOCATION, true)
    val first = ask(PrototypeLocationAccuracy.PRECISE)
    answer()
    assertEquals(
      PrototypePermissionOutcome.Status(PrototypePermissionState.DENIED),
      first.await(),
    )
    permissions.setShouldShowRequestPermissionRationale(ACCESS_FINE_LOCATION, false)
    val before = asked()
    assertEquals(
      PrototypePermissionOutcome.Status(PrototypePermissionState.BLOCKED),
      ask(PrototypeLocationAccuracy.PRECISE).await(),
    )
    assertSame(before, asked())
  }

  private fun permission() =
    androidPrototypePermissionSources(activity, slot).getValue(PrototypeRuntimePermission.LOCATION)

  @Test
  fun `permissions request asks for both and counts an approximate grant`() = runTest {
    val location = permission()
    assertEquals(PrototypePermissionState.NOT_DETERMINED, location.status())
    assertNull("a source asks for nothing by itself", asked())
    val outcome = async(start = CoroutineStart.UNDISPATCHED) { location.request().first() }
    settle()
    assertEquals(
      listOf(ACCESS_FINE_LOCATION, ACCESS_COARSE_LOCATION),
      asked().requestedPermissions.toList(),
    )
    assertEquals(PrototypePermissionOutcome.Busy, prompt.request(PrototypeLocationAccuracy.PRECISE))
    answer(ACCESS_COARSE_LOCATION)
    assertEquals(
      PrototypePermissionOutcome.Status(PrototypePermissionState.GRANTED),
      outcome.await(),
    )
    assertEquals(PrototypePermissionState.GRANTED, location.status())
    val before = asked()
    assertEquals(
      PrototypePermissionOutcome.Status(PrototypePermissionState.GRANTED),
      location.request().first(),
    )
    assertSame("a grant is not asked for again", before, asked())
    location.close()
  }

  @Test
  fun `permissions request is unavailable where location is not declared`() = runTest {
    shadowOf(app.packageManager)
      .getInternalMutablePackageInfo(app.packageName)
      .requestedPermissions = arrayOf(CAMERA)
    val location = permission()
    assertEquals(PrototypePermissionState.UNAVAILABLE, location.status())
    assertEquals(
      PrototypePermissionOutcome.Status(PrototypePermissionState.UNAVAILABLE),
      location.request().first(),
    )
    assertNull(asked())
    location.close()
  }

  @Test
  fun `location and camera share the Activity's one prompt`() = runTest {
    val camera =
      androidPrototypePermissionSources(activity, slot).getValue(PrototypeRuntimePermission.CAMERA)
    val location = ask(PrototypeLocationAccuracy.PRECISE)
    assertEquals(PrototypePermissionOutcome.Busy, camera.request().first())
    // Closing the prototype ends the wait and frees the prompt for the next one.
    prompt.close()
    settle()
    assertEquals(PrototypePermissionOutcome.Cancelled, location.await())
    assertFalse(slot.requesting)
    camera.close()
  }

  @Test
  fun `an app that declares no location permission never asks`() = runTest {
    shadowOf(app.packageManager)
      .getInternalMutablePackageInfo(app.packageName)
      .requestedPermissions = arrayOf(CAMERA)
    assertEquals(
      PrototypePermissionOutcome.Status(PrototypePermissionState.UNAVAILABLE),
      ask(PrototypeLocationAccuracy.PRECISE).await(),
    )
    assertNull(asked())
  }
}
