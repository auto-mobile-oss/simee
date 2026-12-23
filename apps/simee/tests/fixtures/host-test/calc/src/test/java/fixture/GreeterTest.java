package fixture;

import static org.junit.jupiter.api.Assertions.assertEquals;

import org.junit.jupiter.api.Disabled;
import org.junit.jupiter.api.Test;

/** Jupiter: passes, one failure, one disabled. */
class GreeterTest {
  @Test
  void greets() {
    assertEquals("hello, ada", Calc.greet("ada"));
  }

  @Test
  void greetsAgain() {
    assertEquals("hello, bo", Calc.greet("bo"));
  }

  @Test
  void mismatch() {
    assertEquals("hello, cy", Calc.greet("di"));
  }

  @Disabled("not yet")
  @Test
  void skipped() {}
}
