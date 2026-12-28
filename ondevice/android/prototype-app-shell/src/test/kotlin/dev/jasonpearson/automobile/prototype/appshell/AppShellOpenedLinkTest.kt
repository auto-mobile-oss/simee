package dev.jasonpearson.automobile.prototype.appshell

import android.content.Context
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment

@RunWith(RobolectricTestRunner::class)
class AppShellOpenedLinkTest {
  private val opened = AppShellOpenedLink(task = 17, url = "amp-demo://post/41", installed = 1_000)

  @Test
  fun `a task that outlived an update doesn't follow its first link again`() {
    assertTrue(opened.copy(installed = 2_000).repeats(opened))
  }

  @Test
  fun `the same link opened again is followed`() {
    assertFalse(opened.repeats(null))
    assertFalse(opened.repeats(opened))
    assertFalse(opened.copy(task = 18, installed = 2_000).repeats(opened))
    assertFalse(opened.copy(url = "amp-demo://post/42", installed = 2_000).repeats(opened))
  }

  @Test
  fun `it is kept for the next version`() {
    val kept =
      RuntimeEnvironment.getApplication().getSharedPreferences("links", Context.MODE_PRIVATE)
    assertNull(AppShellOpenedLink.saved(kept))
    opened.save(kept)
    assertEquals(opened, AppShellOpenedLink.saved(kept))
  }
}
