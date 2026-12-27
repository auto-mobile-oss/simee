package dev.jasonpearson.automobile.protoviewer

import android.Manifest.permission.ACCESS_COARSE_LOCATION
import android.Manifest.permission.ACCESS_FINE_LOCATION
import android.content.pm.PackageManager
import android.location.LocationManager
import android.os.Looper
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.test.core.app.ApplicationProvider
import dev.jasonpearson.automobile.ctrlproxy.prototype.SavedPrototypeSaveRequest
import java.io.ByteArrayInputStream
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.android.controller.ActivityController

/**
 * ProtoViewer asks for location when the open prototype requests it, not before (#5556). Each spec
 * goes through the app's own import checks, which decide what an open prototype can call.
 */
@RunWith(RobolectricTestRunner::class)
class ViewerLocationPromptTest {
  @get:Rule val compose = createComposeRule()
  private val app = ApplicationProvider.getApplicationContext<ProtoViewerApplication>()
  private val locations = app.getSystemService(LocationManager::class.java)
  private val repository =
    DirectoryLibraryRepository(
      FakeSavedStore(),
      FakeLibraryFiles(),
      LibraryStorage(FakePrototypeStorage()),
      IdGenerator { FIRST },
      LibraryClock { 42 },
    )
  private var controller: ActivityController<ViewerActivity>? = null

  @After
  fun close() {
    controller?.pause()?.stop()?.destroy()
  }

  private fun import(spec: String) =
    ValidatedLibraryImporter(
        emptySet(),
        ImportContent { ByteArrayInputStream(spec.toByteArray()) },
        protoViewerCapabilities,
        ImportAssetCheck { null },
        LibraryImportCommit { bundle, source, _, _ ->
          repository.add(
            SavedPrototypeSaveRequest(
              "ask",
              "Nearby",
              bundle.spec.toString(Charsets.UTF_8),
              emptyList(),
            ),
            source,
            emptyList(),
          )
        },
      )
      .import(LibraryImportRequest(ImportAction.View, "content://external/document"))

  @Test
  fun asksOnTheTapAndStartsUpdatesAfterTheGrant() {
    val imported =
      import(spec("permissions.request", ""","args":{"names":{"value":["location"]}}"""))
    assertTrue(imported.toString(), imported is LibraryImportResult.Imported)
    app.servicesFactory = {
      ProtoViewerServices(
        repository,
        LibraryStorage(FakePrototypeStorage()),
        UnconfinedTestDispatcher(),
        LibraryClock { 42 },
        settings = FakeSettingsStore(),
        blocklist = FakeContentBlocklist(),
      )
    }
    shadowOf(locations).setProviderEnabled(LocationManager.GPS_PROVIDER, true)
    val started =
      Robolectric.buildActivity(ViewerActivity::class.java, ViewerLaunch.intent(app, FIRST)).setup()
    controller = started
    settle()
    assertNull("opening asks nothing", shadowOf(started.get()).lastRequestedPermission)
    compose.onNodeWithText("Permission notDetermined").assertExists()
    assertEquals(0, listening())

    compose.onNodeWithText("Find me").performClick()
    settle()
    val request = shadowOf(started.get()).lastRequestedPermission
    assertEquals(
      listOf(ACCESS_FINE_LOCATION, ACCESS_COARSE_LOCATION),
      request?.requestedPermissions?.toList(),
    )

    // The dialog only pauses the Activity: it is neither stopped nor opened again.
    started.pause()
    shadowOf(app).grantPermissions(ACCESS_FINE_LOCATION, ACCESS_COARSE_LOCATION)
    @Suppress("DEPRECATION") // What the platform calls when the dialog closes.
    started
      .get()
      .onRequestPermissionsResult(
        request.requestCode,
        request.requestedPermissions,
        IntArray(2) { PackageManager.PERMISSION_GRANTED },
      )
    started.resume()
    settle()
    compose.onNodeWithText("Permission granted").assertExists()
    assertEquals("the location block's updates started", 1, listening())
  }

  private fun listening() =
    shadowOf(locations).getLocationUpdateListeners(LocationManager.GPS_PROVIDER).size

  @Test
  fun importStillRefusesTheSensitiveCall() {
    val refused = import(spec("location.request", ""))
    assertTrue(refused.toString(), refused is LibraryImportResult.Rejected)
    assertEquals(
      "Sensitive platform call location.request is unavailable in a library",
      (refused as LibraryImportResult.Rejected).reason,
    )
  }

  private fun settle() {
    shadowOf(Looper.getMainLooper()).idle()
    compose.waitForIdle()
  }

  // The location block alone must not ask.
  private fun spec(call: String, args: String) =
    """{"id":"ask","window":{"placement":{"type":"fullscreen"}},"location":{},
      "requires":{"platform":["location","permissions"],
        "permissions":[{"name":"location","purpose":"Show places near you"}]},
      "root":{"type":"column","children":[
        {"type":"text","text":"Permission {platform:/permissions/location}"},
        {"type":"button","label":"Find me","onTap":[{"type":"platform","call":"$call"$args}]}]}}"""
}
