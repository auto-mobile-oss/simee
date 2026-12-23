package sun.awt.util;

/** The JDK's helper, which ImageIO's stream closer uses. */
public final class ThreadGroupUtils {
  public static ThreadGroup getRootThreadGroup() {
    ThreadGroup g = Thread.currentThread().getThreadGroup();
    while (g.getParent() != null) g = g.getParent();
    return g;
  }
}
