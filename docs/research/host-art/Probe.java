import java.io.*;
import java.util.*;
public class Probe {
  static String pkg(String c) { String[] p = c.split("\\."); return p.length > 2 ? p[0] + "." + p[1] + "." + p[2] : c; }
  public static void main(String[] a) throws Exception {
    List<String> names = new ArrayList<>();
    BufferedReader r = new BufferedReader(new FileReader(a[0]));
    for (String l; (l = r.readLine()) != null; ) names.add(l);
    long t0 = System.nanoTime();
    int ok = 0; Map<String,Integer> errs = new TreeMap<>(); Map<String,Integer> byPkg = new TreeMap<>(); Map<String,Integer> pkgTotal = new TreeMap<>();
    Map<String,String> sample = new TreeMap<>();
    ClassLoader cl = Probe.class.getClassLoader();
    for (String n : names) {
      String p = pkg(n); inc(pkgTotal, p);
      try { Class.forName(n, true, cl); ok++; }
      catch (Throwable t) {
        Throwable root = t; while (root.getCause() != null && root != root.getCause()) root = root.getCause();
        String k = root.getClass().getSimpleName(); inc(errs, k); inc(byPkg, p);
        if (!sample.containsKey(k)) sample.put(k, n + ": " + root.getMessage());
      }
    }
    System.out.printf("classes=%d initialized=%d failed=%d ms=%.0f%n", names.size(), ok, names.size() - ok, (System.nanoTime() - t0) / 1e6);
    System.out.println("failures by root cause: " + errs);
    for (Map.Entry<String,String> e : sample.entrySet()) System.out.println("  e.g. " + e.getKey() + " " + e.getValue());
    List<Map.Entry<String,Integer>> top = new ArrayList<>(byPkg.entrySet()); Collections.sort(top, new Comparator<Map.Entry<String,Integer>>() { public int compare(Map.Entry<String,Integer> x, Map.Entry<String,Integer> y) { return y.getValue() - x.getValue(); } });
    StringBuilder sb = new StringBuilder("failed by package (failed/total): ");
    for (int i = 0; i < Math.min(12, top.size()); i++) sb.append(top.get(i).getKey()).append(' ').append(top.get(i).getValue()).append('/').append(pkgTotal.get(top.get(i).getKey())).append(", ");
    System.out.println(sb);
    String[] calls = {"uri", "textutils", "arraymap", "bundle", "log", "sparsearray", "rect", "color", "handler", "systemclock"};
    for (String c : calls) {
      try { System.out.println("call " + c + " -> " + call(c)); }
      catch (Throwable t) { Throwable root = t; while (root.getCause() != null && root != root.getCause()) root = root.getCause(); System.out.println("call " + c + " FAILED " + root); }
    }
  }
  static void inc(Map<String,Integer> m, String k) { Integer v = m.get(k); m.put(k, v == null ? 1 : v + 1); }
  static Object call(String c) throws Exception {
    switch (c) {
      case "uri": return android.net.Uri.parse("https://example.com/a?b=c").getQueryParameter("b");
      case "textutils": return android.text.TextUtils.join(",", new String[]{"a", "b"});
      case "arraymap": { android.util.ArrayMap<String,Integer> m = new android.util.ArrayMap<>(); m.put("x", 1); return m; }
      case "bundle": { android.os.Bundle b = new android.os.Bundle(); b.putString("k", "v"); return b.getString("k"); }
      case "log": return android.util.Log.d("probe", "hello");
      case "sparsearray": { android.util.SparseArray<String> s = new android.util.SparseArray<>(); s.put(3, "x"); return s.get(3); }
      case "rect": return new android.graphics.Rect(0, 0, 10, 20).height();
      case "color": return Integer.toHexString(android.graphics.Color.parseColor("#ff8800"));
      case "handler": return new android.os.Handler(android.os.Looper.getMainLooper() == null ? null : android.os.Looper.getMainLooper());
      case "systemclock": return android.os.SystemClock.uptimeMillis();
    }
    return null;
  }
}
