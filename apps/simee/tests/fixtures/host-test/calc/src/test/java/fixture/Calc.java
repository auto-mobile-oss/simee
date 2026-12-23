package fixture;

/** The code under test. */
public final class Calc {
  private Calc() {}

  public static int add(int a, int b) {
    return a + b;
  }

  public static String greet(String name) {
    return "hello, " + name;
  }
}
