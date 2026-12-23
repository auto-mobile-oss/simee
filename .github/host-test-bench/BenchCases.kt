package dev.jasonpearson.automobile.demos

import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Test

class BenchFailTest {
  @Test fun fails() = assertEquals("four", 4, 5)
  @Test fun passes() = assertEquals(4, 4)
}

class BenchRefusedTest {
  @Test fun `one, two`() {}
}

class ZBenchCrashTest {
  @Test
  fun crashes() {
    if (System.getProperty("java.vm.name") != "Dalvik") return
    val pid = File("/proc/self/stat").readText().split(" ")[0]
    ProcessBuilder("kill", "-ABRT", pid).inheritIO().start().waitFor()
    Thread.sleep(10_000)
  }
}

class ZZBenchAfterTest {
  @Test fun after() {}
}
