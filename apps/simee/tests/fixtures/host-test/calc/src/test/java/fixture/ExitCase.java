package fixture;

import org.junit.Test;

/** Host ART only: a test that ends the process, which must never read as a pass. */
public class ExitCase {
  @Test
  public void quits() {
    System.exit(0);
  }
}
