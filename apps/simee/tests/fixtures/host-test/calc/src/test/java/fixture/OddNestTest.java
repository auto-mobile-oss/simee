package fixture;

import static org.junit.jupiter.api.Assertions.assertEquals;

import org.junit.jupiter.api.Nested;
import org.junit.jupiter.api.Test;

/** {@link OddNamesTest} for Jupiter, with a nested class whose own name no dex can hold. */
class OddNestTest {
  @Test
  void outerqCqruns() {}

  @Nested
  class WhenqCqnested {
    @Test
    void innerqPq() {
      assertEquals("fixture.OddNestTest$When", getClass().getName().substring(0, 24));
    }
  }
}
