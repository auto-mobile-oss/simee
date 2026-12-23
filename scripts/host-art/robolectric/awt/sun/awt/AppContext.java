package sun.awt;

import java.util.HashMap;
import java.util.Map;

/** Stands in for AWT's AppContext: the map ImageIO keeps its registry in. */
public final class AppContext {
  private static final AppContext ONE = new AppContext();
  private final Map<Object, Object> map = new HashMap<>();

  public static AppContext getAppContext() {
    return ONE;
  }

  public synchronized Object get(Object key) {
    return map.get(key);
  }

  public synchronized Object put(Object key, Object value) {
    return map.put(key, value);
  }

  public synchronized Object remove(Object key) {
    return map.remove(key);
  }
}
