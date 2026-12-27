package dev.jasonpearson.automobile.protoviewer

import android.Manifest
import android.location.LocationManager
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.test.core.app.ApplicationProvider
import dev.jasonpearson.automobile.ctrlproxy.prototype.SavedPrototypeLoadResult
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.android.controller.ActivityController

/** ProtoViewer asks for location when the open prototype requests it, not before (#5556). */
@RunWith(RobolectricTestRunner::class)
class ViewerLocationPromptTest {
  @get:Rule val compose = createComposeRule()
  private var controller: ActivityController<ViewerActivity>? = null

  @After
  fun close() {
    controller?.pause()?.stop()?.destroy()
  }

  @Test
  fun opensWithoutAskingAndAsksOnRequest() {
    val app = ApplicationProvider.getApplicationContext<ProtoViewerApplication>()
    val repository = FakeLibraryRepository()
    repository.prototypes[FIRST] =
      LibraryPrototype(
        Fixtures.entry(),
        SavedPrototypeLoadResult.Loaded(
          FIRST,
          "Example",
          "slug",
          10,
          Fixtures.spec,
          SPEC,
          emptyMap(),
        ),
      )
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
    shadowOf(app.getSystemService(LocationManager::class.java))
      .setProviderEnabled(LocationManager.GPS_PROVIDER, true)
    val started =
      Robolectric.buildActivity(
          ViewerActivity::class.java,
          ViewerLaunch.intent(app, FIRST),
        )
        .setup()
    controller = started
    compose.waitForIdle()
    assertNull(shadowOf(started.get()).lastRequestedPermission)
    compose.onNodeWithText("Find me").performClick()
    compose.waitForIdle()
    assertEquals(
      listOf(
        Manifest.permission.ACCESS_FINE_LOCATION,
        Manifest.permission.ACCESS_COARSE_LOCATION,
      ),
      shadowOf(started.get()).lastRequestedPermission?.requestedPermissions?.toList(),
    )
  }

  private companion object {
    // The location block alone must not ask.
    const val SPEC =
      """{"id":"ask","window":{"placement":{"type":"fullscreen"}},"location":{},
      "requires":{"platform":["location"],
        "permissions":[{"name":"location","purpose":"Show places near you"}]},
      "root":{"type":"button","label":"Find me",
        "onTap":[{"type":"platform","call":"location.request"}]}}"""
  }
}
