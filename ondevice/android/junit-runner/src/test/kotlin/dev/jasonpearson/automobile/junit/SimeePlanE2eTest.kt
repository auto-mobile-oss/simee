package dev.jasonpearson.automobile.junit

import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.JUnitCore
import org.junit.runner.RunWith

/**
 * The Playground fixture driven by plans through [AutoMobileRunner] and a running `simee serve`
 * (#2490, #2468), on a device a session opens. Skipped unless SIMEE_E2E_PLAYGROUND_APK is the
 * fixture's APK; SIMEE_SOCKET names the server. The plans require a Pixel Fold on Android 16, which the
 * server creates when it has none (docs/development.md "On-device projects").
 */
class SimeePlanE2eTest {
  private var before: String? = null

  @Before
  fun useSimee() {
    assumeTrue(!PlaygroundFixture.apk.isNullOrEmpty())
    before = System.setProperty(RunnerBackend.PROPERTY, "simee")
    SystemPropertyCache.clear()
  }

  @After
  fun restore() {
    before?.let { System.setProperty(RunnerBackend.PROPERTY, it) }
    SystemPropertyCache.clear()
  }

  @Test
  fun `a fixture test class runs its plans on an emulator`() {
    val result = JUnitCore.runClasses(PlaygroundFixture::class.java)
    assertEquals(result.failures.joinToString("\n") { it.trace }, 0, result.failureCount)
    assertEquals(2, result.runCount)
    assertEquals(0, result.ignoreCount)
  }

  /** What a team writes: a class under the runner, a plan in its resources. */
  @RunWith(AutoMobileRunner::class)
  class PlaygroundFixture {
    private val options = AutoMobilePlanExecutionOptions(apps = listOfNotNull(apk))

    @Test
    fun discoverTapScreen() {
      assumeTrue(!apk.isNullOrEmpty())
      val result =
        AutoMobilePlan("test-plans/playground-discover.yaml") {
            "message" to "Typed by simee"
          }
          .execute(options)
      assertTrue(result.errorMessage, result.success)
    }

    /** The control: a plan whose element isn't there fails, naming its step. */
    @Test
    fun aMissingElementFailsItsStep() {
      assumeTrue(!apk.isNullOrEmpty())
      val result = AutoMobilePlan("test-plans/playground-missing.yaml").execute(options)
      assertFalse(result.success)
      val failed = checkNotNull(result.getErrorToolResult(1)) { result.output }
      assertEquals("tapOn", failed.toolName)
    }

    companion object {
      val apk: String? = System.getenv("SIMEE_E2E_PLAYGROUND_APK")
    }
  }
}
