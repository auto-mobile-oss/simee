package fixture;

import junit.framework.TestCase;

/** JUnit 3: found by its superclass, with no annotation. */
public class LegacyTest extends TestCase {
  public void testAdds() {
    assertEquals(4, Calc.add(2, 2));
  }
}
