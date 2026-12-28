package fixture;

import org.junit.Test;

/** Host ART only: a class that can't load without {@code framework: true}, since its superclass isn't there. */
public class UnloadableCase extends android.app.Activity {
  @Test
  public void neverRuns() {}
}
