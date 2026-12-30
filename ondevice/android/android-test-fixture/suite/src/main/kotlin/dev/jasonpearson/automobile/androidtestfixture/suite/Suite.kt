package dev.jasonpearson.automobile.androidtestfixture.suite

import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import dev.jasonpearson.automobile.androidtestfixture.Total
import org.junit.Assert.assertEquals
import org.junit.Assume.assumeTrue
import org.junit.Ignore
import org.junit.Test
import org.junit.runner.RunWith

/** Each way a test can end well or badly on its own. */
@RunWith(AndroidJUnit4::class)
class EndingsTest {
  @Test fun passes() = assertEquals(3, Total.of(1, 2))

  @Test
  fun runsInTheApp() {
    val target = InstrumentationRegistry.getInstrumentation().targetContext.packageName
    assertEquals("dev.jasonpearson.automobile.androidtestfixture", target)
  }

  @Test fun fails() = assertEquals(4, Total.of(1, 2))

  @Test fun throws(): Unit = error("not an assertion")

  @Ignore("never runs") @Test fun ignored() = Unit

  @Test fun assumes() = assumeTrue(false)
}

/** One test takes the app's process with it; the other two still have to run. */
@RunWith(AndroidJUnit4::class)
class CrashTest {
  @Test fun one() = Unit

  @Test
  fun crashes() {
    Thread { throw IllegalStateException("the app crashes here") }.apply { start() }.join()
    Thread.sleep(60_000)
  }

  @Test fun three() = Unit
}

/** One test never ends. */
@RunWith(AndroidJUnit4::class)
class HangTest {
  @Test fun one() = Unit

  @Test fun hangs() = Thread.sleep(Long.MAX_VALUE)

  @Test fun three() = Unit
}

/** Time for several devices to share: eight classes of three seconds. */
abstract class Slow {
  @Test fun takesThreeSeconds() = Thread.sleep(3_000)
}

@RunWith(AndroidJUnit4::class) class Slow1Test : Slow()

@RunWith(AndroidJUnit4::class) class Slow2Test : Slow()

@RunWith(AndroidJUnit4::class) class Slow3Test : Slow()

@RunWith(AndroidJUnit4::class) class Slow4Test : Slow()

@RunWith(AndroidJUnit4::class) class Slow5Test : Slow()

@RunWith(AndroidJUnit4::class) class Slow6Test : Slow()

@RunWith(AndroidJUnit4::class) class Slow7Test : Slow()

@RunWith(AndroidJUnit4::class) class Slow8Test : Slow()
