package fixture;

import org.junit.Test;

/**
 * Host ART only: a class D8 refuses. The build says its file is of version 99, which no D8 reads yet.
 */
public class UndexableCase {
  @Test
  public void neverRuns() {}

  /** In the dex without its outer class: reading it must not take the other classes with it. */
  public static class Nested {
    @Test
    public void neverRunsEither() {}
  }
}
