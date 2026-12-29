package fixture;

import org.junit.jupiter.api.Nested;
import org.junit.jupiter.api.Test;

/**
 * Host ART only: a Jupiter class with a nested class D8 refuses (a file of version 99, as
 * {@link UndexableCase}'s). Jupiter then passes over {@code Good} too.
 */
class NestCase {
  @Test
  void outer() {}

  @Nested
  class Good {
    @Test
    void good() {}
  }

  @Nested
  class Bad {
    @Test
    void neverRuns() {}
  }
}
