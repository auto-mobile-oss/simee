// Throwaway (#5377): calls through very many ArtMethods while ART's collector moves the memory they are in.
import dalvik.system.PathClassLoader;
import java.util.concurrent.atomic.AtomicLong;
import java.util.function.IntUnaryOperator;

public class Stress {
  static volatile boolean stop;
  static final AtomicLong calls = new AtomicLong(), errors = new AtomicLong();

  static IntUnaryOperator[] load(String dex, int classes) throws Exception {
    ClassLoader l = new PathClassLoader(dex, null);
    IntUnaryOperator[] out = new IntUnaryOperator[classes];
    for (int i = 0; i < classes; i++) out[i] = (IntUnaryOperator) l.loadClass("g.C" + i).getDeclaredConstructor().newInstance();
    return out;
  }

  public static void main(String[] a) throws Exception {
    String dex = a[0];
    int threads = Integer.parseInt(a[1]), classes = Integer.parseInt(a[2]), loaders = Integer.parseInt(a[3]);
    long until = System.nanoTime() + Long.parseLong(a[4]) * 1_000_000_000L;
    final IntUnaryOperator[][] all = new IntUnaryOperator[loaders][];
    for (int i = 0; i < loaders; i++) all[i] = load(dex, classes);
    final int want = all[0][0].applyAsInt(1) - 0;
    for (int t = 0; t < threads; t++) {
      final int seed = t + 1;
      Thread th = new Thread(() -> {
        int r = seed * 7919;
        long n = 0;
        Object[] junk = new Object[64];
        while (!stop) {
          r ^= r << 13; r ^= r >>> 17; r ^= r << 5;
          IntUnaryOperator o = all[(r >>> 1) % loaders][(r >>> 9) % classes];
          try {
            if (o.applyAsInt(1) != want) errors.incrementAndGet();
          } catch (Throwable e) {
            errors.incrementAndGet();
            e.printStackTrace();
          }
          junk[r & 63] = new byte[200];
          if ((++n & 1023) == 0) calls.addAndGet(1024);
        }
      });
      th.setDaemon(true);
      th.start();
    }
    long gcs = 0;
    while (System.nanoTime() < until) {
      Runtime.getRuntime().gc();
      if (++gcs % 25 == 0) {
        System.out.println("GCS " + gcs + " CALLS " + calls.get() + " ERRORS " + errors.get());
        System.out.flush();
        all[(int) (gcs / 25 % loaders)] = load(dex, classes);
      }
      Thread.sleep(5);
    }
    stop = true;
    System.out.println("END GCS " + gcs + " CALLS " + calls.get() + " ERRORS " + errors.get());
    System.out.flush();
    Runtime.getRuntime().halt(0);
  }
}
