package fixture;

import static org.junit.Assert.assertEquals;

import org.junit.Ignore;
import org.junit.Test;

/** JUnit 4: one of each outcome. */
public class CalcTest {
  @Test
  public void adds() {
    assertEquals(4, Calc.add(2, 2));
  }

  @Test
  public void wrong() {
    assertEquals(4, Calc.add(2, 3));
  }

  @Test
  public void boom() {
    throw new IllegalStateException("boom");
  }

  @Ignore("later")
  @Test
  public void later() {}
}
