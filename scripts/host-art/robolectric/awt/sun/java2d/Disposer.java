package sun.java2d;

/** Stands in for AWT's Disposer: streams left open are simply collected. */
public class Disposer {
  public static void addRecord(Object target, DisposerRecord rec) {}
}
