package fixture;

/** Host ART only: tests of both JUnit 4 and Jupiter in one class. */
public class MixedCase {
  @org.junit.Test
  public void four() {}

  @org.junit.jupiter.api.Test
  public void five() {}
}
