package fixture;

import org.junit.Test;

/** Host ART only: a test that never returns, which the timeout must end. */
public class HangCase {
  @Test
  public void spins() throws Exception {
    Thread.sleep(Long.MAX_VALUE);
  }
}
