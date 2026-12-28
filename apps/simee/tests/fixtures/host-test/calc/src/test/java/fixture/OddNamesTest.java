package fixture;

import static org.junit.Assert.assertEquals;

import java.util.function.Supplier;
import org.junit.Test;

/**
 * Names a dex can't hold, as Kotlin compiles a test in backticks. The build turns each {@code qCq} into
 * {@code , '} and each {@code qPq} into {@code (x)} in this class's files; host ART reports what Gradle does.
 */
public class OddNamesTest {
  @Test
  public void sumsqCqtwiceqPq() {
    Supplier<String> lambda = () -> "sumsqCqtwiceqPq";
    Object object =
        new Object() {
          @Override
          public String toString() {
            return lambda.get();
          }
        };
    assertEquals("sums, 'twice(x)", object.toString());
  }

  @Test
  public void failsqCqonce() {
    assertEquals("aqCqb", "b");
  }
}
