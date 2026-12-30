package fixture;

import static org.junit.jupiter.api.Assertions.assertTrue;

import java.util.stream.Stream;
import org.junit.jupiter.api.Disabled;
import org.junit.jupiter.api.DynamicTest;
import org.junit.jupiter.api.Nested;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.TestFactory;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;

/** Jupiter's shapes: parameters, tests made at run time, nested and disabled classes. */
class ShapesTest {
  @ParameterizedTest
  @ValueSource(ints = {2, 4})
  void even(int n) {
    assertTrue(n % 2 == 0);
  }

  @TestFactory
  Stream<DynamicTest> made() {
    return Stream.of("a", "b").map(s -> DynamicTest.dynamicTest("made " + s, () -> {}));
  }

  @Nested
  class Inside {
    @Test
    void nested() {}
  }

  @Disabled("the whole class")
  static class OffTest {
    @Test
    void never() {}
  }
}
