import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Nested
import org.junit.jupiter.api.Test

class BenchNestedTest {
  @Test fun outer() = assertTrue(true)

  @Nested
  inner class Intact {
    @Test fun good() = assertTrue(true)
  }

  @Nested
  inner class Refused {
    @Test fun `odd, name`() = assertTrue(true)
  }
}
