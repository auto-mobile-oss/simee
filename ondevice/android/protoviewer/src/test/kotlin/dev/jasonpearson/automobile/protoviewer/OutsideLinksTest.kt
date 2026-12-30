package dev.jasonpearson.automobile.protoviewer

import android.content.Intent
import android.content.pm.ApplicationInfo
import androidx.activity.ComponentActivity
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf

@RunWith(RobolectricTestRunner::class)
class OutsideLinksTest {
  private val activity = Robolectric.buildActivity(ComponentActivity::class.java).setup().get()

  @Test
  fun aDebugBuildHasNoOutsideAndAReleaseBuildOpensTheBrowser() {
    val info = activity.applicationInfo
    info.flags = info.flags or ApplicationInfo.FLAG_DEBUGGABLE
    assertNull(webViewOutsideLinks(activity))

    info.flags = info.flags and ApplicationInfo.FLAG_DEBUGGABLE.inv()
    checkNotNull(webViewOutsideLinks(activity)).open("https://example.com/a")
    val page = shadowOf(activity).nextStartedActivity
    assertEquals(Intent.ACTION_VIEW, page.action)
    assertEquals("https://example.com/a", page.dataString)
    assertEquals(setOf(Intent.CATEGORY_BROWSABLE), page.categories)
  }

  @Test
  fun noBrowserIsReportedAndNotACrash() {
    shadowOf(activity.application).checkActivities(true)
    assertFalse(launchWebPage(activity, "https://example.com/a"))
  }
}
