package java.awt;

/** Stands in for AWT's GraphicsEnvironment: always headless. */
public abstract class GraphicsEnvironment {
  public static boolean isHeadless() {
    return true;
  }
}
