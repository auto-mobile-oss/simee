package fixture;

import static org.junit.Assert.assertTrue;

import org.junit.Ignore;
import org.junit.Test;

/** Classes in classes: JUnit 4 runs a static nested one, and a class can be ignored whole. */
public class OuterTest {
  @Test
  public void outer() {
    // On in Gradle's test JVM, and in the dex test-dex.py makes.
    boolean on = false;
    assert on = true;
    assertTrue("Java asserts are on", on);
  }

  public static class InnerTest {
    @Test
    public void inner() {}
  }

  @Ignore("the whole class")
  public static class IgnoredTest {
    @Test
    public void one() {}

    @Test
    public void two() {}
  }

  /** Not run: abstract. */
  public abstract static class BaseTest {
    @Test
    public void inherited() {}
  }
}
