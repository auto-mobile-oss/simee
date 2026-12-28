package dev.simee.bazel.testing.fixture

import org.junit.Assert.assertEquals
import org.junit.Assert.fail
import org.junit.Ignore
import org.junit.Test
import org.junit.experimental.runners.Enclosed
import org.junit.jupiter.api.DynamicTest
import org.junit.jupiter.api.Nested
import org.junit.jupiter.api.TestFactory
import org.junit.runner.RunWith

// The tests ModuleTestRunnerTest has the runner run, each class for one case.

class MixedTest {
  @Test fun passes() = Unit

  @Test fun fails() = assertEquals(4, 5)

  @Test @Ignore("later") fun ignored() = Unit
}

class ExitTest {
  @Test fun quits(): Unit = System.exit(0)
}

/** Half a surrogate pair in a name and in a message, and a pair where the stack is cut. */
class SurrogateTest {
  @TestFactory
  fun names() = listOf(DynamicTest.dynamicTest("half \uD83D name") {}, DynamicTest.dynamicTest("whole \uD83D\uDE00 name") {})

  @Test fun halfInTheMessage() = fail("low \uDE00 alone")

  @Test fun cutInAPair(): Unit = throw Cut()

  private class Cut : RuntimeException() {
    override fun toString() = "x".repeat(8191) + "\uD83D\uDE00"
  }
}

class OuterTest {
  @org.junit.jupiter.api.Test fun top() = Unit

  @Nested
  inner class InnerTest {
    @org.junit.jupiter.api.Test fun deep() = Unit
  }
}

@RunWith(Enclosed::class)
class EnclosingTest {
  class PartTest {
    @Test fun part() = Unit
  }
}

class NoTests
