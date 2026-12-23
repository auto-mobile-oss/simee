package fixture;

import org.junit.Test;

/**
 * Host ART only: a class D8 refuses. The build renames the method to {@code odd,name}, as Kotlin
 * compiles a test in backticks; a dex can't hold that name.
 */
public class UndexableCase {
  @Test
  public void odd_name() {}

  /** In the dex without its outer class: reading it must not take the other classes with it. */
  public static class Nested {
    @Test
    public void neverRunsEither() {}
  }
}
